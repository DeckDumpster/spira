//! `broker.exec.run`: takes one queued `work` request, runs `spira-lc work-exec <id>` under its
//! bound, and finishes the request with exit 124 and the stage it reached when its runner did not
//! record an answer. A request already taken is refused by the store, and one already run under
//! the same key is left, so a restart does not run a request twice. A lost job asks the store to
//! cut the request, which queues it again or ends it.

use std::path::Path;
use std::time::Duration;

use deciders::broker_exec::{Job, RUN};
use spira_store::lc_call::LcClient;

const REASON_TAIL: usize = 1_500;
const STORE_WAIT: Duration = Duration::from_secs(10);

/// Takes the request and runs its `work-exec` through `exec`, once per [`Job::key`]; see the
/// contract.
pub fn run(lc_socket: &Path, input: &str, exec: Exec) -> Result<String, String> {
    let job: Job = serde_json::from_str(input).map_err(|e| format!("{RUN}: bad input: {e}"))?;
    let lc = LcClient::socket(lc_socket).within(STORE_WAIT);
    once(&LcClient::socket(lc_socket), &job.key(), || {
        run_job(&lc, &job, exec)
    })
}

/// Runs `act` once per request `key`: a restart re-issues an effect that has no outcome, and the
/// act does not run unless the store says it has not.
fn once(
    lc: &LcClient,
    key: &str,
    act: impl FnOnce() -> Result<String, String>,
) -> Result<String, String> {
    match lc
        .answer(&["journal", "has-done", key])
        .map_err(|e| format!("effect {key}: cannot tell whether it already ran: {e}"))?
        .trim()
    {
        "true" => return Ok(format!("effect {key} already ran")),
        "false" => {}
        other => {
            return Err(format!(
                "effect {key}: cannot tell whether it already ran: the store answered {other:?}"
            ))
        }
    }
    let out = act()?;
    if let Err(e) = lc.answer(&["journal", "done", key]) {
        eprintln!("broker.exec: effect {key} ran, but the store did not record it: {e}");
    }
    Ok(out)
}

/// How the runner ended: its exit code and what it printed. 124 is the bound.
pub type Exec<'a> = &'a dyn Fn(&str, u64) -> (i32, String);

fn run_job(lc: &LcClient, job: &Job, exec: Exec) -> Result<String, String> {
    if job.lost {
        return match lc.call(&["work-request", "cut", &job.id]) {
            Ok(r) if r.code == 0 => Ok(format!("{}: cut off by a restart", job.id)),
            Ok(r) if r.code == 3 => Ok(format!("{}: not lost, left as it is", job.id)),
            Ok(r) => Err(format!("{}: cut: {}", job.id, r.text())),
            Err(e) => Err(format!("{}: cut: {e}", job.id)),
        };
    }
    if job.stale {
        let reason = "the scheduler lost the runner while the request was running (stage: running); nothing recorded its answer";
        return finish(lc, &job.id, reason).map(|()| format!("{}: finished stale", job.id));
    }
    let runner = spira_config::session::own_holder("broker-exec");
    match lc.call(&["work-request", "take", &job.id, "--runner", &runner]) {
        Ok(r) if r.code == 0 => {}
        Ok(r) if r.code == 3 => return Ok(format!("{}: not queued, left to its runner", job.id)),
        Ok(r) => return Err(format!("{}: take: {}", job.id, r.text())),
        Err(e) => return Err(format!("{}: take: {e}", job.id)),
    }
    let (code, said) = exec(&job.id, job.bound_ms);
    if recorded(lc, &job.id)? {
        return Ok(format!("{}: ran, exit {code}", job.id));
    }
    let how = if code == 124 {
        "cut off at its bound".to_string()
    } else {
        format!("ended with exit {code} (a signal reads as 2) before recording an answer")
    };
    let tail: String = said
        .chars()
        .rev()
        .take(REASON_TAIL)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let reason = format!(
        "work-exec {how} (stage: running); {}",
        if tail.trim().is_empty() {
            "it printed nothing".to_string()
        } else {
            format!("it printed:\n{}", tail.trim_end())
        }
    );
    finish(lc, &job.id, &reason).map(|()| format!("{}: finished 124, runner {how}", job.id))
}

/// Whether the request has its answer: a runner that wrote it is never overwritten.
fn recorded(lc: &LcClient, id: &str) -> Result<bool, String> {
    let shown = lc
        .answer(&["work-request", "show", id])
        .map_err(|e| format!("{id}: show: {e}"))?;
    let record: serde_json::Value =
        serde_json::from_str(&shown).map_err(|e| format!("{id}: show: {e}"))?;
    Ok(record["state"] == "done")
}

/// Finishes the request with exit 124 and `reason`; a request already finished is left as it is.
fn finish(lc: &LcClient, id: &str, reason: &str) -> Result<(), String> {
    match lc.call_stdin(&["work-request", "finish", id, "--code", "124"], reason) {
        Ok(r) if r.code == 0 || r.code == 3 => Ok(()),
        Ok(r) => Err(format!("{id}: finish: {}", r.text())),
        Err(e) => Err(format!("{id}: finish: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tk5cpdr)]
    #[test]
    fn a_run_with_unreadable_input_fails_before_touching_the_store() {
        let err = run(
            Path::new("no-store.sock"),
            "not json",
            &|_, _| unreachable!(),
        )
        .unwrap_err();
        assert!(err.starts_with("broker.exec.run: bad input"), "{err}");
    }
}
