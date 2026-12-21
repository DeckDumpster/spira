//! The trees a reaper has been refused, one file per tree under `<run>/reap-refused/` holding the
//! reason. While the reason stands the tree is not asked for again; the file outlives a restart.

use std::path::{Path, PathBuf};

use crate::reap::{self, ClaimProbe};

const DIR: &str = "reap-refused";

fn file(run: &Path, name: &str) -> PathBuf {
    run.join(DIR).join(name)
}

fn tree(run: &Path, name: &str) -> PathBuf {
    run.join("worktree").join(name)
}

fn all(run: &Path) -> Vec<(String, String)> {
    let Ok(entries) = std::fs::read_dir(run.join(DIR)) else {
        return vec![];
    };
    let mut all: Vec<(String, String)> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let reason = std::fs::read_to_string(e.path()).ok()?;
            Some((e.file_name().to_string_lossy().into_owned(), reason))
        })
        .collect();
    all.sort();
    all
}

pub fn record(run: &Path, name: &str, reason: &str) -> Result<(), String> {
    let path = file(run, name);
    std::fs::create_dir_all(run.join(DIR))
        .and_then(|()| std::fs::write(&path, reason))
        .map_err(|e| format!("cannot record the refusal at {}: {e}", path.display()))
}

pub fn standing(run: &Path, name: &str) -> Option<String> {
    std::fs::read_to_string(file(run, name)).ok()
}

/// Drop every record whose tree is gone or is now refused for another reason, or for none. A
/// silent lifecycle machine says nothing about the tree, so it changes no record.
pub fn settle(run: &Path, bd: &dyn ClaimProbe) {
    for (name, reason) in all(run) {
        let now = reap::refusal(run, &name, &tree(run, &name), bd, false);
        let silent = now
            .as_deref()
            .is_some_and(|n| n.contains(reap::LIFECYCLE_SILENT));
        if !silent && now.as_deref() != Some(reason.as_str()) {
            let _ = std::fs::remove_file(file(run, &name));
        }
    }
}

/// A refused tree nobody is on record for, which only a person can settle.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Unrecorded {
    pub name: String,
    /// When it was refused, in epoch seconds.
    pub since: Option<i64>,
}

pub fn unrecorded(run: &Path) -> Vec<Unrecorded> {
    all(run)
        .into_iter()
        .filter(|(name, reason)| {
            let tree = tree(run, name);
            reason.contains(reap::UNRECORDED)
                && tree.exists()
                && !tree.join(crate::terminal::KEEP_MARKER).exists()
                && !reap::hold_records(run, name).iter().any(|r| r.exists())
        })
        .map(|(name, _)| Unrecorded {
            since: std::fs::metadata(file(run, &name))
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64),
            name,
        })
        .collect()
}
