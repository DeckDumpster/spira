//! Which paths a gate tool is built from (DESIGN.md "Tools from the active release").
//!
//! A gate run takes each `bin` tool from the active release unless the tree under test changes
//! that tool's own source: the workspace packages in its dependency closure (normal and build
//! dependencies, not dev) and the workspace-wide build inputs: root `Cargo.toml`, the toolchain
//! pin, `.cargo/`, and the `Cargo.lock` entries its build resolves.

use crate::compose::Member;
use std::collections::BTreeSet;
use std::path::PathBuf;

pub use spira_config::input_hash::ROOT_INPUTS;

pub const LOCK: &str = "Cargo.lock";

/// The workspace members the `pkgs` binaries are built from: each package and, transitively,
/// its normal and build dependencies. Err names a package that is not a workspace member.
pub fn closure<'m>(members: &'m [Member], pkgs: &[String]) -> Result<Vec<&'m Member>, String> {
    let mut seen = BTreeSet::new();
    let mut todo: Vec<String> = pkgs.to_vec();
    while let Some(n) = todo.pop() {
        if seen.contains(&n) {
            continue;
        }
        let m = members
            .iter()
            .find(|m| m.name == n)
            .ok_or_else(|| format!("{n} is not a workspace member"))?;
        todo.extend(m.build_deps.iter().cloned());
        seen.insert(n);
    }
    Ok(members.iter().filter(|m| seen.contains(&m.name)).collect())
}

/// `rel` lies inside one of `dirs` (or is one), or is a root input.
pub fn covered(rel: &str, dirs: &[String]) -> bool {
    ROOT_INPUTS
        .iter()
        .any(|r| rel == *r || rel.starts_with(&format!("{r}/")))
        || dirs
            .iter()
            .any(|d| d.is_empty() || rel == d || rel.starts_with(&format!("{d}/")))
}

/// The first of `changed` that a tool's build reads, if any, counting `Cargo.lock` as read.
pub fn first_touched<'c>(changed: &'c [String], dirs: &[String]) -> Option<&'c str> {
    first_source_touch(changed, dirs, || true)
}

/// The first of `changed` that a tool's build reads, if any; `Cargo.lock` counts only when
/// `lock_moved` says the tool's own entries in it changed.
pub fn first_source_touch<'c>(
    changed: &'c [String],
    dirs: &[String],
    mut lock_moved: impl FnMut() -> bool,
) -> Option<&'c str> {
    changed.iter().map(String::as_str).find(|c| {
        if *c == LOCK {
            lock_moved()
        } else {
            covered(c, dirs)
        }
    })
}

/// The `Cargo.lock` entries a build of the `closure` members resolves, each rendered whole: the
/// members' own entries and every package their dependency lists reach, leaving out workspace
/// members outside the closure (a dev dependency's edge). External dev dependencies of the
/// closure members are kept: the lockfile does not tell them apart.
pub fn lock_entries(
    lock: &str,
    closure: &[&str],
    workspace: &[&str],
) -> Result<BTreeSet<String>, String> {
    let t: toml::Table = toml::from_str(lock).map_err(|e| format!("{LOCK}: {e}"))?;
    let pkgs = t
        .get("package")
        .and_then(|p| p.as_array())
        .ok_or_else(|| format!("{LOCK}: no [[package]] entries"))?;
    let field = |i: usize, k: &str| pkgs[i].get(k).and_then(|v| v.as_str());
    let local = |i: usize| pkgs[i].get("source").is_none();
    let mut todo: Vec<usize> = (0..pkgs.len())
        .filter(|&i| local(i) && field(i, "name").is_some_and(|n| closure.contains(&n)))
        .collect();
    let mut seen = BTreeSet::new();
    while let Some(i) = todo.pop() {
        if !seen.insert(i) {
            continue;
        }
        let deps = pkgs[i].get("dependencies").and_then(|d| d.as_array());
        for d in deps.into_iter().flatten().filter_map(|d| d.as_str()) {
            let mut words = d.split_whitespace();
            let Some(name) = words.next() else { continue };
            if workspace.contains(&name) && !closure.contains(&name) {
                continue;
            }
            let version = words.next();
            todo.extend((0..pkgs.len()).filter(|&j| {
                field(j, "name") == Some(name)
                    && version.is_none_or(|v| field(j, "version") == Some(v))
            }));
        }
    }
    Ok(seen.into_iter().map(|i| pkgs[i].to_string()).collect())
}

/// Where one `bin` tool of a trial comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Release,
    /// Built from the tree, because of this changed path or unreadable input.
    Tree(String),
}

/// Each `bin` package of a trial's definition, in `gate.steps` order, with where it comes from;
/// `release` is the active release's `bin` the release ones are read from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Choice {
    pub release: PathBuf,
    pub tools: Vec<(String, Source)>,
}

impl Choice {
    /// Every package built from the tree for `why`.
    pub fn all_tree(pkgs: Vec<String>, why: &str) -> Choice {
        Choice {
            release: PathBuf::new(),
            tools: pkgs
                .into_iter()
                .map(|p| (p, Source::Tree(why.to_string())))
                .collect(),
        }
    }

    pub fn tree_pkgs(&self) -> Vec<String> {
        self.tools
            .iter()
            .filter(|(_, s)| *s != Source::Release)
            .map(|(p, _)| p.clone())
            .collect()
    }

    /// `spira-lint:release,gate:tree(runtime/src/engine.rs)`: the gate log's `tools=` value.
    pub fn field(&self) -> String {
        self.tools
            .iter()
            .map(|(p, s)| match s {
                Source::Release => format!("{p}:release"),
                Source::Tree(why) => format!("{p}:tree({why})"),
            })
            .collect::<Vec<_>>()
            .join(",")
    }
}
