//! The worker program for GitHub and web reads: the scheduler sends one message per line on the
//! socket it started this program with; the program runs the effect the message names, answers
//! with one line, and exits when the scheduler closes its end.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod env;
pub mod run;

use std::io::{BufRead, Write};

use ports::{Clock, WallClock};
use runtime::programs::{Request, Response};

pub use env::Env;

pub const NAME: &str = "worker-github";

/// The wall clock, or `SPIRA_NOW` (epoch seconds) when it is set.
pub struct ProgramClock;

impl Clock for ProgramClock {
    fn now_ms(&self) -> u64 {
        spira_config::vtime::override_epoch().map_or_else(|| WallClock.now_ms(), |s| s * 1000)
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
    run::run(env, &request.fact, &request.input)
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
