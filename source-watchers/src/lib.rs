//! The source program for the watcher rows. The scheduler sends one message per line on the
//! socket it started this program with; the program answers each with one line, and exits when
//! the scheduler closes its end. It reads the manifest and its overlays on every message, so a
//! row added to an overlay is in the next message's facts.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

mod facts;
mod run;
pub mod site;

use std::io::{BufRead, Write};
use std::sync::Arc;

use ports::{Clock, WallClock};
use runtime::programs::{Request, Response};
use watcher_pure::facts::Offer;

pub use facts::{health, mail, rows};
pub use run::{ask, mail_check, tried, Attempts};

pub const NAME: &str = watcher_pure::facts::PROGRAM;

/// The wall clock, or `SPIRA_NOW` (epoch seconds) when it is set.
pub struct ProgramClock;

impl Clock for ProgramClock {
    fn now_ms(&self) -> u64 {
        spira_config::vtime::override_epoch().map_or_else(|| WallClock.now_ms(), |s| s * 1000)
    }
}

/// What the program answers a message with.
pub trait World {
    fn answer(&self, fact: &str, input: &str) -> Result<String, String>;
}

/// The rows, units, mail and tools of this host, and the SOP attempts it has started.
#[derive(Default)]
pub struct Real {
    pub attempts: Arc<Attempts>,
}

fn context() -> Result<watchd::context::Context, String> {
    watchd::context::home_dir().and_then(|h| watchd::context::load(&h))
}

impl World for Real {
    fn answer(&self, fact: &str, input: &str) -> Result<String, String> {
        let message = format!("{NAME}.{fact}");
        match message.as_str() {
            watcher_pure::facts::ROWS => rows(&context()?),
            watcher_pure::facts::HEALTH => {
                let ctx = context()?;
                health(
                    &ctx,
                    &runtime::systemctl::SystemctlUnits::new(&ctx.systemctl),
                )
            }
            watcher_pure::facts::MAIL => mail(),
            watcher_pure::facts::ASK => ask(input),
            watcher_pure::facts::SOP_MATCH => {
                let offer: Offer = serde_json::from_str(input)
                    .map_err(|e| format!("sop_match: bad input: {e}"))?;
                let ctx = context()?;
                let started = self.attempts.start(move || {
                    let ops = watchd::ops::Real::new(
                        ctx.systemctl.clone(),
                        ctx.systemctl_override.as_deref(),
                    );
                    tried(&ops, &ctx, &offer)
                });
                serde_json::to_string(&started).map_err(|e| e.to_string())
            }
            watcher_pure::facts::SOP_RESULT => {
                let id: u64 = input
                    .trim()
                    .parse()
                    .map_err(|_| format!("sop_result: {input:?} is not an attempt id"))?;
                serde_json::to_string(&self.attempts.result(id)).map_err(|e| e.to_string())
            }
            watcher_pure::facts::MAIL_CHECK => mail_check(&context()?),
            _ => Err(format!("{NAME} publishes no fact {fact:?}")),
        }
    }
}

fn answer(clock: &dyn Clock, world: &dyn World, request: &Request) -> Result<String, String> {
    let late = clock.now_ms().saturating_sub(request.now_ms);
    if late > request.deadline_ms {
        return Err(format!(
            "{NAME}: {} was asked {late} ms ago, past its {} ms deadline",
            request.fact, request.deadline_ms
        ));
    }
    world.answer(&request.fact, &request.input)
}

/// Answers each line of `from` on `to` until `from` ends.
pub fn serve(
    from: impl BufRead,
    mut to: impl Write,
    clock: &dyn Clock,
    world: &dyn World,
) -> std::io::Result<()> {
    for line in from.lines() {
        let line = line?;
        let response = match serde_json::from_str::<Request>(&line) {
            Ok(request) => match answer(clock, world, &request) {
                Ok(ok) => Response {
                    id: request.id,
                    ok: Some(ok),
                    err: None,
                    made: None,
                },
                Err(err) => Response {
                    id: request.id,
                    ok: None,
                    err: Some(err),
                    made: None,
                },
            },
            Err(e) => Response {
                id: 0,
                ok: None,
                err: Some(format!("{NAME}: unreadable message: {e}")),
                made: None,
            },
        };
        writeln!(
            to,
            "{}",
            serde_json::to_string(&response).unwrap_or_default()
        )?;
        to.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct At(u64);

    impl Clock for At {
        fn now_ms(&self) -> u64 {
            self.0
        }
    }

    struct Echo;

    impl World for Echo {
        fn answer(&self, fact: &str, input: &str) -> Result<String, String> {
            match fact {
                "rows" => Ok(format!("rows of {input}")),
                other => Err(format!("{NAME} publishes no fact {other:?}")),
            }
        }
    }

    fn ask(clock: &dyn Clock, fact: &str, now_ms: u64) -> Response {
        let request = Request {
            id: 3,
            fact: fact.into(),
            input: "in".into(),
            now_ms,
            deadline_ms: 5_000,
            because: None,
        };
        let mut out = vec![];
        serve(
            format!("{}\n", serde_json::to_string(&request).unwrap()).as_bytes(),
            &mut out,
            clock,
            &Echo,
        )
        .unwrap();
        serde_json::from_slice(&out).unwrap()
    }

    #[test_id(tjpgbkh)]
    #[test]
    fn a_message_is_answered_under_its_own_id_and_a_fact_the_program_does_not_publish_is_an_error()
    {
        let ok = ask(&At(1_000), "rows", 1_000);
        assert_eq!((ok.id, ok.ok.as_deref()), (3, Some("rows of in")));
        let unknown = ask(&At(1_000), "disk.free", 1_000);
        assert_eq!(unknown.id, 3);
        assert!(unknown.err.unwrap().contains("publishes no fact"));
    }

    #[test_id(t4bjuue)]
    #[test]
    fn a_message_read_past_its_deadline_by_the_programs_clock_is_refused_unanswered() {
        let late = ask(&At(6_001), "rows", 1_000);
        assert!(late.ok.is_none() && late.err.unwrap().contains("deadline"));
    }

    #[test_id(txur802)]
    #[test]
    fn a_line_that_is_no_message_is_answered_with_an_error_and_the_next_line_is_still_served() {
        let mut out = vec![];
        let good = Request {
            id: 9,
            fact: "rows".into(),
            input: String::new(),
            now_ms: 0,
            deadline_ms: 5_000,
            because: None,
        };
        let text = format!("not json\n{}\n", serde_json::to_string(&good).unwrap());
        serve(text.as_bytes(), &mut out, &At(0), &Echo).unwrap();
        let answers: Vec<Response> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert!(answers[0].err.as_deref().unwrap().contains("unreadable"));
        assert_eq!((answers[1].id, answers[1].ok.is_some()), (9, true));
    }

    #[test_id(t19qpzm)]
    #[test]
    fn the_programs_clock_is_spira_now_when_it_is_set() {
        let now = spira_config::vtime::with_now_for_test(1_700_000_000, || ProgramClock.now_ms());
        assert_eq!(now, 1_700_000_000_000);
    }

    #[test_id(t4k1tof)]
    #[test]
    fn the_declaration_names_every_message_the_program_answers_and_a_default_that_reads_as_its_snapshot(
    ) {
        use watcher_pure::facts::*;
        let found = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
        let ours = found.iter().find(|d| d.program == NAME).unwrap();
        let mut named: Vec<&str> = ours.facts.iter().map(String::as_str).collect();
        named.sort_unstable();
        let mut want: Vec<&str> = [ROWS, HEALTH, MAIL, ASK, SOP_MATCH, SOP_RESULT, MAIL_CHECK]
            .iter()
            .map(|m| m.strip_prefix("source-watchers.").unwrap())
            .collect();
        want.sort_unstable();
        assert_eq!(named, want);
        serde_json::from_str::<Rows>(&ours.default_answers["rows"]).unwrap();
        serde_json::from_str::<HealthFacts>(&ours.default_answers["health"]).unwrap();
        serde_json::from_str::<MailFacts>(&ours.default_answers["mail"]).unwrap();
        serde_json::from_str::<Started>(&ours.default_answers["sop_match"]).unwrap();
        serde_json::from_str::<Attempt>(&ours.default_answers["sop_result"]).unwrap();
    }
}
