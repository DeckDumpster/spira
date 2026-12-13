//! The host program: the scheduler sends one message per line on the socket it started this
//! program with; the program runs the effect the message names, answers with one line, and exits
//! when the scheduler closes its end.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod acts;
pub mod asks_verify;
pub mod attempts;
pub mod backup_age;
pub mod bead_sweep;
pub mod broker_exec;
pub mod claim_fact;
pub mod concierge_mail;
pub mod content_close;
pub mod design_pages;
pub mod duties_release;
pub mod dwarf_usage;
pub mod env;
pub mod exec;
pub mod exit_record;
pub mod filings;
pub mod flow_watch;
pub mod hold_sweep;
pub mod incident_alarms;
pub mod incident_file;
pub mod incident_probe;
pub mod incident_settle;
pub mod off_box;
pub mod overrides;
pub mod persona_ops;
pub mod run;
pub mod sentinel_call;
pub mod store_unit;
pub mod triggers;
pub mod unit_usage;
pub mod watch_mend;
pub mod writer_grants;

use std::io::{BufRead, Write};

use runtime::ports::{Clock, WallClock};
use runtime::programs::{Request, Response};

pub use env::Env;

pub const NAME: &str = "worker-host";

/// The wall clock, or `SPIRA_NOW` (epoch seconds) when it is set.
pub struct ProgramClock;

impl Clock for ProgramClock {
    fn now_ms(&self) -> u64 {
        spira_config::vtime::override_epoch().map_or_else(|| WallClock.now_ms(), |s| s * 1000)
    }
}

fn answer(clock: &dyn Clock, env: &Env, request: &Request) -> Result<String, String> {
    let late = clock.now_ms().saturating_sub(request.now_ms);
    if late > request.deadline_ms {
        return Err(format!(
            "{NAME}: {} was asked {late} ms ago, past its {} ms deadline",
            request.fact, request.deadline_ms
        ));
    }
    run::run(env, &request.fact, &request.input)
}

/// Answers each line of `from` on `to` until `from` ends.
pub fn serve(
    from: impl BufRead,
    mut to: impl Write,
    clock: &dyn Clock,
    env: &Env,
) -> std::io::Result<()> {
    for line in from.lines() {
        let line = line?;
        let response = match serde_json::from_str::<Request>(&line) {
            Ok(request) => match answer(clock, env, &request) {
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
