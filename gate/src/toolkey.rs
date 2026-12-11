//! Which paths a gate tool is built from (DESIGN.md "Tools from the active release").
//!
//! A gate run takes each `bin` tool from the active release unless the tree under test changes
//! that tool's own source: the workspace packages in its dependency closure (normal and build
//! dependencies, not dev) and the workspace-wide build inputs: root `Cargo.toml`, the toolchain
//! pin, `.cargo/`, and the `Cargo.lock` entries its build resolves. Within a member only what its
//! compile reads counts: not its tests, benches, examples, markdown or `task.toml` unless a source
//! includes them.

use crate::compose::Member;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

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

/// One closure member's directory and what its compile reads there beyond `.rs` sources and
/// `Cargo.toml`: the files its sources include, or every file when it cannot be told.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Compiled {
    pub dir: String,
    pub includes: BTreeSet<String>,
    pub everything: bool,
}

const TEST_DIRS: [&str; 3] = ["tests", "benches", "examples"];

impl Compiled {
    /// A member read as a whole directory.
    pub fn whole(dir: &str) -> Compiled {
        Compiled {
            dir: dir.to_string(),
            everything: true,
            ..Compiled::default()
        }
    }

    /// The member at `dir` in the tree at `tree`: its includes found from the sources, and all of
    /// it when it has a build script of its own or an include whose path is not a literal.
    pub fn scan(tree: &Path, dir: &str) -> Compiled {
        let mut c = Compiled {
            dir: dir.to_string(),
            everything: dir.is_empty() || tree.join(dir).join("build.rs").is_file(),
            ..Compiled::default()
        };
        c.manifest(tree);
        let mut files = Vec::new();
        c.everything |= !rs_files(tree, dir, &mut files);
        for f in files {
            let Ok(text) = std::fs::read_to_string(tree.join(&f)) else {
                c.everything = true;
                continue;
            };
            let here = f.rsplit_once('/').map_or("", |(d, _)| d);
            let (lits, opaque) = include_literals(&text);
            c.everything |= opaque;
            for l in lits {
                let rel = l.strip_prefix('/').unwrap_or(&l);
                if rel.len() == l.len() {
                    c.includes.insert(normal(&format!("{here}/{l}")));
                }
                c.includes.insert(normal(&format!("{dir}/{rel}")));
            }
        }
        c
    }

    /// A `build` script of the manifest's own makes the crate whole; a target `path` joins the
    /// includes. A manifest that cannot be read or parsed leaves the crate whole.
    fn manifest(&mut self, tree: &Path) {
        let at = tree.join(&self.dir).join("Cargo.toml");
        let text = match std::fs::read_to_string(&at) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => {
                self.everything = true;
                return;
            }
        };
        let Ok(t) = toml::from_str::<toml::Table>(&text) else {
            self.everything = true;
            return;
        };
        if t.get("package")
            .and_then(|p| p.get("build"))
            .is_some_and(|b| b.as_bool() != Some(false))
        {
            self.everything = true;
        }
        let mut paths = Vec::new();
        for key in ["lib", "bin", "test", "bench", "example"] {
            match t.get(key) {
                Some(toml::Value::Table(x)) => paths.extend(x.get("path")),
                Some(toml::Value::Array(xs)) => {
                    paths.extend(xs.iter().filter_map(|x| x.get("path")))
                }
                _ => {}
            }
        }
        for p in paths.iter().filter_map(|p| p.as_str()) {
            self.includes.insert(normal(&format!("{}/{p}", self.dir)));
        }
    }

    fn reads(&self, rel: &str) -> bool {
        if !(self.dir.is_empty() || rel == self.dir || rel.starts_with(&format!("{}/", self.dir))) {
            return false;
        }
        let inside = rel
            .strip_prefix(self.dir.as_str())
            .map_or(rel, |r| r.trim_start_matches('/'));
        let top = inside.split('/').next().unwrap_or("");
        if self.includes.contains(rel) {
            return true;
        }
        if self.everything {
            return true;
        }
        if TEST_DIRS.contains(&top) && inside.contains('/') {
            return false;
        }
        let inert = inside.ends_with(".md") || inside.rsplit('/').next() == Some("task.toml");
        !inert
    }
}

/// Whether every directory under `rel` could be listed; one that does not exist is empty.
fn rs_files(tree: &Path, rel: &str, out: &mut Vec<String>) -> bool {
    let rd = match std::fs::read_dir(tree.join(rel)) {
        Ok(rd) => rd,
        Err(e) => return e.kind() == std::io::ErrorKind::NotFound,
    };
    let mut listed = true;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let at = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        match e.file_type() {
            Ok(t) if t.is_dir() && name != "target" && !name.starts_with('.') => {
                listed &= rs_files(tree, &at, out)
            }
            Ok(t) if t.is_file() && name.ends_with(".rs") => out.push(at),
            _ => {}
        }
    }
    listed
}

fn normal(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            p => out.push(p),
        }
    }
    out.join("/")
}

fn literal(rest: &str) -> Option<(&str, &str)> {
    let rest = rest.trim_start().strip_prefix('"')?;
    rest.split_once('"')
}

/// The string-literal paths a source names in `include_str!`, `include_bytes!`, `include!` and
/// `path = "…"`, and whether one of those names a path that is not a literal (and not the build's
/// own generated output), which leaves the source's reads unknown.
fn include_literals(text: &str) -> (Vec<String>, bool) {
    let mut lits = Vec::new();
    let mut opaque = false;
    for marker in ["include_str!", "include_bytes!", "include!"] {
        for (at, _) in text.match_indices(marker) {
            let arg = text[at + marker.len()..]
                .trim_start()
                .trim_start_matches(['(', '[', '{'])
                .trim_start();
            if let Some((l, _)) = literal(arg) {
                lits.push(l.to_string());
            } else if arg.starts_with("concat!") {
                let call: &str = arg.split(')').next().unwrap_or(arg);
                if call.contains("\"OUT_DIR\"") {
                    continue;
                }
                match arg
                    .split_once("\"CARGO_MANIFEST_DIR\"")
                    .and_then(|(_, r)| r.trim_start().strip_prefix(')'))
                    .and_then(|r| r.trim_start().strip_prefix(','))
                    .and_then(literal)
                {
                    Some((l, _)) => lits.push(l.to_string()),
                    None => opaque = true,
                }
            } else {
                opaque = true;
            }
        }
    }
    for (at, _) in text.match_indices("path") {
        let before = text[..at].chars().next_back();
        if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
            continue;
        }
        let Some(rest) = text[at + 4..].trim_start().strip_prefix('=') else {
            continue;
        };
        if let Some((l, _)) = literal(rest) {
            lits.push(l.to_string());
        }
    }
    (lits, opaque)
}

/// `rel` is a root input, a file one of `members` compiles, or a path a closure source reads
/// outside its own directory (`reads`).
pub fn covered(rel: &str, members: &[Compiled], reads: &[String]) -> bool {
    ROOT_INPUTS
        .iter()
        .any(|r| rel == *r || rel.starts_with(&format!("{r}/")))
        || members.iter().any(|m| m.reads(rel))
        || reads.iter().any(|r| source_reads::reads_path(r, rel))
}

/// The first of `changed` that a tool's build reads, if any, counting `Cargo.lock` as read.
pub fn first_touched<'c>(
    changed: &'c [String],
    members: &[Compiled],
    reads: &[String],
) -> Option<&'c str> {
    first_source_touch(changed, members, reads, || true)
}

/// The first of `changed` that a tool's build reads, if any; `Cargo.lock` counts only when
/// `lock_moved` says the tool's own entries in it changed.
pub fn first_source_touch<'c>(
    changed: &'c [String],
    members: &[Compiled],
    reads: &[String],
    mut lock_moved: impl FnMut() -> bool,
) -> Option<&'c str> {
    changed.iter().map(String::as_str).find(|c| {
        if *c == LOCK {
            lock_moved()
        } else {
            covered(c, members, reads)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(files: &[(&str, &str)]) -> testkit::TempDir {
        let t = testkit::TempDir::new("toolkey");
        for (p, c) in files {
            let at = t.path().join(p);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(at, c).unwrap();
        }
        t
    }

    fn reads(t: &testkit::TempDir, dir: &str, rel: &str) -> bool {
        covered(rel, &[Compiled::scan(t.path(), dir)], &[])
    }

    #[test_id(tw3kb7a)]
    #[test]
    fn a_compile_reads_sources_and_manifest_but_not_docs_task_toml_or_test_targets() {
        let t = tree(&[("c/src/lib.rs", "fn f() {}")]);
        for p in [
            "c/src/lib.rs",
            "c/src/new.rs",
            "c/Cargo.toml",
            "c/data.json",
        ] {
            assert!(reads(&t, "c", p), "{p}");
        }
        for p in [
            "c/README.md",
            "c/x/task.toml",
            "c/tests/support/a.rs",
            "c/benches/b.rs",
            "c/examples/e.rs",
        ] {
            assert!(!reads(&t, "c", p), "{p}");
        }
    }

    #[test_id(tf5ye1j)]
    #[test]
    fn a_file_a_source_includes_is_read_wherever_it_lies() {
        let t = tree(&[(
            "c/src/lib.rs",
            "const A: &str = include_str!(\"../README.md\");\n#[path = \"../tests/h.rs\"] mod h;\nconst B: &[u8] = include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/x/task.toml\"));\ninclude!(concat!(env!(\"OUT_DIR\"), \"/gen.rs\"));",
        )]);
        for p in ["c/README.md", "c/tests/h.rs", "c/x/task.toml"] {
            assert!(reads(&t, "c", p), "{p}");
        }
        assert!(!reads(&t, "c", "c/other.md"));
    }

    #[test_id(tn9dq0u)]
    #[test]
    fn an_include_that_names_no_literal_or_a_build_script_reads_the_whole_crate() {
        let t = tree(&[("a/src/lib.rs", "include_str!(PATH);")]);
        assert!(reads(&t, "a", "a/README.md"));
        let t = tree(&[("b/build.rs", "fn main() {}"), ("b/src/lib.rs", "")]);
        assert!(reads(&t, "b", "b/data/x.md"));
    }

    #[test_id(tm2sz8v)]
    #[test]
    fn a_path_a_closure_source_reads_outside_its_crate_counts() {
        let t = tree(&[("c/src/lib.rs", "")]);
        let m = [Compiled::scan(t.path(), "c")];
        assert!(covered("d/task.toml", &m, &["d".to_string()]));
        assert!(!covered("d/task.toml", &m, &[]));
    }

    #[test_id(tb6vh4c)]
    #[test]
    fn a_manifests_build_script_or_target_path_is_read_by_the_compile() {
        let t = tree(&[
            (
                "a/Cargo.toml",
                "[package]\nname = \"a\"\nbuild = \"../x/b.rs\"\n",
            ),
            (
                "b/Cargo.toml",
                "[package]\nname = \"b\"\n[[bin]]\nname = \"b\"\npath = \"tests/main.rs\"\n",
            ),
            ("c/Cargo.toml", "not toml ["),
        ]);
        assert!(reads(&t, "a", "a/README.md"));
        assert!(reads(&t, "b", "b/tests/main.rs"));
        assert!(!reads(&t, "b", "b/tests/other.rs"));
        assert!(reads(&t, "c", "c/README.md"));
    }
}
