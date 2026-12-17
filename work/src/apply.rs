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

fn own_branch(bead: &str, on: &str, fixed: &[String]) -> Result<(), String> {
    let own = format!("spira/{bead}");
    if bead.is_empty() || on != own {
        return Err(format!("the row changed {}, left uncommitted: only a bound item's own branch ({own}) is committed to", fixed.join(", ")));
    }
    Ok(())
}

fn subject(bead: &str, row: &str) -> String {
    format!("{bead}: apply the fixes the {row} check made")
}

/// [`commit`] for a row that ran confined, on its checkout `tree`, which holds whatever it wrote:
/// read as data through a git directory of the host's own, with no hook and no filter defined.
/// Moves the session's branch and index, never its work tree; `None` when the row changed nothing.
pub fn commit_confined(
    session: &crate::confined::Session,
    tree: &Path,
    row: &str,
) -> Result<Option<(String, Vec<String>)>, String> {
    use testenv::confined::git;
    let beside = tree.parent().ok_or("the checkout has no parent")?;
    let (dir, index) = (beside.join("apply.git"), beside.join("apply.index"));
    git(
        beside,
        &[],
        &["init", "-q", "--bare", &dir.to_string_lossy()],
    )?;
    let objects = session.common.join("objects");
    let env = [
        ("GIT_DIR", dir.as_path()),
        ("GIT_OBJECT_DIRECTORY", objects.as_path()),
        ("GIT_INDEX_FILE", index.as_path()),
        ("GIT_WORK_TREE", tree),
    ];
    let parent = session.source.commit.as_str();
    git(tree, &env, &["read-tree", parent])?;
    git(tree, &env, &["add", "-u"])?;
    let written = git(tree, &env, &["write-tree"])?;
    let changed = git(
        tree,
        &env,
        &[
            "diff-tree",
            "-r",
            "--name-only",
            "--no-renames",
            "-z",
            parent,
            &written,
        ],
    )?;
    let fixed: Vec<String> = changed
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(String::from)
        .collect();
    if fixed.is_empty() {
        return Ok(None);
    }
    let branch = session.source.branch.as_str();
    own_branch(&session.bead, branch, &fixed)?;
    let common = format!("--git-dir={}", session.common.display());
    let tip = self::git(
        &session.source.repo,
        COMMIT_SECS,
        &[
            &common,
            "commit-tree",
            &written,
            "-p",
            parent,
            "-m",
            &subject(&session.bead, row),
        ],
    )?;
    let tip = tip.trim().to_string();
    let at = format!("refs/heads/{branch}");
    git(
        &session.source.repo,
        &[],
        &[&common, "update-ref", &at, &tip, parent],
    )?;
    let host = format!("--git-dir={}", session.git_dir.display());
    git(&session.source.repo, &[], &[&host, "read-tree", &tip])?;
    Ok(Some((tip, fixed)))
}

/// Commits, on the bound item's own branch, the paths a row changed, and only those; returns them.
pub fn commit(root: &Path, bead: &str, row: &str) -> Result<Vec<String>, String> {
    let fixed = dirty(root)?;
    if fixed.is_empty() {
        return Ok(fixed);
    }
    let on = git(
        root,
        spira_config::bounded::CALL_TIMEOUT_SECS,
        &["symbolic-ref", "--short", "-q", "HEAD"],
    )
    .unwrap_or_default();
    own_branch(bead, on.trim(), &fixed)?;
    let subject = subject(bead, row);
    let mut args = vec!["commit", "-q", "-m", &subject, "--"];
    args.extend(fixed.iter().map(String::as_str));
    git(root, COMMIT_SECS, &args)?;
    Ok(fixed)
}
