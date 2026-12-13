//! `published-command-refs` — a text a component publishes names only scripts, tools and verbs
//! the tree ships, resolved as `persona-prompt-refs` resolves a prompt's.

use crate::shipped::Shipped;
use crate::tool_refs::missing_refs;
use crate::{published, Entry, Finding, LintError, Rule, SyncCell, Tree};

const NAME: &str = "published-command-refs";
const ALLOW_FILE: &str = "spira-lint/published-command-refs-allow";

#[derive(Default)]
pub struct PublishedCommandRefs {
    checked: SyncCell<Option<usize>>,
}

impl Rule for PublishedCommandRefs {
    fn name(&self) -> &'static str {
        NAME
    }

    fn allow_file(&self) -> Option<&'static str> {
        Some(ALLOW_FILE)
    }

    fn allows_sites(&self) -> bool {
        true
    }

    fn counts_by_key(&self) -> bool {
        true
    }

    fn keys_are_phrases(&self) -> bool {
        true
    }

    fn allowance_key(&self, f: &Finding) -> String {
        f.message.clone()
    }

    fn applies_to(&self, e: &Entry) -> bool {
        e.path.ends_with(".rs") || e.path.ends_with(".sh")
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        self.checked.set(None);
        let texts = published::texts(tree)?;
        let shipped = Shipped::of(tree)?;
        let names = shipped.judged_names();
        let lookup = |name: &str| shipped.lookup(name);
        let mut out = Vec::new();
        for text in &texts {
            for (line, r) in text.refs(&names) {
                out.extend(
                    missing_refs(&[r], &lookup)
                        .into_iter()
                        .map(|token| Finding {
                            rule: NAME,
                            path: text.path.clone(),
                            line: Some(line),
                            message: token,
                        }),
                );
            }
        }
        out.sort_by(|a, b| (&a.path, a.line, &a.message).cmp(&(&b.path, b.line, &b.message)));
        out.dedup();
        self.checked.set(Some(texts.len()));
        Ok(out)
    }

    fn checked(&self) -> Option<(usize, String)> {
        self.checked.get().map(|n| (n, "texts".to_string()))
    }

    fn hint(&self) -> &'static str {
        "A published text (a Rust string literal, or a word of a script that runs spira-pub) names a script, tool or verb the tree does not ship: say what exists, or keep what it names."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(PublishedCommandRefs::default())]
}

#[cfg(test)]
mod tests {
    use crate::testutil::TempDir;
    use crate::{all_rules, run, LintError, Tree};

    const NAME: &str = "published-command-refs";
    const WATCHER: &str = "watch/src/lib.rs";
    const ALLOW: &str = "spira-lint/published-command-refs-allow";

    fn outcome(files: &[(&str, &str)]) -> Result<Vec<String>, LintError> {
        let t = TempDir::new("published-refs");
        for (path, text) in files {
            t.write(path, text);
        }
        let tree = Tree::from_paths(
            t.path(),
            files.iter().map(|(p, _)| p.to_string()),
            Vec::<String>::new(),
        );
        run(&tree, &all_rules())
            .into_iter()
            .find(|r| r.rule == NAME)
            .expect("the rule is registered")
            .outcome
            .map(|f| f.iter().map(|f| f.to_string()).collect())
    }

    /// The findings over a tree that ships `work read`, `world start` as `world.sh` and
    /// `bead.sh file`, with `extra` added.
    fn found(extra: &[(&str, &str)]) -> Vec<String> {
        let mut files = vec![
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"watch\", \"work\", \"world\"]\n",
            ),
            ("watch/Cargo.toml", "[package]\nname = \"watch\"\n"),
            (WATCHER, "pub const HELLO: &str = \"hello\";\n"),
            ("work/Cargo.toml", "[package]\nname = \"work\"\n"),
            ("work/src/main.rs", "fn main() { \"read\"; }\n"),
            ("world/Cargo.toml", "[package]\nname = \"world\"\n"),
            ("world/src/main.rs", "fn main() { \"start\"; }\n"),
            (
                "spira/deps.toml",
                "[[compat]]\nname = \"world\"\nalias = \"world.sh\"\n",
            ),
            ("spira/bead.sh", "case $1 in\n  file) ;;\nesac\n"),
        ];
        for (path, text) in extra {
            files.retain(|(p, _)| p != path);
            files.push((path, text));
        }
        outcome(&files).unwrap()
    }

    fn published(literal: &str) -> Vec<String> {
        let src = format!("fn f() {{\n    say({literal});\n}}\n");
        found(&[(WATCHER, &src)])
    }

    fn at(line: usize, token: &str) -> Vec<String> {
        vec![format!("{NAME}: {WATCHER}:{line}: {token}")]
    }

    const CLEAN: Vec<String> = Vec::new();

    #[test_id(tcpe5lg)]
    #[test]
    // covers: UC-safety-fences-38
    fn a_script_a_published_literal_names_must_be_in_the_tree() {
        assert_eq!(
            published("\"file: skuld-file.sh {id} {n}\""),
            at(2, "skuld-file.sh")
        );
        assert_eq!(published("\"file: bead.sh file {id} {n}\""), CLEAN);
        assert_eq!(
            published("\"run bead.sh nosuch now\""),
            at(2, "bead.sh nosuch")
        );
    }

    #[test_id(t2vnrsl)]
    #[test]
    // covers: UC-safety-fences-38
    fn a_verb_a_published_tool_lacks_is_reported_wherever_the_command_is_told() {
        for literal in [
            "\"drafts: work nosuch {id}\"",
            "\"work nosuch {id}\"",
            "\"held; work nosuch\"",
            "\"held (work nosuch)\"",
            "\"then run `work nosuch`\"",
        ] {
            assert_eq!(published(literal), at(2, "work nosuch"), "{literal}");
        }
        assert_eq!(
            published("\"(world.sh nosuch to lift)\""),
            at(2, "world.sh nosuch")
        );
        assert_eq!(
            published("\"drafts: work read {id} (world.sh start)\""),
            CLEAN
        );
    }

    #[test_id(te9sjz6)]
    #[test]
    // covers: UC-safety-fences-38
    fn a_finding_is_at_the_line_of_a_literal_that_names_it() {
        assert_eq!(
            published("\"one\\ntwo: work nosuch\""),
            at(2, "work nosuch")
        );
        assert_eq!(published("\"one\ntwo gone.sh\""), at(3, "gone.sh"));
        assert_eq!(published("\"one \\\n    gone.sh\""), at(3, "gone.sh"));
        assert_eq!(published("r#\"say \"gone.sh\"\"#"), at(2, "gone.sh"));
        // An earlier mention of the same letters is not where the command is named.
        let prose = "\"the work is done \\\n    then: work nosuch\"";
        assert_eq!(published(prose), at(3, "work nosuch"));
        let inside = "\"see mygone.sh \\\n    and gone.sh\"";
        assert_eq!(
            published(inside),
            [at(2, "mygone.sh"), at(3, "gone.sh")].concat()
        );
    }

    #[test_id(tms1qv2)]
    #[test]
    // covers: UC-safety-fences-38
    fn prose_comments_test_code_and_path_arguments_are_not_published() {
        assert_eq!(published("\"the work is done\""), CLEAN);
        let unpublished = "// run gone.sh: work nosuch\n\
            /// `work nosuch` and gone.sh\n\
            fn f() { Command::new(\"gone.sh\"); Path::new(\"gone.sh\"); }\n\
            #[cfg(test)]\nmod tests {\n    const T: &str = \"gone.sh\";\n}\n";
        assert_eq!(found(&[(WATCHER, unpublished)]), CLEAN);
        let test_file = [("watch/tests/it.rs", "const T: &str = \"gone.sh\";\n")];
        assert_eq!(found(&test_file), CLEAN);
    }

    #[test_id(tprhdyo)]
    #[test]
    // covers: UC-safety-fences-38
    fn a_word_of_a_script_that_publishes_is_a_published_text() {
        let publishing = "# gone.sh\necho \"run gone.sh now\" | spira-pub --topic t\n";
        assert_eq!(
            found(&[("spira/x.sh", publishing)]),
            vec![format!("{NAME}: spira/x.sh:2: gone.sh")]
        );
        let silent = "echo \"run gone.sh now\"\n";
        assert_eq!(found(&[("spira/x.sh", silent)]), CLEAN);
        let substituted =
            "spira-pub -m \"$(cat gone.d/x) and `work nosuch`\"\necho 'see `work nosuch`'\n";
        assert_eq!(
            found(&[("spira/x.sh", substituted)]),
            vec![format!("{NAME}: spira/x.sh:2: work nosuch")]
        );
    }

    #[test_id(tradt5y)]
    #[test]
    // covers: UC-safety-fences-38
    fn an_allowance_is_an_exact_count_of_each_token() {
        let script = (
            "spira/x.sh",
            "spira-pub -m \"run gone.sh now\"\necho `work nosuch` 'work nosuch'\n",
        );
        let allowed = |list| found(&[script, (ALLOW, list)]);
        assert_eq!(allowed("1 gone.sh\n1 work nosuch\n"), CLEAN);
        assert_eq!(
            allowed("2 gone.sh\n1 work nosuch\n"),
            vec![format!(
                "{NAME}: {ALLOW}:1: allows 2 sites of gone.sh, which now has 1 — lower it to 1 (the list only shrinks)"
            )]
        );
    }

    #[test_id(t89mrvo)]
    #[test]
    // covers: UC-safety-fences-38
    fn a_tree_with_no_workspace_source_is_refused() {
        for files in [
            &[("spira/x.sh", "spira-pub -m gone.sh\n")][..],
            &[("Cargo.toml", "[workspace]\nmembers = [\"watch\"]\n")][..],
        ] {
            assert!(
                matches!(outcome(files), Err(LintError::Refused(_))),
                "{files:?}"
            );
        }
    }
}
