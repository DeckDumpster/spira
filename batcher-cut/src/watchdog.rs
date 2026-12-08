//! The round watchdog: judges whether the pass `round-progress.json` reports has stopped. A
//! pass past its phase's cap plus slack, or whose driver process is gone, is not coming back.

use std::path::Path;

use serde_json::Value;

pub const PROGRESS_FILE: &str = "round-progress.json";

/// Why the open round whose head is `head` is stalled, from the progress `body`; `None` when
/// the file is not this round's, the pass is done, or it is still moving.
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
    if let Some(pid) = v["pid"].as_u64().filter(|p| !alive(*p)) {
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

/// [`stalled`] for the progress file under `run`.
pub fn stalled_in(run: &Path, head: &str, now: u64, slack: u64) -> Option<String> {
    let body = std::fs::read_to_string(run.join(PROGRESS_FILE)).ok()?;
    stalled(&body, head, now, slack, pid_alive)
}

pub fn clear(run: &Path) {
    let _ = std::fs::remove_file(run.join(PROGRESS_FILE));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(phase: &str, started: u64, pid: Option<u64>) -> String {
        serde_json::json!({"round": "h1", "phase": phase, "phase_started": started, "cap": 900, "pid": pid, "updated_at": started}).to_string()
    }

    #[test_id(tmlpfxx)]
    #[test]
    fn a_phase_past_its_cap_plus_slack_is_stalled() {
        let b = body("build", 1000, Some(7));
        assert!(
            stalled(&b, "h1", 1000 + 1500, 600, |_| true).is_none(),
            "inside cap+slack"
        );
        let why = stalled(&b, "h1", 1000 + 1501, 600, |_| true).expect("past cap+slack");
        assert!(why.contains("build") && why.contains("900"), "{why}");
    }

    #[test_id(t4l9dkg)]
    #[test]
    fn a_driver_pid_that_no_longer_exists_is_stalled_at_once() {
        let b = body("build", 1000, Some(7));
        assert!(stalled(&b, "h1", 1001, 600, |p| p != 7)
            .unwrap()
            .contains("pid 7"));
    }

    #[test_id(tfdh34p)]
    #[test]
    fn another_rounds_done_or_unreadable_progress_is_never_stalled() {
        let b = body("build", 0, Some(7));
        assert!(stalled(&b, "other", 99999, 600, |_| false).is_none());
        assert!(stalled(&body("done", 0, Some(7)), "h1", 99999, 600, |_| false).is_none());
        assert!(stalled("not json", "h1", 99999, 600, |_| false).is_none());
    }

    #[test_id(ty6surd)]
    #[test]
    fn the_progress_file_under_the_run_dir_is_judged_by_a_real_pid_and_cleared_on_request() {
        let t = testkit::TempDir::new("watchdog-files");
        let write = |pid: u64| {
            std::fs::write(t.path().join(PROGRESS_FILE), body("build", 1000, Some(pid))).unwrap()
        };
        write(u64::from(std::process::id()));
        assert!(
            stalled_in(t.path(), "h1", 1001, 600).is_none(),
            "a live driver inside its cap"
        );
        write(u64::from(u32::MAX));
        assert!(stalled_in(t.path(), "h1", 1001, 600)
            .unwrap()
            .contains("no longer exists"));
        clear(t.path());
        assert!(!t.path().join(PROGRESS_FILE).exists());
        assert!(
            stalled_in(t.path(), "h1", 1001, 600).is_none(),
            "no file, no verdict"
        );
    }
}
