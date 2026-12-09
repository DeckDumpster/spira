//! `tmp-leak` — test code gets its scratch space from `testkit::TempDir`, never from a bare
//! `temp_dir()` it may forget to remove (sp-qgfdi). Contract: DESIGN.md.
//!
//! "Is this test code" is [`crate::rust_test`], shared with `script-callers` (sp-9y0gf) so
//! the two rules cannot define it two different ways.

use std::sync::OnceLock;

use regex::bytes::Regex;

use crate::lex::rust;
use crate::rust_test::{shape, whole_test_files, Shape};
use crate::{Entry, Finding, LintError, Rule, Tree};

pub struct TmpLeak;

const NAME: &str = "tmp-leak";
const ALLOW_FILE: &str = "spira-lint/tmp-leak-allow";

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("static regex"))
}

impl Rule for TmpLeak {
    fn name(&self) -> &'static str {
        NAME
    }

    fn allow_file(&self) -> Option<&'static str> {
        Some(ALLOW_FILE)
    }

    fn allows_sites(&self) -> bool {
        true
    }

    fn legacy_form(&self) -> Option<crate::allowance::Legacy> {
        Some(crate::allowance::Legacy::Paths)
    }

    fn applies_to(&self, e: &Entry) -> bool {
        e.path.ends_with(".rs") && !e.path.starts_with("testkit/") && !e.path.starts_with("target/")
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        static CALL: OnceLock<Regex> = OnceLock::new();
        let files = crate::scope(tree, self)?;
        let shapes: Vec<(&Entry, Shape)> = files
            .iter()
            .filter_map(|e| tree.content(e).map(|c| (*e, shape(c))))
            .collect();

        // Whole-file test code: by path, by inner #![cfg(test)], and by module fixpoint.
        let whole = whole_test_files(tree, &shapes);

        let call = re(&CALL, r"(?:^|[^A-Za-z0-9_])(temp_dir)\s*\(\s*\)");
        let mut out = Vec::new();
        for (e, s) in &shapes {
            let Some(src) = tree.content(e) else { continue };
            let cl = rust::classify(src);
            let code = cl.code_only();
            let file_is_test = whole.contains(&e.path);
            for c in call.captures_iter(&code) {
                let at = c.get(1).map_or(0, |m| m.start());
                if !(file_is_test || s.regions.iter().any(|(a, b)| *a <= at && at < *b)) {
                    continue;
                }
                out.push(Finding {
                    rule: NAME,
                    path: e.path.clone(),
                    line: Some(cl.line_of(at)),
                    message: "temp_dir() in test code — take a testkit::TempDir, which removes itself on drop".into(),
                });
            }
        }
        Ok(out)
    }

    fn hint(&self) -> &'static str {
        "A test's scratch directory under the system temp dir outlives the test unless something \
removes it, and /tmp is a tmpfs with a fixed inode budget (sp-qgfdi: one workspace run leaked \
157 entries, inode exhaustion 2026-09-29). Use testkit::TempDir::new(tag), which removes the \
directory on drop, panics included. spira-lint/tmp-leak-allow only shrinks."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(TmpLeak)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn run(t: &TempDir, files: &[&str]) -> Result<Vec<String>, LintError> {
        let tree = Tree::from_paths(t.path(), files.iter().copied(), std::iter::empty::<&str>());
        crate::check_allowed(&tree, &TmpLeak).map(|v| v.iter().map(|f| f.to_string()).collect())
    }

    // The fixtures spell the call through concat! so this file carries no call in code.
    const CALL: &str = concat!("std::env::", "temp_dir", "()");

    fn leaking_helper() -> String {
        format!(
            "fn dir(tag: &str) -> std::path::PathBuf {{\n    let d = {CALL}.join(tag);\n    std::fs::create_dir_all(&d).unwrap();\n    d\n}}\n"
        )
    }

    /// The failing fixture: the leak in each place test code lives.
    #[test_id(ti8og2l)]
    #[test]
    fn a_bare_temp_dir_in_test_code_is_caught_wherever_test_code_lives() {
        let t = TempDir::new("tmpleak-fail");
        t.write(ALLOW_FILE, "# shrink-only\n");
        // 1. inside #[cfg(test)] mod tests { … }
        t.write(
            "a/src/lib.rs",
            &format!(
                "pub fn f() {{}}\n\n#[cfg(test)]\nmod tests {{\n    {}}}\n",
                leaking_helper()
            ),
        );
        // 2. an integration test
        t.write("b/tests/it.rs", &leaking_helper());
        // 3. an out-of-line test module, declared under #[cfg(test)], and a module it declares
        t.write(
            "c/src/main.rs",
            "fn main() {}\n#[cfg(test)]\nmod testutil;\n",
        );
        t.write(
            "c/src/testutil.rs",
            &format!("mod deeper;\n{}", leaking_helper()),
        );
        t.write("c/src/testutil/deeper.rs", &leaking_helper());
        // 4. #[path] and a cfg(all(test, …)) fn
        t.write(
            "d/src/x.rs",
            &format!(
                "#[cfg(test)]\n#[path = \"x_tests.rs\"]\nmod t;\n#[cfg(all(test, unix))]\nfn h() {{ let _ = {CALL}; }}\n"
            ),
        );
        t.write("d/src/x_tests.rs", &leaking_helper());
        // 5. a file that is test code by its own #![cfg(test)]
        t.write(
            "e/src/helpers.rs",
            &format!("#![cfg(test)]\n{}", leaking_helper()),
        );
        let got = run(
            &t,
            &[
                "a/src/lib.rs",
                "b/tests/it.rs",
                "c/src/main.rs",
                "c/src/testutil.rs",
                "c/src/testutil/deeper.rs",
                "d/src/x.rs",
                "d/src/x_tests.rs",
                "e/src/helpers.rs",
            ],
        )
        .unwrap();
        let msg = "temp_dir() in test code — take a testkit::TempDir, which removes itself on drop";
        assert_eq!(
            got,
            vec![
                format!("tmp-leak: a/src/lib.rs:6: {msg}"),
                format!("tmp-leak: b/tests/it.rs:2: {msg}"),
                format!("tmp-leak: c/src/testutil.rs:3: {msg}"),
                format!("tmp-leak: c/src/testutil/deeper.rs:2: {msg}"),
                format!("tmp-leak: d/src/x.rs:5: {msg}"),
                format!("tmp-leak: d/src/x_tests.rs:2: {msg}"),
                format!("tmp-leak: e/src/helpers.rs:3: {msg}"),
            ]
        );
    }

    /// The passing fixture: testkit in test code, and temp_dir() where it is not test code,
    /// is in a comment or string, or sits under cfg(not(test)).
    #[test_id(twota57)]
    #[test]
    fn testkit_and_non_test_code_pass() {
        let t = TempDir::new("tmpleak-pass");
        t.write(ALLOW_FILE, "");
        t.write(
            "a/src/lib.rs",
            &format!(
                "pub fn scratch() -> std::path::PathBuf {{ {CALL} }}\n\
#[cfg(not(test))]\nfn prod() {{ let _ = {CALL}; }}\n\
mod real;\n\
#[cfg(test)]\nmod tests {{\n    // never {CALL} in a test\n    const S: &str = \"{CALL}\";\n    #[test]\n    fn t() {{ let d = testkit::TempDir::new(\"a\"); let _ = d.join(\"x\"); }}\n}}\n\
pub fn after() -> std::path::PathBuf {{ {CALL} }}\n"
            ),
        );
        t.write("a/src/real.rs", &leaking_helper());
        t.write("testkit/src/lib.rs", &leaking_helper());
        assert_eq!(
            run(&t, &["a/src/lib.rs", "a/src/real.rs", "testkit/src/lib.rs"]).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test_id(ty6reut)]
    #[test]
    fn no_rust_files_is_a_refusal() {
        let t = TempDir::new("tmpleak-empty");
        t.write("a.sh", "x\n");
        assert_eq!(
            run(&t, &["a.sh", "testkit/src/lib.rs"]),
            Err(LintError::EmptyScope)
        );
    }

    #[test_id(t63dcbd)]
    #[test]
    fn an_allowed_file_moved_to_a_new_path_needs_no_edit_to_the_allow_file() {
        let t = TempDir::new("tmp_le-move");
        let src = &leaking_helper();
        t.write(ALLOW_FILE, "1\n");
        t.write("b/tests/old.rs", src);
        assert_eq!(run(&t, &["b/tests/old.rs"]).unwrap(), Vec::<String>::new());
        t.remove("b/tests/old.rs");
        t.write("c/tests/moved.rs", src);
        assert_eq!(
            run(&t, &["c/tests/moved.rs"]).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test_id(tvv2x8w)]
    #[test]
    fn a_site_beyond_the_count_is_found_and_a_count_the_sites_no_longer_fill_is_lowered() {
        let t = TempDir::new("tmp_le-count");
        let src = &leaking_helper();
        t.write(ALLOW_FILE, "1\n");
        t.write("c/tests/moved.rs", src);
        t.write("d/tests/more.rs", src);
        let got = run(&t, &["c/tests/moved.rs", "d/tests/more.rs"]).unwrap();
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(
            got.iter().all(|f| f.ends_with("(1 allowed, 2 found)")),
            "{got:?}"
        );
        t.remove("d/tests/more.rs");
        t.write("c/tests/moved.rs", "fn f() {}\n");
        let got = run(&t, &["c/tests/moved.rs"]).unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0].contains("which now has 0 — remove the line"),
            "{got:?}"
        );
    }
}
