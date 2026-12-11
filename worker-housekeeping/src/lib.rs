//! The worker program for housekeeping: the scheduler sends one message per line on the socket it
//! started this program with; the program runs the effect the message names, answers with one line,
//! and exits when the scheduler closes its end.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod env;
pub mod hel_reap;
pub mod hel_sweep;
pub mod lc_ship;
pub mod mail_tidy;
pub mod run;
pub mod sweep_archive;
pub mod sweep_reclaim;
pub mod sweep_tsd;
pub mod sweep_target;

use std::io::{BufRead, Write};

use ports::{Clock, WallClock};
use runtime::programs::{Request, Response};

pub use env::Env;

pub const NAME: &str = "worker-housekeeping";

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

#[cfg(test)]
mod tests {
    use super::*;

    struct NoProc;

    impl runtime::ports::Proc for NoProc {
        fn run(
            &self,
            spec: &runtime::ports::ProcSpec,
        ) -> Result<runtime::ports::ProcOutput, String> {
            Err(format!(
                "a unit test starts no program, asked for {}",
                spec.prog
            ))
        }
    }

    struct At(u64);

    impl Clock for At {
        fn now_ms(&self) -> u64 {
            self.0
        }
    }

    fn ask(clock: &dyn Clock, fact: &str, now_ms: u64) -> Response {
        let root = testkit::TempDir::new("housekeeping-serve");
        let request = Request {
            id: 3,
            fact: fact.into(),
            input: String::new(),
            now_ms,
            deadline_ms: 5_000,
        };
        let env = Env {
            run_dir: root.path().to_path_buf(),
            lc: spira_store::lc_call::LcClient::socket(root.path().join("s")),
            pins: Box::new(|k| Err(format!("{k} is not pinned"))),
            vars: Box::new(|_| None),
            proc: std::sync::Arc::new(NoProc),
            units: None,
            refs: spira_pub::refs::RefBus::off(),
            metrics_endpoint: None,
            reap_world: Box::new(|| Err("no world".into())),
            archive_paths: Box::new(|| Err("no archive".into())),
            repos: Box::new(Vec::new),
        };
        let mut out = vec![];
        serve(
            format!("{}\n", serde_json::to_string(&request).unwrap()).as_bytes(),
            &mut out,
            clock,
            &env,
        )
        .unwrap();
        serde_json::from_slice(&out).unwrap()
    }

    #[test_id(tq2n8kc)]
    #[test]
    fn a_message_is_answered_under_its_own_id_and_one_read_past_its_deadline_is_refused_unrun() {
        let on_time = ask(&At(1_000), "sweep.tsd.observe", 1_000);
        assert_eq!(on_time.id, 3);
        assert!(on_time.err.unwrap().contains("SPIRA_TSD_KEEP_DAYS"));
        let late = ask(&At(6_001), "sweep.tsd.observe", 1_000);
        assert!(late.ok.is_none() && late.err.unwrap().contains("deadline"));
    }
}
