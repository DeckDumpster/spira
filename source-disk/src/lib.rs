//! The source program for the host's disk and git. The scheduler sends one message per line on the
//! socket it started this program with; the program answers each with one line, and exits when the
//! scheduler closes its end.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

mod wiki;

use std::io::{BufRead, Write};

use ports::{Clock, WallClock};
use runtime::programs::{Request, Response};

pub use wiki::{porcelain_paths, wiki_dirty};

pub const NAME: &str = "source-disk";

/// The wall clock, or `SPIRA_NOW` (epoch seconds) when it is set.
pub struct ProgramClock;

impl Clock for ProgramClock {
    fn now_ms(&self) -> u64 {
        spira_config::vtime::override_epoch().map_or_else(|| WallClock.now_ms(), |s| s * 1000)
    }
}

/// The wiki checkout the program reads when a message names none: the configured one.
pub type Wiki<'a> = &'a dyn Fn() -> Result<String, String>;

fn answer(clock: &dyn Clock, wiki: Wiki, request: &Request) -> Result<String, String> {
    let late = clock.now_ms().saturating_sub(request.now_ms);
    if late > request.deadline_ms {
        return Err(format!(
            "{NAME}: {} was asked {late} ms ago, past its {} ms deadline",
            request.fact, request.deadline_ms
        ));
    }
    match request.fact.as_str() {
        decider::WIKI_DIRTY if request.input.is_empty() => {
            let wiki = wiki().map_err(|e| format!("{NAME}: {e}"))?;
            wiki_dirty(&serde_json::json!({ "wiki": wiki }).to_string())
        }
        decider::WIKI_DIRTY => wiki_dirty(&request.input),
        other => Err(format!("{NAME} publishes no fact {other:?}")),
    }
}

/// Answers each line of `from` on `to` until `from` ends.
pub fn serve(
    from: impl BufRead,
    mut to: impl Write,
    clock: &dyn Clock,
    wiki: Wiki,
) -> std::io::Result<()> {
    for line in from.lines() {
        let line = line?;
        let response = match serde_json::from_str::<Request>(&line) {
            Ok(request) => match answer(clock, wiki, &request) {
                Ok(ok) => Response {
                    id: request.id,
                    ok: Some(ok),
                    err: None,
                },
                Err(err) => Response {
                    id: request.id,
                    ok: None,
                    err: Some(err),
                },
            },
            Err(e) => Response {
                id: 0,
                ok: None,
                err: Some(format!("{NAME}: unreadable message: {e}")),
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

    fn ask(clock: &dyn Clock, fact: &str, now_ms: u64) -> Response {
        let request = Request {
            id: 3,
            fact: fact.into(),
            input: r#"{"wiki":""}"#.into(),
            now_ms,
            deadline_ms: 5_000,
        };
        let mut out = vec![];
        serve(
            format!("{}\n", serde_json::to_string(&request).unwrap()).as_bytes(),
            &mut out,
            clock,
            &|| Ok(String::new()),
        )
        .unwrap();
        serde_json::from_slice(&out).unwrap()
    }

    #[test_id(tqkhfzo)]
    #[test]
    fn a_message_is_answered_under_its_own_id_and_a_fact_the_program_does_not_publish_is_an_error()
    {
        let ok = ask(&At(1_000), "wiki.dirty", 1_000);
        assert_eq!((ok.id, ok.err.is_none()), (3, true));
        let unknown = ask(&At(1_000), "disk.free", 1_000);
        assert_eq!(unknown.id, 3);
        assert!(unknown.err.unwrap().contains("publishes no fact"));
    }

    #[test_id(t4k0486)]
    #[test]
    fn a_message_with_no_input_reads_the_wiki_the_program_is_configured_with_and_names_why_when_it_is_not() {
        let request = Request {
            id: 4,
            fact: "wiki.dirty".into(),
            input: String::new(),
            now_ms: 1_000,
            deadline_ms: 5_000,
        };
        let line = format!("{}\n", serde_json::to_string(&request).unwrap());
        let serve_with = |wiki: Wiki| {
            let mut out = vec![];
            serve(line.as_bytes(), &mut out, &At(1_000), wiki).unwrap();
            serde_json::from_slice::<Response>(&out).unwrap()
        };
        let read = serve_with(&|| Ok("no-such-wiki".into()));
        let snap: decider::Wiki = serde_json::from_str(&read.ok.unwrap()).unwrap();
        assert_eq!(snap.wiki, "no-such-wiki");
        let refused = serve_with(&|| Err("SPIRA_WIKI is unset".into()));
        assert!(refused.err.unwrap().contains("SPIRA_WIKI is unset"));
    }

    #[test_id(tw8dgzo)]
    #[test]
    fn a_message_read_past_its_deadline_by_the_programs_clock_is_refused_unanswered() {
        let late = ask(&At(6_001), "wiki.dirty", 1_000);
        assert!(late.ok.is_none() && late.err.unwrap().contains("deadline"));
    }

    #[test_id(txo0tfo)]
    #[test]
    fn the_programs_clock_is_spira_now_when_it_is_set() {
        let now = spira_config::vtime::with_now_for_test(1_700_000_000, || ProgramClock.now_ms());
        assert_eq!(now, 1_700_000_000_000);
    }

    #[test_id(tsmjuli)]
    #[test]
    fn the_declaration_names_every_fact_the_program_answers_and_a_default_answer_that_reads_as_its_snapshot(
    ) {
        let found = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
        let ours = found.iter().find(|d| d.program == NAME).unwrap();
        assert_eq!(ours.facts, [decider::WIKI_DIRTY]);
        let default = &ours.default_answers[decider::WIKI_DIRTY];
        serde_json::from_str::<decider::Wiki>(default).unwrap();
    }
}
