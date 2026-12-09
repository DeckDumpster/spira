//! `journal-reads` — no shipped code reads journald (law-nothing-reads-the-journal). Contract:
//! DESIGN.md.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use regex::bytes::Regex;

use crate::rust_test::{shape, whole_test_files};
use crate::{Entry, Finding, LintError, Rule, Tree};

pub struct JournalReads;

const NAME: &str = "journal-reads";
const ALLOW_FILE: &str = "spira-lint/journal-readers-allow";

fn reader() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"(?i)journalctl|sd_journal|sd-journal|libsystemd|systemd::journal|systemd-journal|journald|python-systemd").expect("static regex"))
}

fn exempt_path(path: &str) -> bool {
    path.starts_with("spira-lint/")
        || path.ends_with(".md")
        || path.ends_with(".txt")
        || path.split('/').any(|c| {
            matches!(c, "tests" | "testlib" | "docs" | "fixtures" | "target")
                || c.starts_with("test-")
        })
}

fn first_hit(src: &[u8], regions: &[(usize, usize)], whole: bool) -> Option<usize> {
    if whole {
        return None;
    }
    reader()
        .find_iter(src)
        .map(|m| m.start())
        .find(|at| !regions.iter().any(|(a, b)| a <= at && at < b))
}

impl Rule for JournalReads {
    fn name(&self) -> &'static str {
        NAME
    }

    fn allow_file(&self) -> Option<&'static str> {
        Some(ALLOW_FILE)
    }

    fn allows_sites(&self) -> bool {
        true
    }

    fn applies_to(&self, e: &Entry) -> bool {
        !exempt_path(&e.path)
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        let files = crate::scope(tree, self)?;
        let shapes: Vec<(&Entry, crate::rust_test::Shape)> = files
            .iter()
            .filter(|e| e.path.ends_with(".rs"))
            .filter_map(|e| tree.content(e).map(|c| (*e, shape(c))))
            .collect();
        let whole = whole_test_files(tree, &shapes);
        let mut by: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        for e in &files {
            let Some(src) = tree.content(e) else { continue };
            let regions = shapes
                .iter()
                .find(|(x, _)| x.path == e.path)
                .map(|(_, s)| s.regions.clone())
                .unwrap_or_default();
            if let Some(at) = first_hit(src, &regions, whole.contains(&e.path)) {
                by.insert(
                    e.path.clone(),
                    (src[..at].iter().filter(|b| **b == b'\n').count() + 1, at),
                );
            }
        }
        let out = by
            .iter()
            .map(|(path, (line, _))| Finding {
                rule: NAME,
                path: path.clone(),
                line: Some(*line),
                message: "reads the journal (law-nothing-reads-the-journal): take it from the component that produced it".to_string(),
            })
            .collect();
        Ok(out)
    }

    fn hint(&self) -> &'static str {
        "law-nothing-reads-the-journal: the journal is a log for humans. Get the fact from the component \
that produced it: a systemd D-Bus event, the producer's own record, or a pushed metric. Tests may read \
a journal only to assert on a fixture they wrote. spira-lint/journal-readers-allow only shrinks."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(JournalReads)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn run(t: &TempDir, files: &[&str]) -> Result<Vec<String>, LintError> {
        let tree = Tree::from_paths(t.path(), files.iter().copied(), std::iter::empty::<&str>());
        crate::check_allowed(&tree, &JournalReads)
            .map(|v| v.iter().map(|f| f.to_string()).collect())
    }

    #[test_id(t1b5gif)]
    #[test]
    fn a_journalctl_call_in_a_non_allowlisted_file_is_flagged() {
        let t = TempDir::new("jr-fail");
        t.write(
            "spira/probe.sh",
            "#!/bin/bash\njournalctl --user -u x -n 5\n",
        );
        t.write(
            "a/src/lib.rs",
            "pub fn f() {\n    let _ = std::process::Command::new(\"journalctl\");\n}\n",
        );
        let got = run(&t, &["spira/probe.sh", "a/src/lib.rs"]).unwrap();
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(
            got[0].starts_with(
                "journal-reads: a/src/lib.rs:2: reads the journal (law-nothing-reads-the-journal)"
            ),
            "{got:?}"
        );
        assert!(
            got[1].starts_with("journal-reads: spira/probe.sh:2:"),
            "{got:?}"
        );
    }

    #[test_id(tghdmrs)]
    #[test]
    fn tests_prose_and_allowlisted_readers_pass() {
        let t = TempDir::new("jr-pass");
        t.write(ALLOW_FILE, "1\n");
        t.write("spira/old.sh", "journalctl -n 1\n");
        t.write("spira/test-x.sh", "journalctl -n 1\n");
        t.write("a/tests/t.rs", "fn t() { let _ = \"journalctl\"; }\n");
        t.write("docs/j.md", "journalctl\n");
        t.write("a/src/lib.rs", "pub fn f() {}\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() { let _ = \"journalctl\"; }\n}\n");
        let files = [
            "spira/old.sh",
            "spira/test-x.sh",
            "a/tests/t.rs",
            "docs/j.md",
            "a/src/lib.rs",
        ];
        assert_eq!(run(&t, &files).unwrap(), Vec::<String>::new());
    }

    #[test_id(tywro0z)]
    #[test]
    fn no_candidate_files_is_a_refusal() {
        let t = TempDir::new("jr-empty");
        t.write("a.md", "x\n");
        assert_eq!(run(&t, &["a.md"]), Err(LintError::EmptyScope));
    }

    #[test_id(teq36q1)]
    #[test]
    fn an_allowed_reader_moved_to_a_new_path_needs_no_edit_to_the_allow_file() {
        let t = TempDir::new("jr-move");
        t.write(ALLOW_FILE, "1\n");
        t.write("spira/old.sh", "journalctl -n 1\n");
        assert!(run(&t, &["spira/old.sh"]).unwrap().is_empty());
        t.remove("spira/old.sh");
        t.write("spira/moved/old.sh", "journalctl -n 1\n");
        assert!(run(&t, &["spira/moved/old.sh"]).unwrap().is_empty());
    }

    #[test_id(tbpoa3l)]
    #[test]
    fn a_reader_beyond_the_count_is_found_and_a_count_no_reader_fills_is_lowered() {
        let t = TempDir::new("jr-count");
        t.write(ALLOW_FILE, "1\n");
        t.write("spira/a.sh", "journalctl -n 1\n");
        t.write("spira/b.sh", "journalctl -n 1\n");
        let got = run(&t, &["spira/a.sh", "spira/b.sh"]).unwrap();
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(
            got.iter().all(|f| f.ends_with("(1 allowed, 2 found)")),
            "{got:?}"
        );
        t.write("spira/a.sh", "true\n");
        t.write("spira/b.sh", "true\n");
        let got = run(&t, &["spira/a.sh", "spira/b.sh"]).unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0].contains("which now has 0 — remove the line"),
            "{got:?}"
        );
    }
}
