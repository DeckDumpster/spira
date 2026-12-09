//! `process-exit-in-library` — `process::exit` is called only from `fn main`. Anywhere else it
//! is a library function deciding the fate of whatever process hosts it: a failing unit test
//! that reaches it kills the whole test binary instead of failing one test, and a caller that
//! could have handled the error never sees it. The function returns a `Result` and `main`
//! chooses the exit code.
//!
//! "Is this test code" is [`crate::rust_test`], shared with the other Rust rules.

use std::sync::OnceLock;

use regex::bytes::Regex;

use crate::lex::rust;
use crate::rust_test::{shape, whole_test_files, Shape};
use crate::{Entry, Finding, LintError, Rule, Tree};

pub struct ProcessExitInLibrary;

const NAME: &str = "process-exit-in-library";
const ALLOW_FILE: &str = "spira-lint/process-exit-in-library-allow";

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("static regex"))
}

/// `(name, body start, body end)` of every `fn` with a body, in `code` (comments and
/// literals already blanked).
fn fn_bodies(code: &[u8]) -> Vec<(String, usize, usize)> {
    static FN: OnceLock<Regex> = OnceLock::new();
    let mut out = Vec::new();
    for c in re(&FN, r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)").captures_iter(code) {
        let name = String::from_utf8_lossy(&c[1]).into_owned();
        let mut i = c.get(0).map_or(0, |m| m.end());
        while i < code.len() && code[i] != b'{' && code[i] != b';' {
            i += 1;
        }
        if i >= code.len() || code[i] == b';' {
            continue;
        }
        let start = i;
        let mut depth = 0usize;
        while i < code.len() {
            match code[i] {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        out.push((name, start, i));
    }
    out
}

impl Rule for ProcessExitInLibrary {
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
        e.path.ends_with(".rs") && !e.path.starts_with("target/")
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        static CALL: OnceLock<Regex> = OnceLock::new();
        let files = crate::scope(tree, self)?;
        let shapes: Vec<(&Entry, Shape)> = files
            .iter()
            .filter_map(|e| tree.content(e).map(|c| (*e, shape(c))))
            .collect();
        let whole = whole_test_files(tree, &shapes);

        let call = re(&CALL, r"process\s*::\s*exit\s*\(");
        let mut out = Vec::new();
        for (e, s) in &shapes {
            let Some(src) = tree.content(e) else { continue };
            if whole.contains(&e.path) {
                continue;
            }
            let cl = rust::classify(src);
            let code = cl.code_only();
            let bodies = fn_bodies(&code);
            for m in call.find_iter(&code) {
                let at = m.start();
                if s.regions.iter().any(|(a, b)| *a <= at && at < *b) {
                    continue;
                }
                let innermost = bodies
                    .iter()
                    .filter(|(_, a, b)| *a <= at && at <= *b)
                    .min_by_key(|(_, a, b)| b - a);
                if innermost.is_some_and(|(n, _, _)| n == "main") {
                    continue;
                }
                out.push(Finding {
                    rule: NAME,
                    path: e.path.clone(),
                    line: Some(cl.line_of(at)),
                    message: "process::exit outside fn main — return a Result (or an exit code) and let main exit".into(),
                });
            }
        }
        Ok(out)
    }

    fn hint(&self) -> &'static str {
        "process::exit in a function other than main ends the whole process: a unit test that \
reaches it kills the test binary and hides every other result, and no caller can handle the \
failure. Return Result<_, String> (or the exit code) up to main, which prints and exits. Files \
not yet converted are listed in spira-lint/process-exit-in-library-allow, which only shrinks."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(ProcessExitInLibrary)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn run(t: &TempDir, files: &[&str]) -> Result<Vec<String>, LintError> {
        let tree = Tree::from_paths(t.path(), files.iter().copied(), std::iter::empty::<&str>());
        crate::check_allowed(&tree, &ProcessExitInLibrary)
            .map(|v| v.iter().map(|f| f.to_string()).collect())
    }

    const EXIT: &str = concat!("process", "::exit(1)");

    #[test_id(tgvso5x)]
    #[test]
    fn exit_outside_main_is_caught_and_main_comments_strings_and_tests_pass() {
        let t = TempDir::new("pexit-fail");
        t.write(ALLOW_FILE, "# shrink-only\n");
        t.write(
            "a/src/lib.rs",
            &format!("pub fn f() {{\n    std::{EXIT};\n}}\n// {EXIT}\nconst S: &str = \"{EXIT}\";\n#[cfg(test)]\nmod tests {{\n    fn t() {{ {EXIT}; }}\n}}\n"),
        );
        t.write("a/src/main.rs", &format!("fn helper() {{\n    {EXIT};\n}}\nfn main() {{\n    let c = || {EXIT};\n    {EXIT};\n}}\n"));
        let got = run(&t, &["a/src/lib.rs", "a/src/main.rs"]).unwrap();
        let msg =
            "process::exit outside fn main — return a Result (or an exit code) and let main exit";
        assert_eq!(
            got,
            vec![
                format!("{NAME}: a/src/lib.rs:2: {msg}"),
                format!("{NAME}: a/src/main.rs:2: {msg}")
            ]
        );
    }

    #[test_id(t1lycfo)]
    #[test]
    fn no_rust_files_is_a_refusal() {
        let t = TempDir::new("pexit-empty");
        t.write("a.sh", "x\n");
        assert_eq!(run(&t, &["a.sh"]), Err(LintError::EmptyScope));
    }

    #[test_id(tr7m4ib)]
    #[test]
    fn an_allowed_file_moved_to_a_new_path_needs_no_edit_to_the_allow_file() {
        let t = TempDir::new("proces-move");
        let src = &format!("fn f() {{ {EXIT}; }}\n");
        t.write(ALLOW_FILE, "1\n");
        t.write("b/src/old.rs", src);
        assert_eq!(run(&t, &["b/src/old.rs"]).unwrap(), Vec::<String>::new());
        t.remove("b/src/old.rs");
        t.write("c/src/moved.rs", src);
        assert_eq!(run(&t, &["c/src/moved.rs"]).unwrap(), Vec::<String>::new());
    }

    #[test_id(t52kel6)]
    #[test]
    fn a_site_beyond_the_count_is_found_and_a_count_the_sites_no_longer_fill_is_lowered() {
        let t = TempDir::new("proces-count");
        let src = &format!("fn f() {{ {EXIT}; }}\n");
        t.write(ALLOW_FILE, "1\n");
        t.write("c/src/moved.rs", src);
        t.write("d/src/more.rs", src);
        let got = run(&t, &["c/src/moved.rs", "d/src/more.rs"]).unwrap();
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(
            got.iter().all(|f| f.ends_with("(1 allowed, 2 found)")),
            "{got:?}"
        );
        t.remove("d/src/more.rs");
        t.write("c/src/moved.rs", "fn f() {}\n");
        let got = run(&t, &["c/src/moved.rs"]).unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0].contains("which now has 0 — remove the line"),
            "{got:?}"
        );
    }
}
