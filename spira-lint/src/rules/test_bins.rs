//! `test-bins` — every `[package.metadata.spira] test-bins` entry is a workspace package that
//! builds a program. Contract: README.md.

use std::collections::{BTreeMap, BTreeSet};

use crate::SyncCell as Cell;
use crate::{Finding, LintError, Rule, Tree};

const NAME: &str = "test-bins";
const ROOT: &str = "Cargo.toml";

#[derive(Default)]
pub struct TestBins {
    checked: Cell<Option<usize>>,
}

struct Member {
    manifest: String,
    listed: Vec<String>,
    programs: BTreeSet<String>,
}

fn parse(path: &str, text: &str) -> Result<toml::Table, LintError> {
    text.parse()
        .map_err(|e| LintError::Refused(format!("{path}: {e}")))
}

/// The bin targets cargo gives the package at `dir`: the `[[bin]]` tables and, unless `autobins`
/// is off, `src/main.rs` and `src/bin/`.
fn programs(tree: &Tree, dir: &str, package: &str, doc: &toml::Table) -> BTreeSet<String> {
    let tables = doc
        .get("bin")
        .and_then(|b| b.as_array())
        .into_iter()
        .flatten();
    let mut out = BTreeSet::new();
    let mut claimed = BTreeSet::new();
    for t in tables {
        out.extend(t.get("name").and_then(|n| n.as_str()).map(String::from));
        claimed.extend(t.get("path").and_then(|p| p.as_str()));
    }
    if doc
        .get("package")
        .and_then(|p| p.get("autobins"))
        .and_then(|a| a.as_bool())
        == Some(false)
    {
        return out;
    }
    let prefix = format!("{dir}/");
    for rel in tree
        .entries
        .iter()
        .filter_map(|e| e.path.strip_prefix(&prefix))
        .filter(|rel| !claimed.contains(rel))
    {
        if rel == "src/main.rs" {
            out.insert(package.to_string());
        } else if let Some(bin) = rel.strip_prefix("src/bin/") {
            let name = bin
                .strip_suffix("/main.rs")
                .or_else(|| bin.strip_suffix(".rs"));
            out.extend(name.filter(|n| !n.contains('/')).map(String::from));
        }
    }
    out
}

fn members(tree: &Tree) -> Result<BTreeMap<String, Member>, LintError> {
    let root = parse(ROOT, &tree.read_text(ROOT))?;
    let mut out = BTreeMap::new();
    for dir in tree.workspace_members(&root).unwrap_or_default() {
        let manifest = format!("{dir}/{ROOT}");
        let doc = parse(&manifest, &tree.read_text(&manifest))?;
        let table = doc.get("package");
        let Some(package) = table.and_then(|p| p.get("name")).and_then(|n| n.as_str()) else {
            return Err(LintError::Refused(format!("{manifest}: names no package")));
        };
        let listed = match table
            .and_then(|p| p.get("metadata"))
            .and_then(|m| m.get("spira"))
            .and_then(|s| s.get("test-bins"))
        {
            None => Vec::new(),
            Some(v) => v
                .as_array()
                .and_then(|a| a.iter().map(|b| b.as_str().map(String::from)).collect())
                .ok_or_else(|| {
                    LintError::Refused(format!("{manifest}: test-bins must be an array of strings"))
                })?,
        };
        let programs = programs(tree, &dir, package, &doc);
        out.insert(
            package.to_string(),
            Member {
                manifest,
                listed,
                programs,
            },
        );
    }
    Ok(out)
}

fn why(members: &BTreeMap<String, Member>, entry: &str) -> Option<String> {
    let what = match members.get(entry) {
        Some(m) if !m.programs.is_empty() => return None,
        Some(_) => "a package that builds no program",
        None => "which is no package of the workspace",
    };
    let builders: Vec<&str> = members
        .iter()
        .filter(|(_, m)| m.programs.contains(entry))
        .map(|(package, _)| package.as_str())
        .collect();
    let instead = if builders.is_empty() {
        format!("no package builds a program {entry:?}")
    } else {
        format!(
            "the program {entry:?} is built by the package {}",
            builders.join(", ")
        )
    };
    Some(format!("`test-bins` names {entry:?}, {what}; {instead}"))
}

impl Rule for TestBins {
    fn name(&self) -> &'static str {
        NAME
    }

    fn applies_to(&self, e: &crate::Entry) -> bool {
        e.path == ROOT
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        self.checked.set(None);
        crate::scope(tree, self)?;
        let members = members(tree)?;
        let mut out = Vec::new();
        let mut checked = 0;
        for m in members.values() {
            for entry in &m.listed {
                checked += 1;
                if let Some(message) = why(&members, entry) {
                    out.push(Finding {
                        rule: NAME,
                        path: m.manifest.clone(),
                        line: None,
                        message,
                    });
                }
            }
        }
        if checked == 0 {
            return Err(LintError::Refused(
                "no workspace member declares test-bins — nothing to lint".into(),
            ));
        }
        if out.is_empty() {
            self.checked.set(Some(checked));
        }
        Ok(out)
    }

    fn checked(&self) -> Option<(usize, String)> {
        self.checked.get().map(|n| (n, "test-bins entries".into()))
    }

    fn hint(&self) -> &'static str {
        "Name in `test-bins` the workspace package that builds the program the tests run, which is not always the program's name."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(TestBins::default())]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn run(listed: &str) -> Result<Vec<String>, LintError> {
        let t = TempDir::new("test-bins");
        let files = [
            (
                ROOT,
                "[workspace]\nmembers = [\"batcher\", \"batcher-cut\", \"launchd-units\", \"main\", \"tools\", \"me\"]\n"
                    .to_string(),
            ),
            ("batcher/Cargo.toml", "[package]\nname = \"batcher\"\n".into()),
            ("batcher/src/lib.rs", String::new()),
            ("batcher-cut/Cargo.toml", "[package]\nname = \"batcher-cut\"\n[[bin]]\nname = \"batcher\"\npath = \"src/main.rs\"\n".into()),
            ("batcher-cut/src/main.rs", String::new()),
            ("launchd-units/Cargo.toml", "[package]\nname = \"launchd-units\"\n[[bin]]\nname = \"unit-supervise\"\n".into()),
            ("main/Cargo.toml", "[package]\nname = \"main\"\n".into()),
            ("main/src/main.rs", String::new()),
            ("tools/Cargo.toml", "[package]\nname = \"tools\"\n".into()),
            ("tools/src/bin/one.rs", String::new()),
            ("me/Cargo.toml", format!("[package]\nname = \"me\"\n[package.metadata.spira]\ntest-bins = [{listed}]\n")),
        ];
        for (path, body) in &files {
            t.write(path, body);
        }
        let tree = Tree::from_paths(
            t.path(),
            files.iter().map(|f| f.0),
            std::iter::empty::<&str>(),
        );
        Ok(TestBins::default()
            .check(&tree)?
            .into_iter()
            .map(|f| format!("{}: {}", f.path, f.message))
            .collect())
    }

    #[test_id(ttjhteu)]
    #[test]
    fn a_library_or_an_unknown_name_is_refused_naming_the_package_that_builds_the_program() {
        let got = run("\"batcher\", \"unit-supervise\", \"ghost\"").unwrap();
        assert_eq!(
            got,
            [
                "me/Cargo.toml: `test-bins` names \"batcher\", a package that builds no program; the program \"batcher\" is built by the package batcher-cut",
                "me/Cargo.toml: `test-bins` names \"unit-supervise\", which is no package of the workspace; the program \"unit-supervise\" is built by the package launchd-units",
                "me/Cargo.toml: `test-bins` names \"ghost\", which is no package of the workspace; no package builds a program \"ghost\"",
            ]
        );
    }

    #[test_id(tuw5ik7)]
    #[test]
    fn a_package_with_a_program_passes_however_cargo_finds_it() {
        let ok = "\"batcher-cut\", \"launchd-units\", \"main\", \"tools\"";
        assert!(run(ok).unwrap().is_empty());
    }

    #[test_id(tq1abli)]
    #[test]
    fn a_tree_that_declares_no_test_bins_refuses_rather_than_pass() {
        assert!(run("").is_err());
    }
}
