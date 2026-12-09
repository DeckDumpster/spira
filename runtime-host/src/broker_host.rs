//! The `spira-lc work-exec` process broker.exec launches; task modules launch none themselves.

use std::time::Duration;

pub const KILL_GRACE_SECS: u64 = 5;

/// `timeout -k 5 <bound> spira-lc work-exec <id>`, held to a little over the bound here too.
pub fn exec_program(id: &str, bound_ms: u64) -> (i32, String) {
    let bin = match spira_store::lc_call::lc_bin() {
        Ok(b) => b,
        Err(e) => return (2, e),
    };
    let secs = bound_secs(bound_ms);
    let mut cmd = std::process::Command::new("timeout");
    cmd.args(argv(&bin.to_string_lossy(), id, secs));
    spira_store::lc_call::run_bounded(cmd, Duration::from_secs(held_secs(secs)))
}

fn bound_secs(bound_ms: u64) -> u64 {
    bound_ms.div_ceil(1000).max(1)
}

/// How long this side holds the call: the bound, the kill grace, and a little over.
fn held_secs(bound_secs: u64) -> u64 {
    bound_secs + KILL_GRACE_SECS + 5
}

/// The arguments to `timeout`.
fn argv(bin: &str, id: &str, bound_secs: u64) -> Vec<String> {
    [
        "-k",
        &KILL_GRACE_SECS.to_string(),
        &bound_secs.to_string(),
        bin,
        "work-exec",
        id,
    ]
    .map(String::from)
    .to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(teq56pg)]
    #[test]
    fn the_command_kills_after_the_grace_once_the_bound_passes() {
        assert_eq!(
            argv("rel/spira-lc", "sp-1", 30),
            ["-k", "5", "30", "rel/spira-lc", "work-exec", "sp-1"]
        );
    }

    #[test_id(trltbcc)]
    #[test]
    fn a_bound_in_milliseconds_rounds_up_to_whole_seconds() {
        assert_eq!(bound_secs(1_001), 2);
        assert_eq!(bound_secs(2_000), 2);
    }

    #[test_id(tps94x1)]
    #[test]
    fn a_zero_bound_is_still_one_second() {
        assert_eq!(bound_secs(0), 1);
    }

    #[test_id(t4v3tg2)]
    #[test]
    fn this_side_holds_the_call_past_the_grace() {
        assert_eq!(held_secs(30), 40);
    }
}
