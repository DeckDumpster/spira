//! `bin-without-tests` — a `[[bin]]` whose source holds no test says `test = false`, or every
//! gate and round links an empty test program for it. A `test = false` lib holds no test either:
//! the tiers select by that flag, and `bin-tests-skipped` reads bins alone.

use crate::rules::bin_tests_skipped::{first_test, parse};
use crate::{Finding, LintError, Rule, Tree};

pub struct BinWithoutTests;

const NAME: &str = "bin-without-tests";
const ROOT: &str = "Cargo.toml";
const ALLOW_FILE: &str = "spira-lint/bin-without-tests-allow";

/// The `src/main.rs` bin cargo declares by itself, when no `[[bin]]` claims it.
fn discovered(tree: &Tree, dir: &str, manifest: &toml::Table) -> Option<String> {
    let package = manifest.get("package")?;
    let name = package.get("name")?.as_str()?;
    if package.get("autobins").and_then(|a| a.as_bool()) == Some(false) {
        return None;
    }
    let claimed = manifest
        .get("bin")
        .and_then(|b| b.as_array())
        .into_iter()
        .flatten()
        .any(|b| match b.get("path").and_then(|p| p.as_str()) {
            Some(path) => path.trim_start_matches("./") == "src/main.rs",
            None => b.get("name").and_then(|n| n.as_str()) == Some(name),
        });
    let present = tree.entry(&format!("{dir}/src/main.rs")).is_some();
    (!claimed && present).then(|| name.to_string())
}

/// The 1-based line of the `nth` table headed `header`.
fn header_line(manifest: &str, header: &str, nth: usize) -> Option<usize> {
    manifest
        .lines()
        .enumerate()
        .filter(|(_, l)| l.trim().starts_with(header))
        .nth(nth)
        .map(|(i, _)| i + 1)
}

fn skipped(target: &toml::Value) -> bool {
    target.get("test").and_then(|t| t.as_bool()) == Some(false)
}

impl Rule for BinWithoutTests {
    fn name(&self) -> &'static str {
        NAME
    }

    fn allow_file(&self) -> Option<&'static str> {
        Some(ALLOW_FILE)
    }

    fn allows_sites(&self) -> bool {
        true
    }

    fn applies_to(&self, e: &crate::Entry) -> bool {
        e.path == ROOT
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        crate::scope(tree, self)?;
        let root = parse(ROOT, &tree.read_text(ROOT))?;
        let members: Vec<String> = tree.workspace_members(&root).unwrap_or_default();
        if members.is_empty() {
            return Err(LintError::Refused(format!(
                "{ROOT} has no [workspace] members — nothing to judge"
            )));
        }

        let mut out = Vec::new();
        for dir in members {
            let manifest_path = format!("{dir}/Cargo.toml");
            let text = tree.read_text(&manifest_path);
            let manifest = parse(&manifest_path, &text)?;
            let finding = |line, message| Finding {
                rule: NAME,
                path: manifest_path.clone(),
                line,
                message,
            };
            let source = |target: &toml::Value, default: &str| {
                let path = target.get("path").and_then(|p| p.as_str());
                format!("{dir}/{}", path.unwrap_or(default))
            };
            let bins = manifest
                .get("bin")
                .and_then(|b| b.as_array())
                .into_iter()
                .flatten();
            for (nth, bin) in bins.enumerate() {
                if skipped(bin) {
                    continue;
                }
                let name = bin.get("name").and_then(|n| n.as_str()).unwrap_or(&dir);
                if first_test(tree, &source(bin, "src/main.rs"))?.is_none() {
                    out.push(finding(
                        header_line(&text, "[[bin]]", nth),
                        format!("bin {name} holds no test and is not `test = false`"),
                    ));
                }
            }
            if let Some(name) = discovered(tree, &dir, &manifest) {
                if first_test(tree, &format!("{dir}/src/main.rs"))?.is_none() {
                    out.push(finding(
                        None,
                        format!("bin {name} (src/main.rs, no [[bin]]) holds no test: declare it with `test = false`"),
                    ));
                }
            }
            if let Some(lib) = manifest.get("lib").filter(|l| skipped(l)) {
                if let Some((test_fn, file)) = first_test(tree, &source(lib, "src/lib.rs"))? {
                    out.push(finding(
                        header_line(&text, "[lib]", 0),
                        format!("lib is `test = false` but holds tests that never run, first {test_fn} in {file}"),
                    ));
                }
            }
        }
        Ok(out)
    }

    fn hint(&self) -> &'static str {
        "Add `test = false` to a [[bin]] with no test of its own; drop it from a lib that holds tests."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(BinWithoutTests)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    const A_TEST: &str = "#[cfg(test)]\nmod tests {\n    #[test]\n    fn one() {}\n}\n";
    const NONE: &str = "// #[test]\nfn main() {}\n";

    fn run(tag: &str, manifest: &str, files: &[(&str, &str)]) -> Vec<String> {
        let t = TempDir::new(tag);
        let base = [
            (ROOT, "[workspace]\nmembers = [\"demo\"]\n"),
            ("demo/Cargo.toml", manifest),
        ];
        let all: Vec<(&str, &str)> = base.into_iter().chain(files.iter().copied()).collect();
        for (path, text) in &all {
            t.write(path, text);
        }
        let tree = Tree::from_paths(
            t.path(),
            all.iter().map(|(p, _)| *p),
            std::iter::empty::<&str>(),
        );
        let found = BinWithoutTests.check(&tree).unwrap();
        found.iter().map(|f| f.to_string()).collect()
    }

    #[test_id(t6z5eaw)]
    #[test]
    fn an_unmarked_bin_with_no_test_is_one_finding_at_its_table() {
        let manifest = "[[bin]]\nname = \"a\"\npath = \"src/a.rs\"\n\n[[bin]]\nname = \"b\"\npath = \"src/b.rs\"\n";
        let got = run(
            "binnone-one",
            manifest,
            &[("demo/src/a.rs", A_TEST), ("demo/src/b.rs", NONE)],
        );
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0].starts_with("bin-without-tests: demo/Cargo.toml:5:")
                && got[0].contains("bin b "),
            "{got:?}"
        );
    }

    #[test_id(tz40x1z)]
    #[test]
    fn a_marked_bin_and_a_bin_tested_through_a_module_are_clean() {
        let manifest = "[[bin]]\nname = \"a\"\npath = \"src/a.rs\"\ntest = false\n\n[[bin]]\nname = \"demo\"\n";
        let files = [
            ("demo/src/a.rs", NONE),
            ("demo/src/main.rs", "mod cli;\nfn main() {}\n"),
            ("demo/src/cli.rs", A_TEST),
        ];
        assert!(run("binnone-clean", manifest, &files).is_empty());
    }

    #[test_id(tgsipld)]
    #[test]
    fn a_main_rs_no_table_claims_is_judged_too() {
        let manifest = "[package]\nname = \"demo\"\n";
        let got = run("binnone-auto", manifest, &[("demo/src/main.rs", NONE)]);
        assert!(got.len() == 1 && got[0].contains("bin demo "), "{got:?}");
        assert!(run("binnone-auto-ok", manifest, &[("demo/src/main.rs", A_TEST)]).is_empty());
    }

    #[test_id(tyk38oz)]
    #[test]
    fn a_skipped_lib_that_holds_a_test_is_a_finding() {
        let manifest = "[lib]\ntest = false\n";
        let got = run("binnone-lib", manifest, &[("demo/src/lib.rs", A_TEST)]);
        assert!(
            got.len() == 1 && got[0].contains("one in demo/src/lib.rs"),
            "{got:?}"
        );
        assert!(run("binnone-lib-none", manifest, &[("demo/src/lib.rs", "")]).is_empty());
    }
}
