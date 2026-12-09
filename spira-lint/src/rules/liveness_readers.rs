//! `liveness-readers` — operator-facing tooling asks whether a dwarf or a watcher is alive
//! through the verbs (`dwarf stop`, `watchd status`, the lifecycle row's lease), never by
//! scanning processes: a `pgrep` pattern, a `/proc/<pid>/cmdline` read or a `dwarf-*.pid`
//! pidfile is a second record of liveness that disagrees with the lease.
//!
//! Files that still read liveness that way are listed in `spira-lint/liveness-readers-allow`,
//! which only shrinks.

use crate::SyncCell as Cell;
use std::sync::OnceLock;

use regex::Regex;

use crate::{pathspec_match, Entry, Finding, LintError, Rule, Tree};

pub struct LivenessReaders {
    checked: Cell<Option<usize>>,
}

impl Default for LivenessReaders {
    fn default() -> Self {
        LivenessReaders {
            checked: Cell::new(None),
        }
    }
}

const NAME: &str = "liveness-readers";
const ALLOW_FILE: &str = "spira-lint/liveness-readers-allow";

const SCOPE: [&str; 3] = ["cockpit/*", "cockpit-collect/*", "spira-world/*"];

fn pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"pgrep|\bcmdline\b|dwarf-[^"\s]*\.pid"#).expect("static regex"))
}

fn scan(text: &str) -> Vec<(usize, String)> {
    text.lines()
        .enumerate()
        .filter(|(_, l)| {
            let t = l.trim_start();
            !(t.starts_with('#') || t.starts_with("//"))
        })
        .filter(|(_, l)| pattern().is_match(l))
        .map(|(i, l)| (i + 1, l.trim_start().to_string()))
        .collect()
}

impl Rule for LivenessReaders {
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

    /// A crate's integration tests (`<crate>/tests/`) read no liveness; a fork-edge test there
    /// names `pgrep` as the program it bans.
    fn applies_to(&self, e: &Entry) -> bool {
        SCOPE.iter().any(|s| pathspec_match(s, &e.path))
            && !e.path.contains("/tests/")
            && (e.path.ends_with(".rs") || e.path.ends_with(".sh"))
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
        "liveness is the lease: ask `watchd status` or the lifecycle row, and stop a dwarf with `dwarf stop <bead>`. \
Never scan processes or read a dwarf pidfile."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(LivenessReaders::default())]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn run(t: &TempDir, files: &[&str]) -> Result<Vec<String>, LintError> {
        let tree = Tree::from_paths(t.path(), files.iter().copied(), std::iter::empty::<&str>());
        crate::check_allowed(&tree, &LivenessReaders::default())
            .map(|v| v.iter().map(|f| f.to_string()).collect())
    }

    #[test_id(tvcaw8r)]
    #[test]
    fn a_planted_process_scan_or_pidfile_read_is_caught() {
        let t = TempDir::new("lr");
        t.write(
            "cockpit/a.rs",
            "let c = fs::read(format!(\"/proc/{pid}/cmdline\"));\n",
        );
        t.write("cockpit-collect/x.sh", "pgrep -f 'dwarf.sh builder'\n");
        t.write(
            "spira-world/src/b.rs",
            "let p = run.join(\"dwarf-builder-sp-1.pid\");\n",
        );
        let got = run(
            &t,
            &[
                "cockpit/a.rs",
                "cockpit-collect/x.sh",
                "spira-world/src/b.rs",
            ],
        )
        .unwrap();
        assert_eq!(got.len(), 3, "{got:?}");
    }

    #[test_id(thwu8ed)]
    #[test]
    fn comments_other_trees_and_listed_files_are_silent() {
        let t = TempDir::new("lr-ok");
        t.write(
            "cockpit/a.rs",
            "// pgrep is retired\nlet s = Command::new(\"watchd\");\n",
        );
        t.write("dwarf/y.rs", "let p = \"dwarf-x.pid\";\n");
        t.write("spira-world/old.rs", "pgrep x\n");
        t.write(ALLOW_FILE, "1\n");
        assert_eq!(
            run(
                &t,
                &[
                    "cockpit/a.rs",
                    "dwarf/y.rs",
                    "spira-world/old.rs",
                    ALLOW_FILE
                ]
            )
            .unwrap(),
            Vec::<String>::new()
        );
    }

    #[test_id(twbtglg)]
    #[test]
    fn an_integration_test_that_bans_pgrep_is_out_of_scope() {
        let t = TempDir::new("lr-tests");
        t.write(
            "spira-world/tests/no_fork_edges.rs",
            "const BANNED: &[&str] = &[\"pgrep\"];\n",
        );
        t.write(
            "cockpit/a.rs",
            "let c = fs::read(format!(\"/proc/{pid}/cmdline\"));\n",
        );
        let got = run(&t, &["spira-world/tests/no_fork_edges.rs", "cockpit/a.rs"]).unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].contains("cockpit/a.rs"), "{got:?}");
    }

    #[test_id(tzu8zzt)]
    #[test]
    fn nothing_in_scope_refuses() {
        let t = TempDir::new("lr-none");
        t.write("spira/y.sh", "pgrep x\n");
        assert!(run(&t, &["spira/y.sh"]).is_err());
    }

    #[test_id(ty6newz)]
    #[test]
    fn an_allowed_file_moved_to_a_new_path_needs_no_edit_to_the_allow_file() {
        let t = TempDir::new("livene-move");
        let src = "pgrep x\n";
        t.write(ALLOW_FILE, "1\n");
        t.write("spira-world/old.rs", src);
        assert_eq!(
            run(&t, &["spira-world/old.rs"]).unwrap(),
            Vec::<String>::new()
        );
        t.remove("spira-world/old.rs");
        t.write("spira-world/moved.rs", src);
        assert_eq!(
            run(&t, &["spira-world/moved.rs"]).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test_id(tjjhkxb)]
    #[test]
    fn a_site_beyond_the_count_is_found_and_a_count_the_sites_no_longer_fill_is_lowered() {
        let t = TempDir::new("livene-count");
        let src = "pgrep x\n";
        t.write(ALLOW_FILE, "1\n");
        t.write("spira-world/moved.rs", src);
        t.write("spira-world/more.rs", src);
        let got = run(&t, &["spira-world/moved.rs", "spira-world/more.rs"]).unwrap();
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(
            got.iter().all(|f| f.ends_with("(1 allowed, 2 found)")),
            "{got:?}"
        );
        t.remove("spira-world/more.rs");
        t.write("spira-world/moved.rs", "fn f() {}\n");
        let got = run(&t, &["spira-world/moved.rs"]).unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0].contains("which now has 0 — remove the line"),
            "{got:?}"
        );
    }
}
