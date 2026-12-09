//! `sift-state-readers` — operator-facing tooling reads the pre-round screen through `sift
//! status --json`: the events, send-back counts and verdict cache under `$SPIRA_RUN/sift` are
//! the machine's record, not a second source of what the screen decided.
//!
//! Files that still read the screen that way are listed in `spira-lint/sift-state-readers-allow`,
//! which only shrinks.

use crate::SyncCell as Cell;
use std::sync::OnceLock;

use regex::Regex;

use crate::{pathspec_match, Entry, Finding, LintError, Rule, Tree};

pub struct SiftStateReaders {
    checked: Cell<Option<usize>>,
}

impl Default for SiftStateReaders {
    fn default() -> Self {
        SiftStateReaders {
            checked: Cell::new(None),
        }
    }
}

const NAME: &str = "sift-state-readers";
const ALLOW_FILE: &str = "spira-lint/sift-state-readers-allow";

const SCOPE: [&str; 4] = [
    "cockpit/*",
    "cockpit-collect/*",
    "spira-world/*",
    "watchtower/*",
];

fn pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"sift/(events|send-backs|capped|verdicts)|\.join\("(send-backs|verdicts)"\)|SPIRA_RUN[}"]*/sift\b|\.join\("sift"\)"#).expect("static regex"))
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

impl Rule for SiftStateReaders {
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
        SCOPE.iter().any(|s| pathspec_match(s, &e.path))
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
        "what the screen decided is the sift machine: ask `sift status --json`. \
Never read the events, send-backs, capped or verdicts files under the run directory's sift directory."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(SiftStateReaders::default())]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn run(t: &TempDir, files: &[&str]) -> Result<Vec<String>, LintError> {
        let tree = Tree::from_paths(t.path(), files.iter().copied(), std::iter::empty::<&str>());
        crate::check_allowed(&tree, &SiftStateReaders::default())
            .map(|v| v.iter().map(|f| f.to_string()).collect())
    }

    #[test_id(tpkmxic)]
    #[test]
    fn a_planted_sift_file_read_is_caught() {
        let t = TempDir::new("ssr");
        t.write(
            "cockpit/a.rs",
            "let l = fs::read_to_string(run.join(\"sift/events/sp-a.json\"));\n",
        );
        t.write(
            "cockpit-collect/x.sh",
            "cat \"$SPIRA_RUN/sift/send-backs/sp-a\"\n",
        );
        t.write(
            "spira-world/src/b.rs",
            "let p = fs::read_dir(run.join(\"sift\"));\n",
        );
        t.write("watchtower/d.rs", "let c = dir.join(\"verdicts\");\n");
        let got = run(
            &t,
            &[
                "cockpit/a.rs",
                "cockpit-collect/x.sh",
                "spira-world/src/b.rs",
                "watchtower/d.rs",
            ],
        )
        .unwrap();
        assert_eq!(got.len(), 4, "{got:?}");
    }

    #[test_id(tj565qo)]
    #[test]
    fn comments_other_trees_the_verb_and_listed_files_are_silent() {
        let t = TempDir::new("ssr-ok");
        t.write("cockpit/a.rs", "// sift/events is retired\nlet s = Command::new(\"sift\").args([\"status\", \"--json\"]);\n");
        t.write("batcher-cut/y.rs", "let p = \"sift/events\";\n");
        t.write("spira-world/old.rs", "sift/capped\n");
        t.write(ALLOW_FILE, "1\n");
        assert_eq!(
            run(
                &t,
                &[
                    "cockpit/a.rs",
                    "batcher-cut/y.rs",
                    "spira-world/old.rs",
                    ALLOW_FILE
                ]
            )
            .unwrap(),
            Vec::<String>::new()
        );
    }

    #[test_id(tzvagmb)]
    #[test]
    fn nothing_in_scope_refuses() {
        let t = TempDir::new("ssr-none");
        t.write("spira/y.sh", "sift/events\n");
        assert!(run(&t, &["spira/y.sh"]).is_err());
    }

    #[test_id(trp260s)]
    #[test]
    fn an_allowed_file_moved_to_a_new_path_needs_no_edit_to_the_allow_file() {
        let t = TempDir::new("sift_s-move");
        let src = "sift/capped\n";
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

    #[test_id(tyvwium)]
    #[test]
    fn a_site_beyond_the_count_is_found_and_a_count_the_sites_no_longer_fill_is_lowered() {
        let t = TempDir::new("sift_s-count");
        let src = "sift/capped\n";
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
