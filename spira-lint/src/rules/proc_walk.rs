//! `proc-walk` — nothing scans the process table: a `read_dir` of the proc root, or any use of
//! the shared table API (`spira_config::procs`), is a second record of what runs that disagrees
//! with the unit, the lease, the lock record and the state transition.
//!
//! Files that still walk it are listed in `spira-lint/proc-walk-allow`, which only shrinks.

use crate::SyncCell as Cell;
use std::sync::OnceLock;

use regex::Regex;

use crate::{Entry, Finding, LintError, Rule, Tree};

pub struct ProcWalk {
    checked: Cell<Option<usize>>,
}

impl Default for ProcWalk {
    fn default() -> Self {
        ProcWalk {
            checked: Cell::new(None),
        }
    }
}

const NAME: &str = "proc-walk";
const ALLOW_FILE: &str = "spira-lint/proc-walk-allow";

fn pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"read_dir\(\s*&?\s*(system_paths::PROC\b|"/proc/?"|(?:[A-Za-z_]+\.)*proc(?:_root|_dir)?\s*\))|\bprocs::(table|table_at|Table)\b"#)
            .expect("static regex")
    })
}

fn scan(text: &str) -> Vec<(usize, String)> {
    text.lines()
        .enumerate()
        .filter(|(_, l)| !l.trim_start().starts_with("//"))
        .filter(|(_, l)| pattern().is_match(l))
        .map(|(i, l)| (i + 1, l.trim_start().to_string()))
        .collect()
}

impl Rule for ProcWalk {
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
        e.path.ends_with(".rs") && !e.path.starts_with("spira-lint/")
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        self.checked.set(None);
        let files = crate::scope(tree, self)?;
        let mut out = Vec::new();
        for e in &files {
            let Some(c) = tree.content(e) else { continue };
            for (line, text) in scan(&String::from_utf8_lossy(c)) {
                out.push(Finding {
                    rule: NAME,
                    path: e.path.clone(),
                    line: Some(line),
                    message: text,
                });
            }
        }
        if out.is_empty() {
            self.checked.set(Some(files.len()));
        }
        Ok(out)
    }

    fn checked(&self) -> Option<(usize, String)> {
        self.checked.get().map(|n| (n, "files".to_string()))
    }

    fn hint(&self) -> &'static str {
        "never scan the process table: ask the chokepoint that already knows — a unit, a lease, the lock record, \
a state transition (`law-nothing-scans-the-process-table`)."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(ProcWalk::default())]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn run(t: &TempDir, files: &[&str]) -> Result<Vec<String>, LintError> {
        let tree = Tree::from_paths(t.path(), files.iter().copied(), std::iter::empty::<&str>());
        crate::check_allowed(&tree, &ProcWalk::default())
            .map(|v| v.iter().map(|f| f.to_string()).collect())
    }

    #[test_id(tabg5eb)]
    #[test]
    fn a_planted_proc_walk_or_shared_table_use_is_caught() {
        let t = TempDir::new("pw");
        t.write(
            "a/src/a.rs",
            "let r = std::fs::read_dir(system_paths::PROC);\n",
        );
        t.write("b/src/b.rs", "let r = fs::read_dir(\"/proc\");\n");
        t.write("c/src/c.rs", "let r = read_dir(proc_root);\n");
        t.write("d/src/d.rs", "let r = read_dir(&self.proc_root);\n");
        t.write(
            "e/src/e.rs",
            "let t = spira_config::procs::table(WINDOW);\n",
        );
        let got = run(
            &t,
            &[
                "a/src/a.rs",
                "b/src/b.rs",
                "c/src/c.rs",
                "d/src/d.rs",
                "e/src/e.rs",
            ],
        )
        .unwrap();
        assert_eq!(got.len(), 5, "{got:?}");
    }

    #[test_id(txrw13q)]
    #[test]
    fn comments_unrelated_roots_and_listed_files_are_silent() {
        let t = TempDir::new("pw-ok");
        t.write(
            "a/src/a.rs",
            "// walks /proc: read_dir(\"/proc\")\nlet r = read_dir(&run_dir);\n",
        );
        t.write("b/src/old.rs", "let r = read_dir(proc_root);\n");
        t.write(ALLOW_FILE, "1\n");
        assert_eq!(
            run(&t, &["a/src/a.rs", "b/src/old.rs", ALLOW_FILE]).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test_id(td37h9g)]
    #[test]
    fn an_allowed_file_moved_to_a_new_path_needs_no_edit_to_the_allow_file() {
        let t = TempDir::new("proc_w-move");
        let src = "let r = read_dir(proc_root);\n";
        t.write(ALLOW_FILE, "1\n");
        t.write("b/src/old.rs", src);
        assert_eq!(run(&t, &["b/src/old.rs"]).unwrap(), Vec::<String>::new());
        t.remove("b/src/old.rs");
        t.write("c/src/moved.rs", src);
        assert_eq!(run(&t, &["c/src/moved.rs"]).unwrap(), Vec::<String>::new());
    }

    #[test_id(tcn1v8h)]
    #[test]
    fn a_site_beyond_the_count_is_found_and_a_count_the_sites_no_longer_fill_is_lowered() {
        let t = TempDir::new("proc_w-count");
        let src = "let r = read_dir(proc_root);\n";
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
