//! `new-shell-suite`, over a real git repository.

use spira_lint::{all_rules, run, Tree};

use crate::write;

const NAME: &str = "new-shell-suite";
const HELD: &str = "spira/test-held.sh";

/// The rule's outcome on a branch that writes `rel` over a base holding [`HELD`], judged
/// against `base`; `Err` carries the refusal.
fn on_branch(base: &str, rel: &str) -> Result<Vec<String>, String> {
    let t = testkit::TempDir::new("new-shell-suite");
    write(&t, HELD, "true\n");
    testkit::git(&t, &["init", "-q", "-b", "main"]);
    testkit::git(&t, &["add", "-A"]);
    testkit::git(&t, &["commit", "-qm", "base"]);
    testkit::git(&t, &["checkout", "-q", "-b", "branch"]);
    write(&t, rel, "false\n");
    testkit::git(&t, &["add", "-A"]);
    testkit::git(&t, &["commit", "-qm", "change"]);

    let tree = Tree::from_git(&t).unwrap().with_base(Some(base.into()));
    let mut rules = all_rules();
    rules.retain(|r| r.name() == NAME);
    let mut found = Vec::new();
    for result in run(&tree, &rules) {
        let findings = result.outcome.map_err(|e| e.to_string())?;
        found.extend(findings.iter().map(|f| f.to_string()));
    }
    Ok(found)
}

#[test_id(tqhktfg)]
#[test]
fn a_shell_suite_the_base_does_not_hold_is_refused_with_the_rule_and_the_rename() {
    let found = on_branch("main", "spira/test-foo.sh").unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    for want in [
        "new-shell-suite: spira/test-foo.sh: ",
        "§1.381",
        "abandons itself unjudged",
        "rename",
    ] {
        assert!(found[0].contains(want), "{want:?} not in {}", found[0]);
    }
}

#[test_id(t8gajnw)]
#[test]
fn a_change_that_adds_no_shell_suite_is_not_refused() {
    for rel in [
        HELD,
        "spira/sub/test-a.sh",
        "spira/test-a.txt",
        "spira/testlib-extra.sh",
    ] {
        assert_eq!(on_branch("main", rel), Ok(Vec::new()), "{rel}");
    }
}

#[test_id(td75cb8)]
#[test]
fn a_base_that_cannot_be_read_is_refused_by_name_not_passed() {
    let refusal = on_branch("no-such-base", "spira/test-foo.sh").unwrap_err();
    assert!(refusal.contains("no-such-base"), "{refusal}");
}
