//! `unit-test-binary` — a unit-tier file does not launch a workspace binary.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

use regex::bytes::Regex;

use crate::lex::rust;
use crate::{Entry, Finding, LintError, Rule, Tree};

#[derive(Default)]
pub struct UnitTestBinary {
    scanned: AtomicUsize,
}

const NAME: &str = "unit-test-binary";
const TESTKIT_SOURCE: &str = "testkit/src/";
const EMPTY_MARKER: &str =
    "a `unit-test-binary` marker needs a reason (`// unit-test-binary: <reason>`)";
const CALL_MESSAGE: &str = "`testkit::bin_exe` launches a binary from the unit tier: move the test into the crate's `tests/` targets (the integration tier), law-a-unit-test-calls-no-binary; a strongly justified exception says why on this line with `// unit-test-binary: <reason>`";

fn call_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"(?:^|[^\w])bin_exe\s*\(").expect("static regex"))
}

fn marker_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"//\s*unit-test-binary:([^\n]*)$").expect("static regex"))
}

fn is_unit_tier(path: &str) -> bool {
    (path.starts_with("src/") || path.contains("/src/"))
        && !path.starts_with(TESTKIT_SOURCE)
        && !path.starts_with("target/")
}

impl Rule for UnitTestBinary {
    fn name(&self) -> &'static str {
        NAME
    }

    fn applies_to(&self, e: &Entry) -> bool {
        e.path.ends_with(".rs") && is_unit_tier(&e.path)
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        let files = crate::scope(tree, self)?;
        let mut out = Vec::new();
        let mut scanned = 0;
        for e in files {
            let Some(src) = tree.content(e) else { continue };
            scanned += 1;
            let cl = rust::classify(src);
            let code = cl.code_only();
            let comments: Vec<u8> = src
                .iter()
                .zip(&cl.class)
                .map(|(&b, &c)| {
                    if c == rust::Class::Comment || b == b'\n' {
                        b
                    } else {
                        b' '
                    }
                })
                .collect();
            for m in call_re().find_iter(&code) {
                let at = m.end() - 1;
                let before = String::from_utf8_lossy(&code[..m.start()]);
                if before.trim_end().ends_with("fn") {
                    continue;
                }
                let line_start = src[..at]
                    .iter()
                    .rposition(|b| *b == b'\n')
                    .map_or(0, |p| p + 1);
                let line_end = src[at..]
                    .iter()
                    .position(|b| *b == b'\n')
                    .map_or(src.len(), |p| at + p);
                let message = match marker_re().captures(&comments[line_start..line_end]) {
                    Some(c) if c[1].iter().all(u8::is_ascii_whitespace) => EMPTY_MARKER,
                    Some(_) => continue,
                    None => CALL_MESSAGE,
                };
                out.push(Finding {
                    rule: NAME,
                    path: e.path.clone(),
                    line: Some(cl.line_of(at)),
                    message: message.into(),
                });
            }
        }
        self.scanned.store(scanned, Ordering::Relaxed);
        out.sort_by(|a, b| (&a.path, a.line).cmp(&(&b.path, b.line)));
        Ok(out)
    }

    fn checked(&self) -> Option<(usize, String)> {
        Some((
            self.scanned.load(Ordering::Relaxed),
            "unit-tier rust files".to_string(),
        ))
    }

    fn hint(&self) -> &'static str {
        "The unit tier (`--lib --bins`) runs under a per-test deadline meant for sub-second tests; a test that \
launches a binary is one process start per call and flips under load. Put it in the crate's `tests/` targets, \
which run under their own deadline."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(UnitTestBinary::default())]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn run_at(path: &str, src: &str) -> Vec<String> {
        let t = TempDir::new("utb");
        t.write(path, src);
        let tree = Tree::from_paths(t.path(), [path], std::iter::empty::<&str>());
        UnitTestBinary::default()
            .check(&tree)
            .unwrap()
            .iter()
            .map(|f| f.to_string())
            .collect()
    }

    const CALL: &str = "#[test]\nfn t() {\n    let _ = testkit::bin_exe(\"x\");\n}\n";

    #[test_id(tpsh4ju)]
    #[test]
    fn a_src_call_is_a_finding_at_its_line_naming_the_law_and_the_tests_tier() {
        let got = run_at("a/src/tests.rs", CALL);
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0].starts_with("unit-test-binary: a/src/tests.rs:3: "),
            "{got:?}"
        );
        assert!(
            got[0].contains("law-a-unit-test-calls-no-binary") && got[0].contains("tests/"),
            "{got:?}"
        );
    }

    #[test_id(tkd2n7q)]
    #[test]
    fn the_same_file_under_tests_is_clean() {
        let t = TempDir::new("utb-both");
        t.write("a/src/lib.rs", "fn f() {}\n");
        t.write("a/tests/it.rs", CALL);
        let tree = Tree::from_paths(
            t.path(),
            ["a/src/lib.rs", "a/tests/it.rs"],
            std::iter::empty::<&str>(),
        );
        let rule = UnitTestBinary::default();
        assert_eq!(rule.check(&tree).unwrap().len(), 0);
        assert_eq!(rule.checked().map(|c| c.0), Some(1));
    }

    #[test_id(t6wq0xe)]
    #[test]
    fn prose_and_definitions_are_not_calls() {
        for src in [
            "fn f() { let _ = \"CARGO_BIN_EXE_spira-claim\"; }\n",
            "fn f() { let _ = \"testkit::bin_exe(\\\"x\\\")\"; }\n",
            "// testkit::bin_exe(\"x\")\n",
            "/// uses `bin_exe(\"x\")` and test-bins\nfn f() {}\n",
            "use testkit::bin_exe;\n",
            "pub fn bin_exe(name: &str) {}\n",
            "fn f() { let _ = \"{\\\"test-bins\\\": [\\\"x\\\"]}\"; }\n",
        ] {
            assert_eq!(run_at("a/src/lib.rs", src), Vec::<String>::new(), "{src}");
        }
    }

    #[test_id(tn3c8vz)]
    #[test]
    fn a_reason_excuses_the_call_and_an_empty_reason_is_a_finding() {
        assert_eq!(
            run_at(
                "a/src/lib.rs",
                "fn f() { testkit::bin_exe(\"x\"); } // unit-test-binary: probes the loader\n"
            ),
            Vec::<String>::new()
        );
        for src in [
            "fn f() { testkit::bin_exe(\"x\"); } // unit-test-binary:\n",
            "fn f() { testkit::bin_exe(\"x\"); } // unit-test-binary:   \n",
        ] {
            let got = run_at("a/src/lib.rs", src);
            assert_eq!(got.len(), 1, "{got:?}");
            assert!(got[0].contains("needs a reason"), "{got:?}");
        }
    }

    #[test_id(tq7z2dk)]
    #[test]
    fn a_marker_inside_a_string_does_not_excuse_the_call() {
        assert_eq!(
            run_at(
                "a/src/lib.rs",
                "fn f() { testkit::bin_exe(\"// unit-test-binary: x\"); }\n"
            )
            .len(),
            1
        );
    }

    #[test_id(tfa9m1r)]
    #[test]
    fn testkit_source_is_out_of_scope() {
        let t = TempDir::new("utb-tk");
        t.write("testkit/src/lib.rs", CALL);
        t.write("b/src/lib.rs", "fn f() {}\n");
        let tree = Tree::from_paths(
            t.path(),
            ["testkit/src/lib.rs", "b/src/lib.rs"],
            std::iter::empty::<&str>(),
        );
        assert_eq!(UnitTestBinary::default().check(&tree).unwrap().len(), 0);
    }
}
