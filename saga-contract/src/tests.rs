use super::*;
use saga::make;
use serde_json::json;
use spira_test_id::test_id;

const RECORDED: [&str; 9] = [
    "saga-claude/tests/fixtures/claude/done.saga",
    "saga-claude/tests/fixtures/claude/fence-refused.saga",
    "saga-claude/tests/fixtures/claude/stopped.saga",
    "saga-claude/tests/fixtures/claude/silent.saga",
    "saga-claude/tests/fixtures/claude/unfinished.saga",
    "saga-claude/tests/fixtures/claude/account-refused.saga",
    "saga/tests/fixtures/acp/agy-refused-then-told-why.saga",
    "saga/tests/fixtures/acp/agy-never-answered.saga",
    "saga/tests/fixtures/acp/codex-refused-then-told-why.saga",
];

fn judged(lines: &[String], given: &Given) -> (Verdict, PathBuf) {
    let dir = testkit::TempDir::new("saga-contract");
    let path = dir.join("sp-held.saga");
    std::fs::write(&path, lines.concat()).unwrap();
    (check(&path, "===", given).unwrap(), path)
}

fn holding(item: &str) -> Given {
    Given {
        item: Some(item.into()),
        ended: None,
    }
}

fn run(command: &str) -> String {
    make::call("c1", "Bash", json!({ "command": command }))
}

#[test_id(tsc4k1a)]
#[test]
fn every_recorded_session_keeps_the_contract() {
    for name in RECORDED {
        let path = spira_test_support::manifest_dir().join("..").join(name);
        let got = check(&path, "", &holding("sp-held")).unwrap();
        assert_eq!(got.breaches, [], "{name}");
    }
}

#[test_id(tsc4k2b)]
#[test]
fn a_call_that_ends_without_starting_breaks_the_contract_naming_its_line() {
    let lines = [
        make::opened(),
        run("ls"),
        make::ended("c1", ""),
        "=== attempt 2\n".to_string(),
        make::opened(),
        make::ended("c1", ""),
    ];
    let (got, path) = judged(&lines, &Given::default());
    let breach = Breach {
        path,
        line: 6,
        rule: Rule::EndWithoutStart,
    };
    assert!(breach
        .to_string()
        .ends_with("sp-held.saga:6: a call ends without starting"));
    assert_eq!(got.breaches, [breach]);
}

#[test_id(tsc4k3c)]
#[test]
fn an_entry_timed_after_the_end_the_caller_gives_breaks_the_contract() {
    let late = make::said("still here").replace("\"at\":0", "\"at\":11");
    let lines = [make::opened(), late];
    let ended = |at| Given {
        item: None,
        ended: Some(at),
    };
    let (got, _) = judged(&lines, &ended(10));
    assert_eq!(got.breaches.len(), 1);
    assert_eq!(
        (got.breaches[0].line, got.breaches[0].rule),
        (2, Rule::EntryAfterSessionEnd)
    );
    assert!(judged(&lines, &ended(11)).0.keeps());
    let resumed = [lines.concat(), "=== attempt 2\n".into(), make::opened()];
    assert!(judged(&resumed, &ended(10)).0.keeps());
}

#[test_id(tsc4k4d)]
#[test]
fn a_submit_for_another_item_than_the_one_given_breaks_the_contract() {
    for command in [
        "work submit sp-other",
        "git status && work submit 'sp-other.1' 2>&1 | tail -5",
        "SPIRA_WORK_BEAD_ID=sp-other work submit",
        "export SPIRA_WORK_BEAD_ID=sp-other; git status; work submit",
        "cd w; timeout 60 /r/model-bin/work submit sp-other",
    ] {
        let (got, _) = judged(&[make::opened(), run(command)], &holding("sp-held"));
        assert_eq!(got.breaches.len(), 1, "{command}");
        assert_eq!(
            (got.breaches[0].line, got.breaches[0].rule),
            (2, Rule::SubmitForAnotherItem)
        );
    }
    for command in [
        "work submit",
        "work submit sp-held",
        "work submit --short 'sp-other is why' --follow-on sp-other",
        "work submit --unit-red-on-base sp-other; work show sp-other",
        "work note - <<'EOF'\nwork submit sp-other\nEOF\nwork submit",
        "echo \"work submit sp-other\"",
        "echo work submit sp-other",
        "SPIRA_WORK_BEAD_ID=$SPIRA_WORK_BEAD_ID work submit",
        "SPIRA_WORK_BEAD_ID=sp-other work show; work submit",
    ] {
        let (got, _) = judged(&[make::opened(), run(command)], &holding("sp-held"));
        assert_eq!(got.breaches, [], "{command}");
    }
}

#[test_id(tsc4k5e)]
#[test]
fn a_rule_whose_fact_is_not_given_is_not_judged() {
    let lines = [
        make::opened(),
        make::said("late").replace("\"at\":0", "\"at\":11"),
        run("work submit sp-other"),
    ];
    let (got, _) = judged(&lines, &Given::default());
    assert_eq!(got.breaches, []);
    assert_eq!(
        got.not_judged,
        [Rule::EntryAfterSessionEnd, Rule::SubmitForAnotherItem]
    );
}

#[test_id(tsc4k7g)]
#[test]
fn a_command_that_cannot_be_read_leaves_the_submit_rule_unjudged() {
    let unread = make::call("c1", "Bash", json!({ "argv": ["work", "submit"] }));
    let (got, _) = judged(&[make::opened(), unread], &holding("sp-held"));
    assert_eq!(got.breaches, []);
    assert!(got.not_judged.contains(&Rule::SubmitForAnotherItem));
}

#[test_id(tsc4k6f)]
#[test]
fn a_run_directory_saga_is_named_for_its_item() {
    for (file, item) in [
        ("sp-a1.saga", "sp-a1"),
        ("sp-a1.2.saga", "sp-a1.2"),
        ("sp-a1.2.review-3.saga", "sp-a1.2"),
    ] {
        assert_eq!(item_of(Path::new(file)).as_deref(), Some(item));
    }
}
