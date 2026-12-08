//! The submit fence for a removal the active release still reads: the round that judges a branch
//! is run by that release, so what it reads leaves the tree only after a release stops reading it.

use spira_config::{recipe, round_reads};
use std::path::Path;

/// The tree paths this binary's release declares it reads; `work` ships with that release.
pub const DECLARED: [&str; 14] = union();

const fn union<const N: usize>() -> [&'static str; N] {
    let mut out = [""; N];
    let (mut len, mut i) = (0, 0);
    let tagged = recipe::PATHS.len() + recipe::TAG_INPUTS.len();
    while i < tagged + round_reads::TREE_READS.len() {
        let path = if i < recipe::PATHS.len() {
            recipe::PATHS[i]
        } else if i < tagged {
            recipe::TAG_INPUTS[i - recipe::PATHS.len()]
        } else {
            round_reads::TREE_READS[i - tagged]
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
    assert!(
        len == N,
        "DECLARED's length is not the number of distinct declared paths"
    );
    out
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

#[cfg(test)]
mod tests {
    use super::*;

    fn deleted(paths: &str) -> Option<String> {
        Some(paths.to_string())
    }

    #[test_id(tjfwsmj)]
    #[test]
    fn deleting_a_declared_input_is_refused_naming_it_and_the_release_only() {
        let e = refusal(deleted("flake.lock\ndocs/x.md\n"), &DECLARED, "abc").unwrap_err();
        assert!(
            e.contains("flake.lock") && e.contains("abc") && !e.contains("docs/x.md"),
            "{e}"
        );
    }

    #[test_id(tn4zdaq)]
    #[test]
    fn a_path_the_release_no_longer_declares_may_be_deleted() {
        let without: Vec<&str> = DECLARED
            .iter()
            .copied()
            .filter(|p| *p != "flake.lock")
            .collect();
        assert_eq!(
            refusal(deleted("flake.lock\ndocs/x.md\n"), &without, "abc"),
            Ok(())
        );
    }

    #[test_id(te6o43d)]
    #[test]
    fn an_undeclared_deletion_passes_and_an_unreadable_diff_refuses() {
        assert_eq!(refusal(deleted("docs/x.md\n"), &DECLARED, "abc"), Ok(()));
        assert!(refusal(None, &DECLARED, "abc").is_err());
    }

    #[test_id(tnhzy59)]
    #[test]
    fn declared_is_exactly_the_recipe_tag_inputs_and_round_tree_reads_once_each() {
        let want: std::collections::BTreeSet<&str> = recipe::PATHS
            .iter()
            .chain(&recipe::TAG_INPUTS)
            .chain(&round_reads::TREE_READS)
            .copied()
            .collect();
        let got: std::collections::BTreeSet<&str> = DECLARED.iter().copied().collect();
        assert_eq!(got, want);
        assert_eq!(DECLARED.len(), want.len(), "a path is listed twice");
    }

    #[test_id(tvxiu89)]
    #[test]
    fn deleting_a_file_the_round_opens_by_name_is_refused_naming_each() {
        let e = refusal(
            deleted("spira/coverage-round.sh\ntools/test-sandbox/runner\n"),
            &DECLARED,
            "abc",
        )
        .unwrap_err();
        assert!(
            e.contains("spira/coverage-round.sh") && e.contains("tools/test-sandbox/runner"),
            "{e}"
        );
    }

    #[test_id(t436qf7)]
    #[test]
    fn deleting_a_suite_passes_because_the_corpus_is_read_from_the_branch() {
        assert_eq!(
            refusal(deleted("spira/test-foo.sh\n"), &DECLARED, "abc"),
            Ok(())
        );
    }
}
