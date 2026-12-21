//! A registration's own landing: the seed commit `repo add` made, at
//! `<queue_dir>/<repo>/seed-landing`. No bead lands it, so this record is what lets it publish.

use std::io::Write;
use std::path::Path;

const FILE: &str = "seed-landing";

pub fn record(queue_dir: &Path, run: &Path, repo: &str, sha: &str, at: u64) -> Result<(), String> {
    let dir = queue_dir.join(repo);
    let fail = |e: std::io::Error| format!("cannot record the landing of {sha}: {e}");
    std::fs::create_dir_all(&dir).map_err(fail)?;
    std::fs::write(dir.join(FILE), format!("{sha}\n")).map_err(fail)?;
    std::fs::create_dir_all(run).map_err(fail)?;
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(run.join("landing.log"))
        .map_err(fail)?;
    writeln!(log, "QUEUE REGISTRATION_LAND {at} repo={repo} head={sha}").map_err(fail)
}

/// Whether `sha` is the commit `repo`'s registration landed; an unreadable record excuses nothing.
pub fn is(queue_dir: &Path, repo: &str, sha: &str) -> bool {
    std::fs::read_to_string(queue_dir.join(repo).join(FILE)).is_ok_and(|t| t.trim() == sha)
}
