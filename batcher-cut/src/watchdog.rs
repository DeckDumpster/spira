//! The round watchdog: judges whether the pass a round's retained progress reports has stopped.
//! A pass past its phase's cap plus slack, or whose driver process is gone, is not coming back.

use std::path::Path;

use serde_json::Value;

/// Why the open round whose head is `head` is stalled, from the progress `body`; `None` when
/// the progress is of another head, the pass is done, or it is still moving.
pub fn stalled(
    body: &str,
    head: &str,
    now: u64,
    slack: u64,
    alive: impl Fn(u64) -> bool,
) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    if v["round"].as_str()? != head || v["phase"].as_str()? == "done" {
        return None;
    }
    let phase = v["phase"].as_str()?;
    let held_elsewhere = v["recoverable"].as_bool() == Some(true);
    if let Some(pid) = v["pid"]
        .as_u64()
        .filter(|p| !held_elsewhere && !alive(*p))
    {
        return Some(format!(
            "its driver pid {pid} no longer exists (phase {phase})"
        ));
    }
    let (cap, started) = (v["cap"].as_u64()?, v["phase_started"].as_u64()?);
    let age = now.saturating_sub(started);
    (age > cap + slack)
        .then(|| format!("phase {phase} has stood {age}s, past its {cap}s cap plus {slack}s slack"))
}

pub fn pid_alive(pid: u64) -> bool {
    Path::new(system_paths::PROC).join(pid.to_string()).exists()
}

/// [`stalled`] for what `rounds` retains of round `batch`'s pass. A broker that cannot be read
/// judges nothing.
pub fn stalled_in(
    rounds: &dyn Fn() -> Result<spira_pub::Values, String>,
    batch: &str,
    head: &str,
    now: u64,
    slack: u64,
) -> Option<String> {
    let values = rounds()
        .inspect_err(|e| eprintln!("batcher rounds: round {batch} is not judged: {e}"))
        .ok()?;
    let pass = spira_pub::round::passes(&values)
        .into_iter()
        .find(|p| p.batch == batch)?;
    stalled(&pass.progress.to_string(), head, now, slack, pid_alive)
}

#[cfg(test)]
mod tests {
    use spira_test_id::test_id;

    use super::*;

    fn body(recoverable: bool) -> String {
        serde_json::json!({
            "round": "h1", "phase": "suites", "pid": 42, "cap": 900,
            "phase_started": 1000, "recoverable": recoverable,
        })
        .to_string()
    }

    #[test_id(ts78916)]
    #[test]
    fn a_driver_that_is_gone_stalls_a_pass_no_executor_holds() {
        let why = stalled(&body(false), "h1", 1100, 60, |_| false).unwrap();
        assert!(why.contains("driver pid 42 no longer exists"), "{why}");
    }

    #[test_id(t4x7fzr)]
    #[test]
    fn a_driver_that_is_gone_does_not_stall_a_pass_an_executor_holds() {
        assert_eq!(stalled(&body(true), "h1", 1100, 60, |_| false), None);
    }

    #[test_id(tbiox7a)]
    #[test]
    fn a_pass_an_executor_holds_still_stalls_past_its_cap() {
        let why = stalled(&body(true), "h1", 3000, 60, |_| false).unwrap();
        assert!(why.contains("past its 900s cap"), "{why}");
    }
}
