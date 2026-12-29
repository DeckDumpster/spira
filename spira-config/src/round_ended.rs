//! The record that a round's drivers must stop: `queue round abandon` writes it before it stops
//! any leg, and every process driving the round reads it before each poll and each launch.

use std::path::{Path, PathBuf};

pub use round_codes::ROUND_UNJUDGED;

/// The round record's keys for a green round `round land` left waiting on this host: why, and
/// since when (epoch seconds). While they stand, no other round of the repo lands.
pub const HOST_WAIT: &str = "host_wait";
pub const HOST_WAIT_SINCE: &str = "host_wait_since";

fn marker(run: &Path, batch: &str) -> PathBuf {
    run.join("rounds").join(format!("{batch}.abandoned"))
}

fn result(run: &Path, batch: &str) -> PathBuf {
    run.join("rounds").join(format!("{batch}.result"))
}

pub fn mark_abandoned(run: &Path, batch: &str) {
    let _ = std::fs::create_dir_all(run.join("rounds"));
    let _ = std::fs::write(marker(run, batch), "");
}

pub fn clear_abandoned(run: &Path, batch: &str) {
    let _ = std::fs::remove_file(marker(run, batch));
}

fn ejected_marker(run: &Path, batch: &str) -> PathBuf {
    run.join("rounds").join(format!("{batch}.pass-ejected"))
}

/// Records that a red-known member left the round beside its running pass: the driver stops the
/// pass and cuts again without them. Appends, so two ejects before the driver reads both count.
pub fn mark_pass_ejected(run: &Path, batch: &str, ids: &[String]) -> std::io::Result<()> {
    use std::io::Write;
    std::fs::create_dir_all(run.join("rounds"))?;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(ejected_marker(run, batch))?;
    ids.iter().try_for_each(|id| writeln!(f, "{id}"))
}

/// The members `mark_pass_ejected` named, read once: the marker is gone after.
pub fn take_pass_ejected(run: &Path, batch: &str) -> Vec<String> {
    let path = ejected_marker(run, batch);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return vec![];
    };
    let _ = std::fs::remove_file(&path);
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// A round with an abandon marker, or any recorded end, has no driver left to act for it.
pub fn is_ended(run: &Path, batch: &str) -> bool {
    marker(run, batch).exists() || result(run, batch).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tv1k0kc)]
    #[test]
    fn a_marked_round_is_ended_until_the_mark_is_cleared() {
        let d = testkit::TempDir::new("round-ended");
        assert!(!is_ended(d.path(), "b1"));
        mark_abandoned(d.path(), "b1");
        assert!(is_ended(d.path(), "b1"));
        assert!(!is_ended(d.path(), "b2"));
        clear_abandoned(d.path(), "b1");
        assert!(!is_ended(d.path(), "b1"));
    }

    #[test_id(tdcjzua)]
    #[test]
    fn ejected_members_are_read_once_in_the_order_they_were_marked() {
        let d = testkit::TempDir::new("round-pass-ejected");
        assert!(take_pass_ejected(d.path(), "b1").is_empty());
        mark_pass_ejected(d.path(), "b1", &["sp-b".into()]).unwrap();
        mark_pass_ejected(d.path(), "b1", &["sp-c".into(), "sp-d".into()]).unwrap();
        assert_eq!(take_pass_ejected(d.path(), "b1"), ["sp-b", "sp-c", "sp-d"]);
        assert!(take_pass_ejected(d.path(), "b1").is_empty());
    }

    #[test_id(tvcmfmm)]
    #[test]
    fn a_round_with_a_result_line_is_ended() {
        let d = testkit::TempDir::new("round-ended-result");
        std::fs::create_dir_all(d.path().join("rounds")).unwrap();
        std::fs::write(d.path().join("rounds/b1.result"), "x abandoned y\n").unwrap();
        assert!(is_ended(d.path(), "b1"));
    }
}
