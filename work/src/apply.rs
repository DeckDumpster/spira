//! A `[[check]]` row that applies changes to the tree, and the commit of what it changed.

use std::collections::BTreeMap;
use std::path::Path;

/// The word in a row's `run` that says the row applies changes. A word of the command, not a new
/// key: the release in force refuses a checks file with a key it does not know.
const APPLIES: &str = "--fix";

pub fn applies(run: &str) -> bool {
    crate::done_argv(run).iter().any(|w| w == APPLIES)
}

/// The tracked paths that differ from `HEAD`, with the content each holds (`None`: no file).
pub type Dirty = BTreeMap<String, Option<Vec<u8>>>;

fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let o = spira_config::bounded::bounded("git").arg("--literal-pathspecs").args(args).current_dir(root).output().map_err(|e| format!("git {}: {e}", args[0]))?;
    if !o.status.success() {
        return Err(format!("git {} failed: {}{}", args[0], String::from_utf8_lossy(&o.stdout).trim(), String::from_utf8_lossy(&o.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

pub fn dirty(root: &Path) -> Result<Dirty, String> {
    let status = git(root, &["status", "--porcelain", "-z", "--no-renames", "--untracked-files=no"])?;
    Ok(status.split('\0').filter_map(|e| e.get(3..)).map(|p| (p.to_string(), std::fs::read(root.join(p)).ok())).collect())
}

/// Commits, on the bound item's own branch, the paths a row changed since `before`, and only
/// those; returns them. A path that already held uncommitted changes cannot be committed without
/// sweeping them in, so a row that changed one is an error, after the others are committed.
pub fn commit(root: &Path, before: &Dirty, bead: &str, row: &str) -> Result<Vec<String>, String> {
    let after = dirty(root)?;
    let mixed: Vec<&str> = before.iter().filter(|(p, held)| std::fs::read(root.join(p)).ok() != **held).map(|(p, _)| p.as_str()).collect();
    let fixed: Vec<String> = after.into_keys().filter(|p| !before.contains_key(p)).collect();
    if mixed.is_empty() && fixed.is_empty() {
        return Ok(fixed);
    }
    let own = format!("spira/{bead}");
    if bead.is_empty() || git(root, &["symbolic-ref", "--short", "-q", "HEAD"]).ok().map(|b| b.trim().to_string()) != Some(own.clone()) {
        return Err(format!("the row changed files that are left uncommitted: only a bound item's own branch ({own}) is committed to"));
    }
    if !fixed.is_empty() {
        let subject = format!("{bead}: apply the fixes the {row} check made");
        let mut args = vec!["commit", "-q", "-m", &subject, "--"];
        args.extend(fixed.iter().map(String::as_str));
        git(root, &args)?;
    }
    if !mixed.is_empty() {
        return Err(format!("the row changed files that already held uncommitted changes, so they are not committed: {}; commit them and run the checks again", mixed.join(", ")));
    }
    Ok(fixed)
}
