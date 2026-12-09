//! A LANDED blocker whose row names no commit on the landing ref: a condition retained on
//! `watch/in-force/<blocker>` once, whoever met it first, until its row can be judged. The
//! record under the run directory is what keeps a later pass from raising it again.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::segment;

/// Retains a value on a topic, or with none clears it; `Ok` once the broker has taken it.
pub type Retain<'a> = &'a dyn Fn(&str, Option<&Value>) -> Result<(), String>;

pub fn topic(blocker: &str) -> String {
    format!("watch/in-force/{}", segment(blocker))
}

/// The way past the refusal, in the words of the cut's line and of the queue's.
pub fn exit(blocker: &str) -> String {
    format!("`queue round open` (or `round stage`) with `--carried {blocker} --evidence <text>` records who claims the running release carries {blocker}, and on what evidence")
}

/// The way past a wait on a release.
pub fn wait_exit(commit: &str) -> String {
    format!("a release containing {commit} becoming active readmits it")
}

fn dir(run: &Path, repo: &str) -> PathBuf {
    run.join("in-force-unjudged").join(repo)
}

/// The blockers of `repo` whose condition stands.
pub fn raised(run: &Path, repo: &str) -> Vec<String> {
    fs::read_dir(dir(run, repo))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| fs::read_to_string(e.path()).ok())
        .collect()
}

/// Publishes `blocker`'s condition unless it already stands. One the broker did not take is not
/// recorded, so the next pass tries again.
pub fn raise(
    retain: Retain,
    run: &Path,
    repo: &str,
    blocker: &str,
    now: u64,
) -> Result<(), String> {
    let record = dir(run, repo).join(segment(blocker));
    if record.exists() {
        return Ok(());
    }
    let text = format!(
        "P2 {repo}: LANDED blocker {blocker} names no commit on the landing ref, so no round can judge whether the running release carries it — {}",
        exit(blocker)
    );
    retain(
        &topic(blocker),
        Some(&json!({ "level": "P2", "text": text, "since": now, "at": now })),
    )?;
    fs::create_dir_all(dir(run, repo))
        .and_then(|()| fs::write(&record, blocker))
        .map_err(|e| format!("{}: {e}", record.display()))
}

/// Clears `blocker`'s condition when it stands.
pub fn clear(retain: Retain, run: &Path, repo: &str, blocker: &str) -> Result<(), String> {
    let record = dir(run, repo).join(segment(blocker));
    if !record.exists() {
        return Ok(());
    }
    retain(&topic(blocker), None)?;
    fs::remove_file(&record).map_err(|e| format!("{}: {e}", record.display()))
}
