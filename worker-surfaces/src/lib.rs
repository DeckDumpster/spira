//! The worker program for the operator's surfaces: the scheduler sends one message per line on the
//! socket it started this program with; the program runs the effect the message names, answers
//! with one line, and exits when the scheduler closes its end.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod alert;
pub mod answers;
pub mod cockpit_ensure;
pub mod concierge_ensure;
pub mod cr_cadence;
pub mod env;
pub mod incident_probe;
pub mod mail;
pub mod mail_wake;
pub mod margin_comments;
pub mod review_topics;
pub mod run;
pub mod submission_provision;
pub mod throughput;

use std::io::{BufRead, Write};

use ports::{AlarmClock, Clock, Reached, WallClock};
use runtime::programs::{Request, Response};

pub use env::Env;

pub const NAME: &str = "worker-surfaces";

/// The wall clock, or `SPIRA_NOW` (epoch seconds) when it is set.
pub struct ProgramClock;

impl Clock for ProgramClock {
    fn now_ms(&self) -> u64 {
        spira_config::vtime::override_epoch().map_or_else(|| WallClock.now_ms(), |s| s * 1000)
    }
}

impl AlarmClock for ProgramClock {
    /// Under an override the time stands still, so a later one is never reached.
    fn reached(&self, at_ms: u64) -> Reached {
        match spira_config::vtime::override_epoch() {
            None => WallClock.reached(at_ms),
            Some(_) if self.now_ms() >= at_ms => Box::pin(std::future::ready(())),
            Some(_) => Box::pin(std::future::pending()),
        }
    }
}

fn answer(env: &Env, request: &Request) -> Result<String, String> {
    let late = env.clock.now_ms().saturating_sub(request.now_ms);
    if late > request.deadline_ms {
        return Err(format!(
            "{NAME}: {} was asked {late} ms ago, past its {} ms deadline",
            request.fact, request.deadline_ms
        ));
    }
    run::run(env, &request.fact, &request.input, request.now_ms)
}

/// Answers each line of `from` on `to` until `from` ends.
pub fn serve(from: impl BufRead, mut to: impl Write, env: &Env) -> std::io::Result<()> {
    for line in from.lines() {
        let line = line?;
        let response = match serde_json::from_str::<Request>(&line) {
            Ok(request) => {
                let said = answer(env, &request);
                Response {
                    id: request.id,
                    ok: said.as_ref().ok().cloned(),
                    err: said.err(),
                }
            }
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
    use std::sync::Arc;

    use super::*;

    struct At(u64);

    impl Clock for At {
        fn now_ms(&self) -> u64 {
            self.0
        }
    }

    fn ask(now_ms: u64) -> Response {
        let root = testkit::TempDir::new("surfaces-serve");
        let mut env = crate::run::tests::env(root.path(), &Default::default(), &[]);
        env.clock = Arc::new(At(now_ms));
        let request = Request {
            id: 3,
            fact: "no.such.effect".into(),
            input: String::new(),
            now_ms: 1_000,
            deadline_ms: 5_000,
        };
        let mut out = vec![];
        serve(
            format!("{}\n", serde_json::to_string(&request).unwrap()).as_bytes(),
            &mut out,
            &env,
        )
        .unwrap();
        serde_json::from_slice(&out).unwrap()
    }

    #[test_id(tgu7b0c)]
    #[test]
    fn a_reviews_due_epoch_counts_from_the_now_the_request_was_asked_with_not_the_programs() {
        let root = testkit::TempDir::new("surfaces-asked-now");
        let mut env = crate::run::tests::env(root.path(), &Default::default(), &[]);
        env.clock = Arc::new(At(0));
        env.world.cr_tz = "UTC".into();
        env.world.cr_open_hour = "6".into();
        let request = Request {
            id: 1,
            fact: deciders::cr_cadence::OBSERVE.into(),
            input: String::new(),
            now_ms: 1_000_000_000_000,
            deadline_ms: 5_000,
        };
        let snap: deciders::cr_cadence::Snapshot =
            serde_json::from_str(&answer(&env, &request).unwrap()).unwrap();
        assert_eq!(snap.due_at, 1_000_015_200);
    }

    #[test_id(tk3l6sq)]
    #[test]
    fn a_message_is_answered_under_its_own_id_and_one_read_past_its_deadline_is_refused_unrun() {
        let on_time = ask(6_000);
        assert_eq!(on_time.id, 3);
        assert!(on_time.err.unwrap().contains("runs no effect"));
        let late = ask(6_001);
        assert!(late.ok.is_none() && late.err.unwrap().contains("past its 5000 ms deadline"));
    }
}
