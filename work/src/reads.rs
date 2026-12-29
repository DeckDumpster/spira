//! The submit fence for a removal the active release still reads: the round that judges a branch
//! is run by that release, so what it reads leaves the tree only after a release stops reading it.

use spira_config::{recipe, round_reads};
use std::path::Path;

/// The tree paths this binary's release declares it reads; `work` ships with that release.
const TAGGED: usize = recipe::PATHS.len() + recipe::TAG_INPUTS.len();
const ALL: usize = TAGGED + round_reads::TREE_READS.len();
const UNION: ([&str; ALL], usize) = union();
pub const DECLARED: &[&str] = UNION.0.split_at(UNION.1).0;

/// The distinct paths of the three sources, and how many there are.
const fn union() -> ([&'static str; ALL], usize) {
    let mut out = [""; ALL];
    let (mut len, mut i) = (0, 0);
    while i < ALL {
        let path = if i < recipe::PATHS.len() {
            recipe::PATHS[i]
        } else if i < TAGGED {
            recipe::TAG_INPUTS[i - recipe::PATHS.len()]
        } else {
            round_reads::TREE_READS[i - TAGGED]
        };
        let (mut j, mut seen) = (0, false);
        while j < len {
            seen |= same(out[j].as_bytes(), path.as_bytes());
            j += 1;
        }
        if !seen {
            out[len] = path;
            len += 1;
        }
        i += 1;
    }
    (out, len)
}

const fn same(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

fn git_at(cwd: &Path, args: &[&str]) -> Option<String> {
    let o = spira_config::bounded::bounded("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// Refuses a submit to the home repository whose branch removes something the active release
/// reads; a release or landing ref that cannot be identified refuses. Registry, release and
/// the home repository's setting are all read from `env` and the process config.
pub fn reads_gate(
    cwd: &Path,
    env: &std::collections::BTreeMap<String, String>,
) -> Result<(), String> {
    let root = git_at(cwd, &["rev-parse", "--show-toplevel"]).ok_or("not inside a git worktree")?;
    let common = git_at(
        cwd,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .ok_or("cannot read the git dir")?;
    let checkout = Path::new(&common)
        .parent()
        .ok_or("cannot find the checkout")?;
    let reg = spira_config::repos::Registry::from_env_checkout(env.clone(), checkout);
    let checkout = checkout.to_string_lossy();
    if reg.name_at(&checkout).as_deref() != Some(reg.home_repo()) {
        return Ok(());
    }
    let land = spira_config::repos::landref(&reg, &checkout).ok_or("the landing ref cannot be resolved, so the branch cannot be checked for removals the active release reads")?;
    let release = env.get(spira_config::RELEASE_ENV);
    let ships_release = spira_config::process::home_repo_ships_release()?;
    submit_gate(
        Path::new(&root),
        &land,
        release.map(String::as_str),
        reg.home_repo(),
        ships_release,
    )
}

/// A submit to the home repository: judged against the release in force unless that release is of
/// another repository, or the home repository ships no release.
pub fn submit_gate(
    root: &Path,
    land: &str,
    release: Option<&str>,
    home_repo: &str,
    ships_release: bool,
) -> Result<(), String> {
    if !ships_release || release_of_another_repository(release, home_repo) {
        return Ok(());
    }
    gate(root, land, &release_commit(root, release)?)
}

/// Judges the branch at `root` against `land` for the active release at commit `release`.
pub fn gate(root: &Path, land: &str, release: &str) -> Result<(), String> {
    let out = spira_config::bounded::bounded("git")
        .arg("-C")
        .arg(root)
        .args([
            "diff",
            "--name-only",
            "--no-renames",
            "--diff-filter=D",
            &format!("{land}...HEAD"),
        ])
        .output()
        .ok()
        .filter(|o| o.status.success());
    let paths = refusal(
        out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()),
        &DECLARED,
        release,
    );
    let keys = ::gate::fixture::drops_keys(root, land).and_then(|drops| match drops {
        true => {
            ::gate::fixture::against_rev(root, release, &format!("the active release {release}"))
        }
        false => Ok(()),
    });
    let refused: Vec<String> = [paths, keys].into_iter().filter_map(Result::err).collect();
    if refused.is_empty() {
        Ok(())
    } else {
        Err(refused.join("; "))
    }
}

/// The value of the `key` line of the `MANIFEST` in the release directory `release`.
fn manifest_value(release: &Path, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(release.join("MANIFEST")).ok()?;
    text.lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix(' '))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Whether the release at `release` (`$SPIRA_RELEASE`) records, in its `MANIFEST`, that it was built
/// from a repository other than `home_repo`: nothing a branch of `home_repo` deletes is read by it.
pub fn release_of_another_repository(release: Option<&str>, home_repo: &str) -> bool {
    let Some(dir) = release
        .filter(|v| !v.is_empty())
        .and_then(|d| std::fs::canonicalize(d).ok())
    else {
        return false;
    };
    manifest_value(&dir, "repo").is_some_and(|repo| repo != home_repo)
}

/// The commit the release directory `release` (`$SPIRA_RELEASE`) was built from, in the repository at `root`:
/// the one its `MANIFEST` records, else the one its directory is named for.
pub fn release_commit(root: &Path, release: Option<&str>) -> Result<String, String> {
    let dir = release
        .filter(|v| !v.is_empty())
        .ok_or("SPIRA_RELEASE is not set, so what the active release reads cannot be known")?;
    let dir = std::fs::canonicalize(dir)
        .map_err(|e| format!("SPIRA_RELEASE={dir} cannot be resolved: {e}"))?;
    let named = || {
        dir.file_name()
            .ok_or_else(|| format!("the release directory {} has no name", dir.display()))
            .map(|n| n.to_string_lossy().into_owned())
    };
    let sha = match manifest_value(&dir, "commit") {
        Some(c) => c,
        None => named()?,
    };
    let found = spira_config::bounded::bounded("git")
        .arg("-C")
        .arg(root)
        .args(["cat-file", "-e", &format!("{sha}^{{commit}}")])
        .output();
    if !found.is_ok_and(|o| o.status.success()) {
        return Err(format!("the active release directory {} is not named for a commit of this repository: git finds no commit {sha}", dir.display()));
    }
    Ok(sha)
}

/// `deleted`: the paths the branch deletes against its landing ref, `None` when they cannot be read.
pub fn refusal(deleted: Option<String>, declared: &[&str], release: &str) -> Result<(), String> {
    let Some(deleted) = deleted else {
        return Err("cannot read the branch's diff against its landing ref to look for removals the active release reads".into());
    };
    let bad: Vec<&str> = deleted.lines().filter(|p| declared.contains(p)).collect();
    if bad.is_empty() {
        return Ok(());
    }
    Err(format!(
        "the branch deletes path(s) the active release {release} reads: {}",
        bad.join(", ")
    ))
}
