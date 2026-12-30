//! `persona-prompt-refs` under `--diff`, over a real git repository.

#[macro_use]
extern crate spira_test_id;

use spira_lint::{all_rules, kept_by, run, DiffScope, Tree};
use std::path::Path;

mod kept_answers;
mod lockfile_round;
mod new_shell_suite;
mod scaling;

const NAME: &str = "persona-prompt-refs";
const WITH_SUBMIT: &str = "fn main() { \"submit\"; }\n";
const FINDING: &str = "persona-prompt-refs: spira/runes/p.md:1: queue submit";

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

const SKILL: &str = "spira/claude-plugins/p/skills/x/SKILL.md";

/// The findings `rule` reports under `--diff <base>` once `rel` is rewritten, or deleted when
/// `text` is `None`, and committed on a branch.
fn after_branch_rewrites(rule: &str, tag: &str, rel: &str, text: Option<&str>) -> Vec<String> {
    let t = testkit::TempDir::new(tag);
    for (path, text) in [
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"queue\", \"work\"]\n",
        ),
        ("queue/Cargo.toml", "[package]\nname = \"queue\"\n"),
        ("queue/src/main.rs", WITH_SUBMIT),
        ("work/Cargo.toml", "[package]\nname = \"work\"\n"),
        (
            "work/src/main.rs",
            "fn main() { \"next: queue submit\"; }\n",
        ),
        (
            "spira/claude-plugins/.claude-plugin/marketplace.json",
            r#"{"plugins": [{"name": "p", "source": "./p"}]}"#,
        ),
        (SKILL, "x\n"),
        ("spira/runes/p.md", "run `queue submit`\nthe `x` skill\n"),
    ] {
        write(&t, path, text);
    }
    testkit::git(&t, &["init", "-q", "-b", "main"]);
    testkit::git(&t, &["add", "-A"]);
    testkit::git(&t, &["commit", "-qm", "base"]);
    testkit::git(&t, &["checkout", "-q", "-b", "branch"]);
    match text {
        Some(text) => write(&t, rel, text),
        None => std::fs::remove_file(t.join(rel)).unwrap(),
    }
    testkit::git(&t, &["commit", "-qam", "change"]);

    let tree = Tree::from_git(&t).unwrap().with_base(Some("main".into()));
    let scope = DiffScope::from_tree(&tree).unwrap();
    let result = run(&tree, &all_rules())
        .into_iter()
        .find(|r| r.rule == rule)
        .expect("the rule is registered");
    result
        .outcome
        .unwrap()
        .iter()
        .filter(|f| kept_by(Some(&scope), rule, f))
        .map(|f| f.to_string())
        .collect()
}

#[test_id(te56k3w)]
#[test]
fn a_verb_the_branch_removes_is_kept_at_a_prompt_it_did_not_touch() {
    assert_eq!(
        after_branch_rewrites(
            NAME,
            "prompt-verb",
            "queue/src/main.rs",
            Some("fn main() {}\n")
        ),
        vec![FINDING.to_string()]
    );
}

#[test_id(ty1poeg)]
#[test]
fn a_bin_the_branch_renames_is_reported_where_a_prompt_still_names_it() {
    let renamed = "[package]\nname = \"queue\"\n[[bin]]\nname = \"q2\"\npath = \"src/main.rs\"\n";
    assert_eq!(
        after_branch_rewrites(NAME, "prompt-bin", "queue/Cargo.toml", Some(renamed)),
        vec![FINDING.to_string()]
    );
}

#[test_id(t9bn8st)]
#[test]
fn a_skill_the_branch_deletes_is_reported_where_a_prompt_still_names_it() {
    assert_eq!(
        after_branch_rewrites(NAME, "prompt-skill", SKILL, None),
        vec!["persona-prompt-refs: spira/runes/p.md:2: skill x".to_string()]
    );
}

// covers: UC-safety-fences-38
#[test_id(t4ri6la)]
#[test]
fn a_verb_the_branch_removes_is_kept_at_a_published_literal_it_did_not_touch() {
    assert_eq!(
        after_branch_rewrites(
            "published-command-refs",
            "published-verb",
            "queue/src/main.rs",
            Some("fn main() {}\n")
        ),
        vec!["published-command-refs: work/src/main.rs:1: queue submit".to_string()]
    );
}
