//! `lockfile-lint` — a Cargo.lock version bump needs a matching Cargo.toml change. Ported
//! from `spira/lockfile-lint.sh` (sp-4kws1; ported by sp-ufbkh). Contract: DESIGN.md.
//!
//! The pinned toolchain cannot stop a Cargo.lock that an earlier, unpinned `cargo build`
//! already bumped — resolving a registry package to a version the pinned toolchain cannot
//! parse, with no Cargo.toml edit to review. For every package whose locked version rises
//! between the base and this tree, some Cargo.toml diff since the base must name it.
//!
//! The bash fence skipped with exit 0 when it had no base, no Cargo.lock here or none at the
//! base. Each of those is a refusal here: a fence that cannot compare has not compared.

use crate::SyncCell as Cell;
use std::collections::{BTreeMap, BTreeSet};

use crate::{Entry, Finding, LintError, Rule, Tree};

const NAME: &str = "lockfile-lint";
const LOCK: &str = "Cargo.lock";

#[derive(Default)]
pub struct LockfileLint {
    /// Packages in this tree's lock, after a clean check.
    checked: Cell<Option<(usize, bool)>>,
}

/// `name -> versions` over a Cargo.lock's `[[package]]` tables.
pub fn package_versions(text: &str) -> Result<BTreeMap<String, BTreeSet<String>>, String> {
    let v: toml::Value = toml::from_str(text).map_err(|e| e.to_string())?;
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for p in v
        .get("package")
        .and_then(|p| p.as_array())
        .into_iter()
        .flatten()
    {
        if let (Some(n), Some(ver)) = (
            p.get("name").and_then(|x| x.as_str()),
            p.get("version").and_then(|x| x.as_str()),
        ) {
            out.entry(n.to_string())
                .or_default()
                .insert(ver.to_string());
        }
    }
    Ok(out)
}

/// The first three dot-separated parts as integers; `None` when any is not one (a
/// pre-release), which the lint does not judge.
pub fn version_tuple(v: &str) -> Option<Vec<u64>> {
    v.split('.')
        .take(3)
        .map(|p| p.parse::<u64>().ok())
        .collect()
}

/// `(name, base versions, the new version)` for each bump no Cargo.toml diff names.
pub fn offenders(
    base: &BTreeMap<String, BTreeSet<String>>,
    head: &BTreeMap<String, BTreeSet<String>>,
    toml_diff: &str,
) -> Vec<(String, Vec<String>, String)> {
    let named = |name: &str| {
        regex::Regex::new(&format!(r"\b{}\b", regex::escape(name)))
            .is_ok_and(|r| r.is_match(toml_diff))
    };
    let mut out = Vec::new();
    for (name, hv) in head {
        let Some(bv) = base.get(name) else { continue }; // a new package is not a bump
        for v in hv.difference(bv) {
            let Some(t) = version_tuple(v) else { continue };
            let bt: Vec<Vec<u64>> = bv.iter().filter_map(|b| version_tuple(b)).collect();
            if !bt.is_empty() && bt.iter().all(|b| *b < t) && !named(name) {
                out.push((name.clone(), bv.iter().cloned().collect(), v.clone()));
            }
        }
    }
    out
}

/// The `(name, version)` pairs each upgrade member's round merge added to the lock, from the
/// merges that touched no Cargo.toml.
fn refreshed_by_members(tree: &Tree, base: &str) -> Result<BTreeSet<(String, String)>, LintError> {
    let text = |args: &[&str]| {
        tree.git(args)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .map_err(LintError::Refused)
    };
    let range = format!("{base}..HEAD");
    let merges = text(&[
        "log",
        "--first-parent",
        "--merges",
        "--format=%H %s",
        &range,
    ])?;
    let mut out = BTreeSet::new();
    for (sha, subject) in merges.lines().filter_map(|l| l.split_once(' ')) {
        let member = subject
            .strip_prefix("spira: land ")
            .and_then(|s| s.split_whitespace().next());
        if !member.is_some_and(|id| tree.is_upgrade_member(id)) {
            continue;
        }
        let first = format!("{sha}^1");
        if !text(&["diff", &first, sha, "--", "*Cargo.toml"])?
            .trim()
            .is_empty()
        {
            continue;
        }
        let versions = |rev: &str| {
            package_versions(&text(&["show", &format!("{rev}:{LOCK}")])?)
                .map_err(|e| LintError::Refused(format!("{LOCK} at {rev} does not parse: {e}")))
        };
        let before = versions(&first)?;
        for (name, after) in versions(sha)? {
            let had = before.get(&name);
            for v in after {
                if !had.is_some_and(|h| h.contains(&v)) {
                    out.insert((name.clone(), v));
                }
            }
        }
    }
    Ok(out)
}

impl Rule for LockfileLint {
    fn name(&self) -> &'static str {
        NAME
    }

    fn applies_to(&self, e: &Entry) -> bool {
        e.path == LOCK
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        self.checked.set(None);
        let base = tree.base_commit()?;
        let head = std::fs::read_to_string(tree.root.join(LOCK))
            .map_err(|_| LintError::Refused(format!("no {LOCK} in this tree — nothing to lint")))?;
        let prior = tree.show(&base, LOCK).ok_or_else(|| {
            LintError::Refused(format!(
                "no {LOCK} at the base {} — nothing to compare a bump against",
                tree.base.as_deref().unwrap_or_default()
            ))
        })?;
        let bad_lock = |which: &str, e: String| {
            LintError::Refused(format!("{which} {LOCK} does not parse: {e}"))
        };
        let head = package_versions(&head).map_err(|e| bad_lock("this tree's", e))?;
        let prior = package_versions(&prior).map_err(|e| bad_lock("the base's", e))?;
        if head.is_empty() {
            return Err(LintError::Refused(format!(
                "{LOCK} locks no package — nothing to lint"
            )));
        }
        let diff = tree
            .git(&["diff", &base, "--", "*Cargo.toml"])
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .map_err(LintError::Refused)?;
        let bumps = offenders(&prior, &head, &diff);
        let refresh = tree.is_upgrade_item() && diff.trim().is_empty();
        let brought = if bumps.is_empty() || refresh || !tree.has_upgrade_members() {
            BTreeSet::new()
        } else {
            refreshed_by_members(tree, &base)?
        };
        let out: Vec<Finding> = bumps
            .iter()
            .filter(|(n, _, v)| !refresh && !brought.contains(&(n.clone(), v.clone())))
            .map(|(n, bv, hv)| Finding {
                rule: NAME,
                path: LOCK.into(),
                line: None,
                message: format!(
                    "{n} {} -> {hv} with no matching Cargo.toml change",
                    bv.join("/")
                ),
            })
            .collect();
        if out.is_empty() {
            self.checked.set(Some((
                head.values().map(BTreeSet::len).sum(),
                !bumps.is_empty() && (refresh || !brought.is_empty()),
            )));
        }
        Ok(out)
    }

    fn checked(&self) -> Option<(usize, String)> {
        self.checked.get().map(|(n, refreshed)| {
            let unit = if refreshed {
                "packages (version bumps allowed: an upgrade item refreshes the lock, Cargo.toml untouched)"
            } else {
                "packages"
            };
            (n, unit.into())
        })
    }

    fn hint(&self) -> &'static str {
        "Change Cargo.lock only with its matching Cargo.toml change, and regenerate a drifted lockfile under rust-toolchain.toml."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(LockfileLint::default())]
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE_LOCK: &str = "[[package]]\nname = \"serde\"\nversion = \"1.0.1\"\n";
    const HEAD_LOCK: &str = "[[package]]\nname = \"serde\"\nversion = \"1.0.2\"\n";

    fn run(upgrade: bool, toml_diff: &'static str) -> (Vec<Finding>, Option<(usize, String)>) {
        let t = crate::testutil::TempDir::new("lockfile");
        t.write(LOCK, HEAD_LOCK);
        let dir = t.path();
        let tree = Tree::from_paths(dir, [LOCK], std::iter::empty::<&str>())
            .with_base(Some("main".into()))
            .with_upgrade_item(upgrade)
            .with_git(Box::new(move |a| match a[0] {
                "rev-parse" => Ok(b"B\n".to_vec()),
                "merge-base" => Ok(b"B\n".to_vec()),
                "show" => Ok(BASE_LOCK.as_bytes().to_vec()),
                "diff" => Ok(toml_diff.as_bytes().to_vec()),
                _ => Err("unexpected".into()),
            }));
        let rule = LockfileLint::default();
        let found = rule.check(&tree).unwrap();
        (found, rule.checked())
    }

    #[test_id(tlk8w2e)]
    #[test]
    fn an_upgrade_item_refreshes_the_lock_and_says_so_while_any_other_bump_stays_refused() {
        let (found, checked) = run(false, "");
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(checked.is_none());

        let (found, checked) = run(true, "");
        assert!(found.is_empty(), "{found:?}");
        assert!(checked.unwrap().1.contains("an upgrade item"));

        let (found, _) = run(true, "+name = \"other\"\n");
        assert_eq!(
            found.len(),
            1,
            "an upgrade item that edits a manifest is judged as any: {found:?}"
        );
    }

    #[test_id(tvr9qsx)]
    #[test]
    fn version_tuple_reads_three_integer_parts() {
        assert_eq!(version_tuple("1.2.3"), Some(vec![1, 2, 3]));
        assert_eq!(version_tuple("1.2.3-rc.1"), None);
        assert!(version_tuple("1.10.0") > version_tuple("1.9.9"));
    }
}
