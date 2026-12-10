//! `decider-pure` — a decider's crate and the contract crate do no input or output: they depend
//! on no crate that does, and name no part of the standard library that reads a clock, a file,
//! the network, a process or the environment. A crate opts in with `decider-crate = true` under
//! `[package.metadata.spira]`. No allow file.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use regex::bytes::Regex;

use crate::lex::rust;
use crate::{Entry, Finding, LintError, Rule, Tree};

pub struct DeciderPure;

const NAME: &str = "decider-pure";
/// The crates outside the marked ones that a decider's crate may depend on: they hold data, parse it and hash it.
const PURE_DEPENDENCIES: &[&str] = &["serde", "serde_json", "serde_path_to_error", "sha2"];

fn naming_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(
            r"\bstd::(?:fs|net|process|env)\b|\bstd::thread::sleep\b|\b(?:SystemTime|Instant|UNIX_EPOCH)\b|\buse\s+std::(?:\{[^;]*\b(?:fs|net|process|env)\b[^;]*\}|time::\{[^;]*\b(?:SystemTime|Instant|UNIX_EPOCH)\b[^;]*\})",
        )
        .expect("static regex")
    })
}

/// The line and text of every part of the standard library named that reads the outside world.
pub fn scan(src: &[u8]) -> Vec<(usize, String)> {
    let cl = rust::classify(src);
    let code = cl.code_only();
    let mut out: Vec<(usize, String)> = Vec::new();
    for m in naming_re().find_iter(&code) {
        let line = cl.line_of(m.start());
        if !out.iter().any(|(l, _)| *l == line) {
            out.push((
                line,
                String::from_utf8_lossy(&code[m.start()..m.end()]).into_owned(),
            ));
        }
    }
    out
}

struct Marked {
    dir: String,
    name: String,
    manifest: toml::Table,
}

fn marked(tree: &Tree) -> Result<Vec<Marked>, LintError> {
    let mut out = Vec::new();
    for e in tree
        .entries
        .iter()
        .filter(|e| e.path.ends_with("/Cargo.toml"))
    {
        let Some(text) = tree.content(e).and_then(|c| std::str::from_utf8(c).ok()) else {
            continue;
        };
        let Ok(manifest) = text.parse::<toml::Table>() else {
            continue;
        };
        let package = manifest.get("package").and_then(|p| p.as_table());
        let opted = package
            .and_then(|p| p.get("metadata"))
            .and_then(|m| m.get("spira"))
            .and_then(|s| s.get("decider-crate"))
            .and_then(|v| v.as_bool())
            == Some(true);
        if let (true, Some(name)) = (
            opted,
            package.and_then(|p| p.get("name")).and_then(|n| n.as_str()),
        ) {
            out.push(Marked {
                dir: e.path.trim_end_matches("Cargo.toml").to_string(),
                name: name.to_string(),
                manifest,
            });
        }
    }
    Ok(out)
}

/// The package every normal or build dependency of `manifest` names, whatever it is renamed to and whichever target it is for.
fn linked(manifest: &toml::Table) -> Vec<String> {
    fn named(deps: Option<&toml::Value>) -> Vec<String> {
        deps.and_then(|d| d.as_table())
            .into_iter()
            .flatten()
            .map(|(key, spec)| {
                spec.get("package")
                    .and_then(|p| p.as_str())
                    .unwrap_or(key)
                    .to_string()
            })
            .collect()
    }
    let mut out = vec![];
    for kind in ["dependencies", "build-dependencies"] {
        out.extend(named(manifest.get(kind)));
        for target in manifest
            .get("target")
            .and_then(|t| t.as_table())
            .into_iter()
            .flatten()
        {
            out.extend(named(target.1.get(kind)));
        }
    }
    out
}

impl Rule for DeciderPure {
    fn name(&self) -> &'static str {
        NAME
    }

    fn applies_to(&self, e: &Entry) -> bool {
        e.path.ends_with(".rs") || e.path.ends_with("/Cargo.toml")
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        let crates = marked(tree)?;
        let names: BTreeSet<&str> = crates.iter().map(|c| c.name.as_str()).collect();
        let mut out = Vec::new();
        for c in &crates {
            for dep in linked(&c.manifest) {
                if !names.contains(dep.as_str()) && !PURE_DEPENDENCIES.contains(&dep.as_str()) {
                    out.push(Finding {
                        rule: NAME,
                        path: format!("{}Cargo.toml", c.dir),
                        line: None,
                        message: format!("{} depends on `{dep}`, which is neither a decider crate nor one of {PURE_DEPENDENCIES:?}", c.name),
                    });
                }
            }
            for e in tree
                .entries
                .iter()
                .filter(|e| e.path.starts_with(&c.dir) && e.path.ends_with(".rs"))
            {
                let Some(src) = tree.content(e) else { continue };
                for (line, what) in scan(src) {
                    out.push(Finding {
                        rule: NAME,
                        path: e.path.clone(),
                        line: Some(line),
                        message: format!("`{what}` reaches the outside world from {}; a decider is handed the time and the facts it decides from", c.name),
                    });
                }
            }
        }
        out.sort_by(|a, b| (&a.path, a.line).cmp(&(&b.path, b.line)));
        Ok(out)
    }

    fn hint(&self) -> &'static str {
        "Ask for a fact through the decider contract (`decider::Ask`); a decider's crate does no input or output and depends on no crate that does."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(DeciderPure)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    const MARKER: &str =
        "[package]\nname = \"decide-x\"\n\n[package.metadata.spira]\ndecider-crate = true\n";

    fn run(t: &TempDir, files: &[&str]) -> Vec<String> {
        let tree = Tree::from_paths(t.path(), files.iter().copied(), std::iter::empty::<&str>());
        DeciderPure
            .check(&tree)
            .unwrap()
            .iter()
            .map(|f| f.to_string())
            .collect()
    }

    fn crate_with(t: &TempDir, manifest: &str, src: &str) -> Vec<String> {
        t.write("decide-x/Cargo.toml", manifest);
        t.write("decide-x/src/lib.rs", src);
        run(t, &["decide-x/Cargo.toml", "decide-x/src/lib.rs"])
    }

    #[test_id(tfk4n9r)]
    #[test]
    fn every_way_of_naming_the_clock_files_network_processes_or_environment_is_found() {
        for named in [
            "fn f() { std::fs::read(\"x\"); }",
            "use std::{collections::BTreeMap, fs};",
            "fn f() { std::net::TcpStream::connect(a); }",
            "fn f() { std::process::Command::new(\"x\"); }",
            "fn f() { std::env::var(\"X\"); }",
            "fn f() { std::time::SystemTime::now(); }",
            "use std::time::{Duration, Instant};",
            "fn f() { std::thread::sleep(d); }",
        ] {
            let t = TempDir::new("dp-forms");
            let got = crate_with(&t, MARKER, &format!("{named}\n"));
            assert_eq!(got.len(), 1, "{named}: {got:?}");
        }
    }

    #[test_id(tm6c1ws)]
    #[test]
    fn plain_collections_durations_comments_and_strings_pass() {
        let t = TempDir::new("dp-clean");
        let src = "use std::collections::BTreeMap;\nuse std::time::Duration;\n// std::fs::read\nconst S: &str = \"std::process::Command\";\nfn f(d: Duration) -> u64 { d.as_millis() as u64 }\n";
        assert_eq!(crate_with(&t, MARKER, src), Vec::<String>::new());
    }

    #[test_id(tq2j8vd)]
    #[test]
    fn a_dependency_that_does_input_or_output_is_found_and_a_marked_crate_is_not() {
        let t = TempDir::new("dp-deps");
        let manifest = format!("{MARKER}\n[dependencies]\ndecider = {{ path = \"../decider\" }}\nserde = \"1\"\nsha2 = \"0.10\"\ntokio = \"1\"\n");
        t.write(
            "decider/Cargo.toml",
            "[package]\nname = \"decider\"\n\n[package.metadata.spira]\ndecider-crate = true\n",
        );
        t.write("decide-x/Cargo.toml", &manifest);
        let got = run(&t, &["decider/Cargo.toml", "decide-x/Cargo.toml"]);
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].contains("`tokio`"), "{got:?}");
    }

    #[test_id(tr8w2ng)]
    #[test]
    fn a_dependency_through_a_build_table_a_target_table_or_a_rename_is_found() {
        for table in [
            "[build-dependencies]\ntokio = \"1\"\n",
            "[target.'cfg(unix)'.dependencies]\nlibc = \"0.2\"\n",
            "[target.'cfg(unix)'.build-dependencies]\nlibc = \"0.2\"\n",
            "[dependencies]\nplain = { package = \"ureq\", version = \"2\" }\n",
        ] {
            let t = TempDir::new("dp-tables");
            let got = crate_with(&t, &format!("{MARKER}\n{table}"), "fn f() {}\n");
            assert_eq!(got.len(), 1, "{table}: {got:?}");
        }
    }

    #[test_id(tz9p5bh)]
    #[test]
    fn a_crate_that_did_not_opt_in_is_not_this_rules_business() {
        let t = TempDir::new("dp-scope");
        let got = crate_with(
            &t,
            "[package]\nname = \"other\"\n",
            "fn f() { std::fs::read(\"x\"); }\n",
        );
        assert!(got.is_empty(), "{got:?}");
    }

    /// The manifest and `src/` `.rs` files of every crate under `root` that carries the marker.
    fn decider_tree(root: &std::path::Path) -> Tree {
        let manifests = crate::testutil::files_under(root, "", |p| {
            (p == "Cargo.toml" || p.ends_with("/Cargo.toml"))
                && std::fs::read_to_string(root.join(p)).is_ok_and(|t| t.contains("decider-crate"))
        });
        let found = Tree::from_paths(root, manifests, std::iter::empty::<String>());
        let mut files = Vec::new();
        for c in marked(&found).unwrap() {
            files.push(format!("{}Cargo.toml", c.dir));
            files.extend(crate::testutil::files_under(
                root,
                &format!("{}src", c.dir),
                |p| p.ends_with(".rs"),
            ));
        }
        Tree::from_paths(root, files, std::iter::empty::<String>())
    }

    #[test_id(tc3y7ra)]
    #[test]
    fn the_real_decider_crates_are_marked_and_clean() {
        let manifest = testkit::manifest_dir();
        let tree = decider_tree(manifest.parent().unwrap());
        let crates = marked(&tree).unwrap();
        let reached: BTreeSet<&str> = crates.iter().map(|c| c.name.as_str()).collect();
        assert!(
            reached.contains("decider") && reached.contains("deciders"),
            "the walk must reach the contract crates `decider` and `deciders` for its silence to mean anything; it reached {reached:?}"
        );
        let found = DeciderPure.check(&tree).unwrap();
        assert!(
            found.is_empty(),
            "{:?}",
            found.iter().map(|f| f.to_string()).collect::<Vec<_>>()
        );
    }

    #[test_id(tbjke6n)]
    #[test]
    fn a_newly_marked_crate_a_decider_depends_on_is_found_by_the_walk_and_passes() {
        let t = TempDir::new("dp-walk");
        let marked_as = |name: &str, deps: &str| {
            format!("[package]\nname = \"{name}\"\n\n[package.metadata.spira]\ndecider-crate = true\n{deps}")
        };
        t.write("decider/Cargo.toml", &marked_as("decider", ""));
        t.write("decider/src/lib.rs", "pub trait Ask {}\n");
        t.write(
            "deciders/Cargo.toml",
            &marked_as(
                "deciders",
                "\n[dependencies]\ndecider = { path = \"../decider\" }\nfresh-reading = { path = \"../fresh-reading\" }\n",
            ),
        );
        t.write("deciders/src/lib.rs", "pub fn decide() {}\n");
        t.write("fresh-reading/Cargo.toml", &marked_as("fresh-reading", ""));
        t.write(
            "fresh-reading/src/lib.rs",
            "pub fn read(d: u64) -> u64 { d }\n",
        );
        let tree = decider_tree(t.path());
        assert_eq!(
            marked(&tree)
                .unwrap()
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            ["decider", "deciders", "fresh-reading"],
            "the walk must reach every marked crate"
        );
        let found: Vec<String> = DeciderPure
            .check(&tree)
            .unwrap()
            .iter()
            .map(|f| f.to_string())
            .collect();
        assert_eq!(found, Vec::<String>::new());
    }

    #[test_id(totgs7e)]
    #[test]
    fn the_parse_helper_that_names_a_refused_field_is_a_pure_dependency_beside_serde() {
        let t = TempDir::new("dp-parse");
        let manifest = format!("{MARKER}\n[dependencies]\nserde_json = \"1\"\nserde_path_to_error = \"0.1\"\nureq = \"2\"\n");
        let got = crate_with(&t, &manifest, "fn f() {}\n");
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].contains("`ureq`"), "{got:?}");
    }
}
