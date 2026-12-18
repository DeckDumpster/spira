//! A request through its cover sheet: the built `work` client against a served store.

use std::path::Path;

use serde_json::{json, Value};
use testkit::filing_store::FilingStore;

const ISSUE: &str = "https://github.com/o/r/issues/7 by alice\n\nMake the page match `card.html`.";

fn world() -> FilingStore {
    world_with(&[])
}

fn world_with(extra: &[(&str, &str)]) -> FilingStore {
    let base = [
        ("SPIRA_RUNES", r#"["builder","skuld"]"#),
        ("SPIRA_SKULD_LABEL", "draft"),
        ("SPIRA_PLAN_LABEL", "plan"),
    ];
    FilingStore::serving("sheet", &[&base[..], extra].concat())
}

fn row(store: &FilingStore, args: &[&str]) -> Value {
    let out = store.ok(args);
    let v: Value = serde_json::from_str(&out[out.find(['[', '{']).expect("json")..]).unwrap();
    match v {
        Value::Array(a) => a[0].clone(),
        v => v,
    }
}

/// The issue `github:o/r#<n>` as the intake files it, claimed by a Skuld session.
fn claimed(store: &FilingStore, n: u32) -> String {
    let out = store.ok(&[
        "content",
        "create",
        &format!("Issue {n}"),
        "--silent",
        "-l",
        "draft,repo:demo",
        "--external-ref",
        &format!("github:o/r#{n}"),
        "-d",
        ISSUE,
    ]);
    let id = out.lines().last().expect("an id").trim().to_string();
    store.ok(&["create-bead", &id, "--repo", "demo", "--ready"]);
    let bead = row(store, &["show", &id]);
    let kind = json!({"Claim": {"holder": "h", "lease_until": 4102444800i64, "persona": "skuld"}});
    store.ok(&[
        "event",
        "bead",
        &id,
        "--expect",
        "READY",
        "--version",
        bead["bead"]["version"].as_str().expect("a version"),
        "--actor",
        "h",
        "--kind",
        &kind.to_string(),
    ]);
    id
}

/// `work sheet -` as `id`'s Skuld session, and whether it was taken.
fn hand_in(store: &FilingStore, id: &str, sheet: &str) -> (bool, String) {
    let scratch = store.dir().join("scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    std::fs::write(scratch.join("sheet"), sheet).unwrap();
    let out = store
        .command(Path::new("sh"))
        .args(["-c", "work sheet - < sheet"])
        .current_dir(&scratch)
        .env("SPIRA_WORK_BEAD_ID", id)
        .env("SPIRA_RUNE", "skuld")
        .env(
            "PATH",
            format!(
                "{}:{}",
                testkit::bin_exe("work").parent().unwrap().display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .output()
        .expect("sh runs");
    let said = [out.stdout, out.stderr].concat();
    (
        out.status.success(),
        String::from_utf8_lossy(&said).into_owned(),
    )
}

const READY: &str = "Expected: in the issue\nDone when: in the issue\nLimits: none\nWaits for: #8\nPriority: P2, nothing is broken\nVerdict: ready\n";

#[test_id(tsh33t1)]
#[test]
fn a_ready_sheet_hands_the_same_item_to_the_builders_with_the_issue_as_written() {
    let store = world();
    let other = claimed(&store, 8);
    let id = claimed(&store, 7);

    let (taken, said) = hand_in(&store, &id, READY);
    assert!(taken, "{said}");

    let item = row(&store, &["content", "show", &id, "--json"]);
    let labels: Vec<&str> = item["labels"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        labels.contains(&"plan") && !labels.contains(&"draft"),
        "{labels:?}"
    );
    assert_eq!(item["priority"], 2);
    assert_eq!(item["description"], ISSUE);
    assert!(
        item["dependencies"].to_string().contains(&other),
        "it waits for the item of #8: {item}"
    );
    let shown = store.ok(&["work", &id, "show"]);
    let (sheet, request) = (shown.find("Verdict: ready"), shown.find("card.html"));
    assert!(
        sheet.is_some() && sheet < request,
        "the sheet is above the request: {shown}"
    );
}

#[test_id(tsh33t2)]
#[test]
fn an_operators_issue_is_never_refused_and_a_half_filled_sheet_changes_nothing() {
    let store = world();
    let id = claimed(&store, 7);
    for (sheet, why) in [
        (
            READY.replace("Verdict: ready", "Verdict: no\nWhy: not worth it"),
            "ask a question instead",
        ),
        (READY.replace("Done when: in the issue\n", ""), "Done when"),
    ] {
        let (taken, said) = hand_in(&store, &id, &sheet);
        assert!(!taken && said.contains(why), "{said}");
    }
    let item = row(&store, &["content", "show", &id, "--json"]);
    assert!(item["labels"].to_string().contains("draft"), "{item}");
    assert_eq!(row(&store, &["show", &id])["bead"]["state"], "WORKING");
}

#[test_id(tsh33t3)]
#[test]
fn two_different_questions_on_one_item_both_go_out_and_a_repeat_does_not() {
    let maildirs = testkit::TempDir::new("sheet-mail");
    let store = world_with(&[
        (
            "SPIRA_MAIL_KINDS",
            &testkit::manifest_dir()
                .join("../spira/mail/kinds")
                .display()
                .to_string(),
        ),
        ("SPIRA_MAIL", &maildirs.path().display().to_string()),
    ]);
    let mail = store.dir().join("release/bin/mail");
    std::os::unix::fs::symlink(testkit::bin_exe("mail"), mail).unwrap();
    let id = claimed(&store, 7);
    let ask = |question: &str| {
        let sheet = READY.replace("#8", "none").replace(
            "Verdict: ready",
            &format!("Verdict: question\nQuestion: {question}"),
        );
        hand_in(&store, &id, &sheet)
    };
    let questions = [
        "Should the card be blue? I would pick blue.",
        "Should the card have a border? I would pick none.",
    ];
    for question in questions {
        let (taken, said) = ask(question);
        assert!(taken, "{said}");
    }
    let waiting = store.ok(&["list-asks"]);
    for question in questions {
        assert!(waiting.contains(question), "{waiting}");
    }
    let (taken, said) = ask(questions[0]);
    assert!(!taken && said.contains("do not send it again"), "{said}");
}

#[test_id(tsh33t4)]
#[test]
fn a_priority_set_by_amend_stands_after_a_sheet_and_an_unamended_one_takes_the_sheets() {
    let store = world();
    let (amended, plain) = (claimed(&store, 7), claimed(&store, 8));
    store.ok(&["content", "update", &amended, "--priority", "0"]);
    store.ok(&[
        "content",
        "note",
        &amended,
        &::bead::priority_note("op", Some(2), 0, None),
        "--writer",
        "bead.sh",
    ]);
    for id in [&amended, &plain] {
        let (taken, said) = hand_in(&store, id, &READY.replace("#8", "none"));
        assert!(taken, "{said}");
    }
    let priority = |id: &str| row(&store, &["content", "show", id, "--json"])["priority"].clone();
    assert_eq!(priority(&amended), 0);
    assert_eq!(priority(&plain), 2);
}
