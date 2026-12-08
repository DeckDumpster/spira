//! A `[[check]]` row that applies changes to the tree, and the commit of what it changed.

use std::path::Path;

/// The word in a row's `run` that says the row applies changes. A word of the command, not a new
/// key: the release in force refuses a checks file with a key it does not know.
const APPLIES: &str = "--fix";

/// A commit runs the worktree's hooks, which check out the index and lint it: far past the
/// deadline of a plain git read.
const COMMIT_SECS: &str = "300";

pub fn applies(run: &str) -> bool {
    crate::done_argv(run).iter().any(|w| w == APPLIES)
}

fn git(root: &Path, secs: &str, args: &[&str]) -> Result<String, String> {
    let o = spira_config::bounded::bounded_for("git", secs)
        .arg("--literal-pathspecs")
        .args(args)
        .current_dir(root)
        .output()
        .map_err(|e| format!("git {}: {e}", args[0]))?;
    if !o.status.success() {
        return Err(format!(
            "git {} failed ({}): {}{}",
            args[0],
            o.status,
            String::from_utf8_lossy(&o.stdout).trim(),
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// The tracked paths that differ from `HEAD`.
fn dirty(root: &Path) -> Result<Vec<String>, String> {
    let status = git(
        root,
        spira_config::bounded::CALL_TIMEOUT_SECS,
        &[
            "status",
            "--porcelain",
            "-z",
            "--no-renames",
            "--untracked-files=no",
        ],
    )?;
    Ok(status
        .split('\0')
        .filter_map(|e| e.get(3..))
        .map(String::from)
        .collect())
}

/// A row that applies changes starts only from a tree that is its tip: every change found after it
/// is then the row's, and what an earlier run could not commit keeps the row red.
pub fn ready(root: &Path) -> Result<(), String> {
    match dirty(root)? {
        d if d.is_empty() => Ok(()),
        d => Err(format!("this row commits what it changes, so it does not start over uncommitted changes to {}; commit them and run the checks again", d.join(", "))),
    }
}

/// Commits, on the bound item's own branch, the paths a row changed, and only those; returns them.
pub fn commit(root: &Path, bead: &str, row: &str) -> Result<Vec<String>, String> {
    let fixed = dirty(root)?;
    if fixed.is_empty() {
        return Ok(fixed);
    }
    let own = format!("spira/{bead}");
    let on = git(
        root,
        spira_config::bounded::CALL_TIMEOUT_SECS,
        &["symbolic-ref", "--short", "-q", "HEAD"],
    )
    .unwrap_or_default();
    if bead.is_empty() || on.trim() != own {
        return Err(format!("the row changed {}, left uncommitted: only a bound item's own branch ({own}) is committed to", fixed.join(", ")));
    }
    let subject = format!("{bead}: apply the fixes the {row} check made");
    let mut args = vec!["commit", "-q", "-m", &subject, "--"];
    args.extend(fixed.iter().map(String::as_str));
    git(root, COMMIT_SECS, &args)?;
    Ok(fixed)
}
