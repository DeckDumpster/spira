//! The source program for the pipeline sweep. The scheduler sends one message per line on the
//! socket it started this program with; the program answers each with one line, and exits when the
//! scheduler closes its end. A fact is a reading of the host, a request is what a decider asks the
//! outside to do.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

mod gather;
mod real;

use std::io::{BufRead, Write};

use ports::{Clock, WallClock};
use runtime::programs::{Request, Response};

pub use gather::Part;
pub use real::Real;

pub const NAME: &str = tower_readings::PROGRAM;

/// The wall clock, or `SPIRA_NOW` (epoch seconds) when it is set.
pub struct ProgramClock;

impl Clock for ProgramClock {
    fn now_ms(&self) -> u64 {
        spira_config::vtime::override_epoch().map_or_else(|| WallClock.now_ms(), |s| s * 1000)
    }
}

/// What the program does for a message: the readings it takes and the requests it runs.
pub trait Host {
    /// The readings of `part` at `now_s`, as the JSON the deciders read.
    fn reading(&self, part: Part, now_s: i64) -> Result<String, String>;
    fn alarm(&self, finding: &str) -> Result<String, String>;
    fn clear(&self, reference: &str) -> Result<String, String>;
    fn drain_check(&self, deadline_ms: u64) -> Result<String, String>;
    fn prompt(&self, prompt: &str) -> Result<String, String>;
    fn log(&self, line: &str) -> Result<String, String>;
}

fn answer(clock: &dyn Clock, host: &dyn Host, request: &Request) -> Result<String, String> {
    let late = clock.now_ms().saturating_sub(request.now_ms);
    if late > request.deadline_ms {
        return Err(format!(
            "{NAME}: {} was asked {late} ms ago, past its {} ms deadline",
            request.fact, request.deadline_ms
        ));
    }
    if let Some(part) = Part::of_fact(&request.fact) {
        return host.reading(part, (request.now_ms / 1000) as i64);
    }
    match request.fact.as_str() {
        "alarm" => host.alarm(&request.input),
        "clear" => host.clear(&request.input),
        "drain-check" => host.drain_check(request.deadline_ms),
        "prompt" => host.prompt(&request.input),
        "log" => host.log(&request.input),
        other => Err(format!("{NAME} publishes no fact {other:?}")),
    }
}

/// Answers each line of `from` on `to` until `from` ends.
pub fn serve(
    from: impl BufRead,
    mut to: impl Write,
    clock: &dyn Clock,
    host: &dyn Host,
) -> std::io::Result<()> {
    for line in from.lines() {
        let line = line?;
        let response = match serde_json::from_str::<Request>(&line) {
            Ok(request) => match answer(clock, host, &request) {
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
    use std::sync::Mutex;

    use super::*;

    struct At(u64);

    impl Clock for At {
        fn now_ms(&self) -> u64 {
            self.0
        }
    }

    /// Says what it was asked.
    #[derive(Default)]
    struct Says(Mutex<Vec<String>>);

    impl Host for Says {
        fn reading(&self, part: Part, now_s: i64) -> Result<String, String> {
            self.0.lock().unwrap().push(format!("{part:?} at {now_s}"));
            Ok("{}".into())
        }

        fn alarm(&self, finding: &str) -> Result<String, String> {
            self.0.lock().unwrap().push(format!("alarm {finding}"));
            Ok("noted".into())
        }

        fn clear(&self, reference: &str) -> Result<String, String> {
            self.0.lock().unwrap().push(format!("clear {reference}"));
            Ok("cleared".into())
        }

        fn drain_check(&self, deadline_ms: u64) -> Result<String, String> {
            self.0
                .lock()
                .unwrap()
                .push(format!("drain-check {deadline_ms}"));
            Ok("drain checked".into())
        }

        fn prompt(&self, prompt: &str) -> Result<String, String> {
            self.0.lock().unwrap().push(format!("prompt {prompt}"));
            Ok("persona/ops/pass".into())
        }

        fn log(&self, line: &str) -> Result<String, String> {
            Err(format!("log refused {line}"))
        }
    }

    fn ask(clock: &dyn Clock, host: &dyn Host, fact: &str, now_ms: u64) -> Response {
        let request = Request {
            id: 3,
            fact: fact.into(),
            input: "in".into(),
            now_ms,
            deadline_ms: 5_000,
        };
        let mut out = vec![];
        serve(
            format!("{}\n", serde_json::to_string(&request).unwrap()).as_bytes(),
            &mut out,
            clock,
            host,
        )
        .unwrap();
        serde_json::from_slice(&out).unwrap()
    }

    #[test_id(tsug1is)]
    #[test]
    fn every_fact_the_program_declares_is_answered_and_the_readings_are_taken_at_the_time_the_scheduler_sent(
    ) {
        let declared = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(runtime::programs::DECLARATION_FILE),
        )
        .unwrap();
        let declaration: runtime::programs::Declaration = serde_json::from_str(&declared).unwrap();
        assert_eq!(declaration.program, NAME);
        let host = Says::default();
        for fact in &declaration.facts {
            let got = ask(&At(1_000_000), &host, fact, 1_000_000);
            let err = got.err.unwrap_or_default();
            assert!(!err.contains("publishes no fact"), "{fact}: {err}");
        }
        let said = host.0.lock().unwrap().join("\n");
        assert!(said.contains("Report at 1000"), "{said}");
        assert!(
            said.contains("alarm in") && said.contains("clear in") && said.contains("prompt in")
        );
        assert!(said.contains("drain-check 5000"), "{said}");
    }

    #[test_id(tu30por)]
    #[test]
    fn a_fact_the_program_does_not_publish_is_refused_by_name_and_a_request_that_failed_says_why() {
        let host = Says::default();
        let unknown = ask(&At(0), &host, "sweep.nothing", 0);
        assert!(unknown.err.unwrap().contains("sweep.nothing"));
        let refused = ask(&At(0), &host, "log", 0);
        assert_eq!(refused.err.as_deref(), Some("log refused in"));
    }

    #[test_id(t9ssqq4)]
    #[test]
    fn a_message_asked_after_its_deadline_is_refused_without_taking_the_reading() {
        let host = Says::default();
        let late = ask(&At(10_000), &host, tower_readings::fact::REPORT, 4_000);
        assert!(late.err.unwrap().contains("past its 5000 ms deadline"));
        assert!(host.0.lock().unwrap().is_empty());
    }

    #[test_id(t557bsm)]
    #[test]
    fn every_fact_a_decider_asks_for_names_a_part_the_program_takes() {
        use tower_readings::fact::*;
        for fact in [
            FAILED_UNITS,
            DRAIN,
            COUNTERS,
            STRANDED,
            RELEASE,
            GATE,
            IDLE,
            REPORT,
        ] {
            assert!(Part::of_fact(fact).is_some(), "{fact}");
        }
        assert_eq!(Part::of_fact("alarm"), None);
    }
}
