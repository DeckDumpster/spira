//! `integration-opt-in` — every `tests/` target is gated behind the `integration` feature.
//! Contract: DESIGN.md.

use crate::SyncCell as Cell;
use std::collections::BTreeSet;

use crate::{Entry, Finding, LintError, Rule, Tree};

const NAME: &str = "integration-opt-in";
const FEATURE: &str = "integration";

#[derive(Default)]
pub struct IntegrationOptIn {
    checked: Cell<Option<usize>>,
}

/// The cargo targets under `<dir>/tests/`, relative to `dir`: `tests/x.rs` and `tests/x/main.rs`.
fn disk_targets(tree: &Tree, dir: &str) -> BTreeSet<String> {
    let prefix = if dir.is_empty() {
        "tests/".to_string()
    } else {
        format!("{dir}/tests/")
    };
    tree.entries
        .iter()
        .filter_map(|e| e.path.strip_prefix(&prefix))
        .filter_map(|rest| match rest.split('/').collect::<Vec<_>>()[..] {
            [f] if f.ends_with(".rs") => Some(format!("tests/{f}")),
            [d, "main.rs"] => Some(format!("tests/{d}/main.rs")),
            _ => None,
        })
        .collect()
}

fn finding(path: &str, message: String) -> Finding {
    Finding {
        rule: NAME,
        path: path.into(),
        line: None,
        message,
    }
}

/// The findings for one manifest against the targets on disk.
fn judge(manifest: &str, text: &str, disk: &BTreeSet<String>) -> Vec<Finding> {
    let v: toml::Value = match toml::from_str(text) {
        Ok(v) => v,
        Err(e) => return vec![finding(manifest, format!("does not parse: {e}"))],
    };
    let mut out = Vec::new();
    let auto = v
        .get("package")
        .and_then(|p| p.get("autotests"))
        .and_then(|a| a.as_bool());
    if auto != Some(false) {
        out.push(finding(
            manifest,
            "tests/ has targets but [package] does not set autotests = false".into(),
        ));
    }
    let mut declared = BTreeSet::new();
    for t in v
        .get("test")
        .and_then(|t| t.as_array())
        .into_iter()
        .flatten()
    {
        let name = t.get("name").and_then(|n| n.as_str()).unwrap_or("");
        let path = match t.get("path").and_then(|p| p.as_str()) {
            Some(p) => p.to_string(),
            None if disk.contains(&format!("tests/{name}.rs")) => format!("tests/{name}.rs"),
            None => format!("tests/{name}/main.rs"),
        };
        let gated = t
            .get("required-features")
            .and_then(|r| r.as_array())
            .is_some_and(|r| r.iter().any(|f| f.as_str() == Some(FEATURE)));
        if !gated {
            out.push(finding(
                manifest,
                format!("[[test]] {name} lacks required-features = [\"{FEATURE}\"]"),
            ));
        }
        if !disk.contains(&path) {
            out.push(finding(
                manifest,
                format!("[[test]] {name} names {path}, which is not a target on disk"),
            ));
        }
        declared.insert(path);
    }
    for missing in disk.difference(&declared) {
        out.push(finding(
            manifest,
            format!("{missing} has no [[test]]; with autotests = false cargo never builds it"),
        ));
    }
    out
}

impl Rule for IntegrationOptIn {
    fn name(&self) -> &'static str {
        NAME
    }

    fn applies_to(&self, e: &Entry) -> bool {
        e.path == "Cargo.toml" || e.path.ends_with("/Cargo.toml")
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        self.checked.set(None);
        let mut out = Vec::new();
        let mut targets = 0;
        for e in crate::scope(tree, self)? {
            let dir = e
                .path
                .strip_suffix("Cargo.toml")
                .unwrap_or("")
                .trim_end_matches('/');
            let disk = disk_targets(tree, dir);
            if disk.is_empty() {
                continue;
            }
            let Some(c) = tree.content(e) else { continue };
            targets += disk.len();
            out.extend(judge(&e.path, &String::from_utf8_lossy(c), &disk));
        }
        if targets == 0 {
            return Err(LintError::Refused(
                "no crate has a tests/ target — nothing to lint".into(),
            ));
        }
        if out.is_empty() {
            self.checked.set(Some(targets));
        }
        Ok(out)
    }

    fn checked(&self) -> Option<(usize, String)> {
        self.checked
            .get()
            .map(|n| (n, "integration test targets".into()))
    }

    fn hint(&self) -> &'static str {
        "Declare an integration target as `[[test]]` with required-features = [\"integration\"], and set autotests = false on the package."
    }
}

/// `integration-closed` — a package's `integration` feature enables `integration` on every
/// path dependency. `--features integration` reaches only the packages a build selects, so
/// without this a crate compiles with the feature when selected and without it as a
/// dependency: two artifacts, and every crate above it rebuilt, per distinct selection.
#[derive(Default)]
pub struct IntegrationClosed {
    checked: Cell<Option<usize>>,
}

const CLOSED: &str = "integration-closed";

fn path_deps(v: &toml::Value) -> BTreeSet<String> {
    let mut tables: Vec<&toml::Value> = vec![v];
    tables.extend(
        v.get("target")
            .and_then(|t| t.as_table())
            .into_iter()
            .flat_map(|t| t.values()),
    );
    let mut out = BTreeSet::new();
    for t in tables {
        for kind in ["dependencies", "dev-dependencies", "build-dependencies"] {
            for (key, d) in t.get(kind).and_then(|d| d.as_table()).into_iter().flatten() {
                if d.get("path")
                    .and_then(|p| p.as_str())
                    .is_some_and(|p| p != ".")
                {
                    out.insert(key.clone());
                }
            }
        }
    }
    out
}

fn judge_closed(manifest: &str, text: &str) -> (usize, Vec<Finding>) {
    let v: toml::Value = match toml::from_str(text) {
        Ok(v) => v,
        Err(e) => {
            return (
                0,
                vec![Finding {
                    rule: CLOSED,
                    path: manifest.into(),
                    line: None,
                    message: format!("does not parse: {e}"),
                }],
            )
        }
    };
    let enabled: BTreeSet<String> = v
        .get("features")
        .and_then(|f| f.get(FEATURE))
        .and_then(|a| a.as_array())
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str())
        .map(|x| x.replace("?/", "/"))
        .collect();
    let deps = path_deps(&v);
    let out = deps
        .iter()
        .filter(|d| !enabled.contains(&format!("{d}/{FEATURE}")))
        .map(|d| Finding {
            rule: CLOSED,
            path: manifest.into(),
            line: None,
            message: format!(
                "[features] {FEATURE} does not enable \"{d}/{FEATURE}\", a path dependency"
            ),
        })
        .collect();
    (deps.len(), out)
}

impl Rule for IntegrationClosed {
    fn name(&self) -> &'static str {
        CLOSED
    }

    fn applies_to(&self, e: &Entry) -> bool {
        e.path == "Cargo.toml" || e.path.ends_with("/Cargo.toml")
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        self.checked.set(None);
        let (mut out, mut edges) = (Vec::new(), 0);
        for e in crate::scope(tree, self)? {
            let Some(c) = tree.content(e) else { continue };
            let (n, f) = judge_closed(&e.path, &String::from_utf8_lossy(c));
            edges += n;
            out.extend(f);
        }
        if edges == 0 {
            return Err(LintError::Refused(
                "no manifest has a path dependency — nothing to lint".into(),
            ));
        }
        if out.is_empty() {
            self.checked.set(Some(edges));
        }
        Ok(out)
    }

    fn checked(&self) -> Option<(usize, String)> {
        self.checked.get().map(|n| (n, "path dependencies".into()))
    }

    fn hint(&self) -> &'static str {
        "List \"<dependency>/integration\" in the package's `integration` feature, so one build compiles each crate once."
    }
}

const ONE_PROGRAM: &str = "one-test-program";
const REASON_TAG: &str = "# one-test-program:";

/// `one-test-program` — a crate links one `tests/` program; a further `[[test]]` states why it cannot share it.
#[derive(Default)]
pub struct OneTestProgram {
    checked: Cell<Option<usize>>,
}

fn judge_one_program(manifest: &str, text: &str) -> Vec<Finding> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    let mut seen = 0;
    for (i, l) in lines.iter().enumerate() {
        if l.trim() != "[[test]]" {
            continue;
        }
        seen += 1;
        if seen == 1 {
            continue;
        }
        let name = lines[i + 1..]
            .iter()
            .take_while(|n| !n.trim_start().starts_with('['))
            .find_map(|n| {
                let (k, v) = n.split_once('=')?;
                (k.trim() == "name").then(|| v.trim().trim_matches('"').to_string())
            })
            .unwrap_or_default();
        let reason = i
            .checked_sub(1)
            .map(|j| lines[j].trim())
            .and_then(|p| p.strip_prefix(REASON_TAG))
            .map(str::trim)
            .unwrap_or("");
        if reason.is_empty() {
            out.push(Finding {
                rule: ONE_PROGRAM,
                path: manifest.into(),
                line: Some(i + 1),
                message: format!(
                    "[[test]] {name} is a second test program, and every one links the crate's whole dependency graph again; add its file as a module of the `it` target (tests/it/main.rs), or state why it cannot share one on the line above as `{REASON_TAG} <reason>`"
                ),
            });
        }
    }
    out
}

impl Rule for OneTestProgram {
    fn name(&self) -> &'static str {
        ONE_PROGRAM
    }

    fn applies_to(&self, e: &Entry) -> bool {
        e.path == "Cargo.toml" || e.path.ends_with("/Cargo.toml")
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        self.checked.set(None);
        let mut out = Vec::new();
        let mut manifests = 0;
        for e in crate::scope(tree, self)? {
            let Some(c) = tree.content(e) else { continue };
            let text = String::from_utf8_lossy(c);
            if !text.lines().any(|l| l.trim() == "[[test]]") {
                continue;
            }
            manifests += 1;
            out.extend(judge_one_program(&e.path, &text));
        }
        if manifests == 0 {
            return Err(LintError::Refused(
                "no manifest declares a [[test]] — nothing to lint".into(),
            ));
        }
        if out.is_empty() {
            self.checked.set(Some(manifests));
        }
        Ok(out)
    }

    fn checked(&self) -> Option<(usize, String)> {
        self.checked
            .get()
            .map(|n| (n, "manifests with test targets".into()))
    }

    fn hint(&self) -> &'static str {
        "Add the file as a module of the crate's one `it` test target (tests/it/main.rs); a target that cannot share it says why on the line above its [[test]]: `# one-test-program: <reason>`."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![
        Box::new(IntegrationOptIn::default()),
        Box::new(IntegrationClosed::default()),
        Box::new(OneTestProgram::default()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    const GOOD: &str = "[package]\nname = \"a\"\nautotests = false\n\n[[test]]\nname = \"it\"\npath = \"tests/it/main.rs\"\nrequired-features = [\"integration\"]\n";

    fn run(manifest: &str, files: &[&str]) -> Result<Vec<String>, LintError> {
        let t = TempDir::new("iop");
        t.write("a/Cargo.toml", manifest);
        let mut all = vec!["a/Cargo.toml"];
        for f in files {
            t.write(f, "");
            all.push(f);
        }
        let tree = Tree::from_paths(t.path(), all, std::iter::empty::<&str>());
        IntegrationOptIn::default()
            .check(&tree)
            .map(|v| v.iter().map(|f| f.to_string()).collect())
    }

    fn one_program(manifest: &str) -> Result<Vec<String>, LintError> {
        let t = TempDir::new("otp");
        t.write("a/Cargo.toml", manifest);
        let tree = Tree::from_paths(t.path(), ["a/Cargo.toml"], std::iter::empty::<&str>());
        OneTestProgram::default()
            .check(&tree)
            .map(|v| v.iter().map(|f| f.to_string()).collect())
    }

    const TWO: &str = "[package]\nname = \"a\"\n\n[[test]]\nname = \"it\"\nrequired-features = [\"integration\"]\n\n[[test]]\nname = \"extra\"\nrequired-features = [\"integration\"]\n";

    #[test_id(t41cw32)]
    #[test]
    fn a_second_test_program_without_a_reason_is_one_finding_naming_it() {
        let r = one_program(TWO).unwrap();
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(
            r[0].contains("extra") && r[0].contains("`it` target"),
            "{r:?}"
        );
        assert!(r[0].contains("# one-test-program: <reason>"), "{r:?}");
    }

    #[test_id(tuhbqps)]
    #[test]
    fn a_second_test_program_with_its_reason_above_it_passes() {
        let m = TWO.replace(
            "[[test]]\nname = \"extra\"",
            "# one-test-program: needs its own main\n[[test]]\nname = \"extra\"",
        );
        assert_eq!(one_program(&m).unwrap(), Vec::<String>::new());
    }

    #[test_id(tg06m3h)]
    #[test]
    fn an_empty_reason_is_a_finding_too() {
        let m = TWO.replace(
            "[[test]]\nname = \"extra\"",
            "# one-test-program:   \n[[test]]\nname = \"extra\"",
        );
        assert_eq!(one_program(&m).unwrap().len(), 1);
    }

    #[test_id(tnavgab)]
    #[test]
    fn a_manifest_with_one_test_program_passes_and_a_tree_with_none_refuses() {
        let one = TWO.split("\n[[test]]\nname = \"extra\"").next().unwrap();
        assert_eq!(one_program(one).unwrap(), Vec::<String>::new());
        assert!(one_program("[package]\nname = \"a\"\n").is_err());
    }

    #[test_id(tsi84x0)]
    #[test]
    fn a_gated_target_passes_and_is_counted() {
        assert_eq!(
            run(GOOD, &["a/tests/it/main.rs", "a/tests/it/helper.rs"]).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test_id(tljxw38)]
    #[test]
    fn a_gate_on_the_wrong_feature_is_refused() {
        let bad = GOOD.replace("\"integration\"", "\"other\"");
        let r = run(&bad, &["a/tests/it/main.rs"]).unwrap();
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].contains("lacks required-features"), "{r:?}");
    }

    #[test_id(tuiftdh)]
    #[test]
    fn a_path_that_misses_the_target_is_refused_both_ways() {
        let bad = GOOD.replace("tests/it/main.rs", "tests/ti/main.rs");
        let r = run(&bad, &["a/tests/it/main.rs"]).unwrap();
        assert!(
            r.iter().any(|m| m.contains("not a target on disk")),
            "{r:?}"
        );
        assert!(r.iter().any(|m| m.contains("has no [[test]]")), "{r:?}");
    }

    #[test_id(tqlsxpb)]
    #[test]
    fn autotests_left_on_is_refused() {
        let bad = GOOD.replace("autotests = false\n", "");
        let r = run(&bad, &["a/tests/it/main.rs"]).unwrap();
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].contains("autotests = false"), "{r:?}");
    }

    #[test_id(t327sw0)]
    #[test]
    fn a_flat_target_resolves_by_name_and_a_new_one_is_caught() {
        let m = "[package]\nname = \"a\"\nautotests = false\n\n[[test]]\nname = \"x\"\nrequired-features = [\"integration\"]\n";
        assert_eq!(run(m, &["a/tests/x.rs"]).unwrap(), Vec::<String>::new());
        let r = run(m, &["a/tests/x.rs", "a/tests/y.rs"]).unwrap();
        assert!(
            r.iter().any(|m| m.contains("tests/y.rs has no [[test]]")),
            "{r:?}"
        );
    }

    #[test_id(ta0a5i7)]
    #[test]
    fn cargo_lists_the_target_the_rule_accepts_as_gated() {
        let t = TempDir::new("iop-cargo");
        t.write(
            "Cargo.toml",
            &format!("{GOOD}\n[features]\nintegration = []\n").replace(
                "name = \"a\"",
                "name = \"a\"\nversion = \"0.0.0\"\nedition = \"2021\"",
            ),
        );
        t.write("src/lib.rs", "");
        t.write("tests/it/main.rs", "");
        let out = std::process::Command::new("cargo")
            .args([
                "metadata",
                "--no-deps",
                "--offline",
                "--format-version",
                "1",
                "--manifest-path",
            ])
            .arg(t.path().join("Cargo.toml"))
            .output()
            .expect("cargo runs");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let json = String::from_utf8_lossy(&out.stdout);
        assert!(
            json.contains("\"required-features\":[\"integration\"]"),
            "{json}"
        );
        assert!(json.contains("\"name\":\"it\""), "{json}");
        let tree = Tree::from_paths(
            t.path(),
            ["Cargo.toml", "tests/it/main.rs"],
            std::iter::empty::<&str>(),
        );
        assert!(IntegrationOptIn::default().check(&tree).unwrap().is_empty());
    }

    const CLOSED_OK: &str = "[package]\nname = \"a\"\n\n[features]\nintegration = [\"b/integration\", \"c?/integration\"]\n\n[dependencies]\nb = { path = \"../b\" }\nc = { path = \"../c\", optional = true }\n\n[dev-dependencies]\nd = { path = \"../d\" }\n";

    #[test_id(ttjrrtx)]
    #[test]
    fn a_path_dependency_the_feature_does_not_enable_is_refused() {
        let (_, f) = judge_closed("a/Cargo.toml", CLOSED_OK);
        let msgs: Vec<_> = f.iter().map(|f| f.message.clone()).collect();
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        assert!(msgs[0].contains("\"d/integration\""), "{msgs:?}");
        let (n, f) = judge_closed(
            "a/Cargo.toml",
            &CLOSED_OK.replace(
                "\"c?/integration\"]",
                "\"c?/integration\", \"d/integration\"]",
            ),
        );
        assert_eq!((n, f.len()), (3, 0));
    }

    #[test_id(tfsx4wi)]
    #[test]
    fn a_tree_with_no_path_dependency_refuses_rather_than_pass() {
        let t = TempDir::new("iclosed");
        t.write("a/Cargo.toml", "[package]\nname = \"a\"\n");
        let tree = Tree::from_paths(t.path(), ["a/Cargo.toml"], std::iter::empty::<&str>());
        assert!(IntegrationClosed::default().check(&tree).is_err());
    }

    #[test_id(tgrd5sp)]
    #[test]
    fn a_tree_with_no_target_refuses_rather_than_pass() {
        assert!(run(GOOD, &[]).is_err());
    }
}
