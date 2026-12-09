//! The submit fence against a dwarf's session scratch (`.runtime/session-tmp-*`) entering history.

use spira_config::{RUNTIME_DIR, SESSION_TMP_PREFIX};

const NAMED: usize = 5;

/// The added paths lying under a session scratch directory at the worktree root.
pub fn added_scratch(added: &[String]) -> Vec<String> {
    added
        .iter()
        .filter(|p| {
            let mut parts = p.split('/');
            parts.next() == Some(RUNTIME_DIR)
                && parts
                    .next()
                    .is_some_and(|d| d.starts_with(SESSION_TMP_PREFIX))
        })
        .cloned()
        .collect()
}

/// Judges the branch at `root` against `land`: only added paths count, so a branch that deletes scratch passes.
pub fn gate(root: &std::path::Path, land: &str) -> Result<(), String> {
    let out = spira_config::bounded::bounded("git")
        .arg("-C")
        .arg(root)
        .args([
            "diff",
            "--name-only",
            "--no-renames",
            "--diff-filter=A",
            &format!("{land}...HEAD"),
        ])
        .output()
        .ok()
        .filter(|o| o.status.success());
    refusal(out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()))
}

/// `added`: the paths the branch adds against its landing ref, `None` when they cannot be read.
pub fn refusal(added: Option<String>) -> Result<(), String> {
    let Some(added) = added else {
        return Err(
            "cannot read the branch's diff against its landing ref to look for session scratch"
                .into(),
        );
    };
    let lines: Vec<String> = added.lines().map(String::from).collect();
    let bad = added_scratch(&lines);
    if bad.is_empty() {
        return Ok(());
    }
    let shown = bad
        .iter()
        .take(NAMED)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    let more = if bad.len() > NAMED { ", ..." } else { "" };
    Err(format!("the branch adds {} path(s) under {RUNTIME_DIR}/{SESSION_TMP_PREFIX}*, a session's scratch: {shown}{more}", bad.len()))
}

