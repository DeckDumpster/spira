//! A request through its cover sheet: the built `work` client against a served store.

use std::path::Path;

use serde_json::{json, Value};
use testkit::filing_store::FilingStore;

const ISSUE: &str = "https://github.com/o/r/issues/7 by alice\n\nMake the page match `card.html`.";

fn world() -> FilingStore {
    world_with(&[])
}

const KEYS: [(&str, &str); 3] = [
    ("SPIRA_RUNES", r#"["builder","skuld"]"#),
    ("SPIRA_SKULD_LABEL", "draft"),
    ("SPIRA_PLAN_LABEL", "plan"),
];

fn world_with(extra: &[(&str, &str)]) -> FilingStore {
    FilingStore::serving("sheet", &[&KEYS[..], extra].concat())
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
    claimed_labelled(store, n, "draft,repo:demo")
}

fn claimed_labelled(store: &FilingStore, n: u32, labels: &str) -> String {
    let out = store.ok(&[
        "content",
        "create",
        &format!("Issue {n}"),
        "--silent",
        "-l",
        labels,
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

#[test_id(tc7r0se)]
#[test]
fn work_show_says_how_the_items_latest_request_ended_after_a_restart_cut_it_off() {
    let store = FilingStore::serving_without_runner("sheet", &KEYS);
    let id = claimed(&store, 7);
    let argv = format!(r#"["work","{id}","file-followup"]"#);
    let put = store.ok(&[
        "work-request",
        "put",
        "--bead",
        &id,
        "--actor",
        "builder",
        "--argv-json",
        &argv,
    ]);
    let request = serde_json::from_str::<Value>(&put).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    store.ok(&[
        "work-request",
        "take",
        &request,
        "--runner",
        "broker-exec@4000000000.1",
    ]);
    let running = store.ok(&["work", &id, "show"]);
    assert!(
        running.contains(&format!(
            "LAST REQUEST: {request} work file-followup — cut off by a restart"
        )),
        "{running}"
    );
    store.ok(&["work-request", "cut", &request]);
    let ended = store.ok(&["work", &id, "show"]);
    assert!(
        ended.contains(&format!(
            "LAST REQUEST: {request} work file-followup — ended with exit 124: cut off: a restart ended the runner"
        )),
        "{ended}"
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
    for subject in ["Should the card be blue?", "Should the card have a border?"] {
        assert!(waiting.contains(subject), "{waiting}");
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

fn labels(store: &FilingStore, id: &str) -> String {
    row(store, &["content", "show", id, "--json"])["labels"].to_string()
}

fn state(store: &FilingStore, id: &str) -> String {
    let bead = row(store, &["show", id]);
    bead["bead"]["state"].as_str().expect("a state").to_string()
}

fn event(store: &FilingStore, id: &str, kind: Value) {
    let bead = row(store, &["show", id]);
    let (state, version) = (&bead["bead"]["state"], &bead["bead"]["version"]);
    store.ok(&[
        "event",
        "bead",
        id,
        "--expect",
        state.as_str().expect("a state"),
        "--version",
        version.as_str().expect("a version"),
        "--actor",
        "h",
        "--kind",
        &kind.to_string(),
    ]);
}

fn claim(store: &FilingStore, id: &str, persona: &str) {
    let kind = json!({"Claim": {"holder": "h", "lease_until": 4102444800i64, "persona": persona}});
    event(store, id, kind);
}

/// `bead amend <id> <args>` as the Concierge, and what it printed.
fn amend(store: &FilingStore, id: &str, args: &[&str]) -> String {
    let out = store
        .command(&testkit::bin_exe("bead"))
        .arg("--home")
        .arg(testkit::manifest_dir().join("../spira"))
        .args(["amend", id])
        .args(args)
        .env("BEADS_ACTOR", "concierge")
        .env("SPIRA_NOW", "0")
        .current_dir(store.dir())
        .output()
        .expect("bead runs");
    let said = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
    assert!(out.status.success(), "{said}");
    said
}

fn assert_builders(store: &FilingStore, id: &str) {
    let held = labels(store, id);
    assert!(
        held.contains("\"plan\"") && !held.contains("\"draft\""),
        "{held}"
    );
}

#[test_id(tsh33t5)]
#[test]
fn nothing_added_after_a_ready_sheet_sends_the_item_back_to_skuld() {
    let store = world_with(&[("SPIRA_SCOPE_LABEL", "scoped")]);
    let id = claimed_labelled(&store, 7, "scoped,draft,repo:demo");
    let (taken, said) = hand_in(&store, &id, &READY.replace("#8", "none"));
    assert!(taken, "{said}");
    event(&store, &id, json!("Release"));

    let body = store.dir().join("words");
    std::fs::write(&body, "Retires: none\nmerge it\n").unwrap();
    let body = body.display().to_string();
    let changes: [&[&str]; 4] = [
        &["--note", "a hint"],
        &["--append-body", &body],
        &["--body-file", &body, "--replace"],
        &["--priority", "1"],
    ];
    for change in changes {
        let said = amend(&store, &id, change);
        assert!(said.contains("the next builder reads it"), "{said}");
        assert_builders(&store, &id);
    }

    claim(&store, &id, "builder");
    let tip = "a".repeat(40);
    event(&store, &id, json!({"Submit": {"tip": tip}}));
    let back = json!({"Reopened": {"tip": tip, "cause": "red", "bars_tip": true}});
    event(&store, &id, back);
    assert_eq!(state(&store, &id), "REWORK");
    amend(&store, &id, &["--note", "after the send-back"]);
    assert_builders(&store, &id);

    let shown = store.ok(&["work", &id, "show"]);
    for mark in [
        "added 1970-01-01T00:00:00Z by concierge",
        "replaced 1970-01-01T00:00:00Z by concierge",
    ] {
        assert!(shown.contains(mark), "{mark}: {shown}");
    }
    let at = |said: &str| {
        shown
            .find(said)
            .unwrap_or_else(|| panic!("{said}: {shown}"))
    };
    assert!(at("Verdict: ready") < at("after the send-back"));
}

#[test_id(tsh33t6)]
#[test]
fn an_answered_question_goes_to_skuld_once() {
    let maildirs = testkit::TempDir::new("sheet-answer-mail");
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
    let asked = READY.replace("#8", "none").replace(
        "Verdict: ready",
        "Verdict: question\nQuestion: Blue? I would pick blue.",
    );
    let (taken, said) = hand_in(&store, &id, &asked);
    assert!(taken, "{said}");
    event(&store, &id, json!("Release"));
    store.ok(&["reply", &id, "answer-1", "h"]);
    assert!(labels(&store, &id).contains("\"draft\""));

    claim(&store, &id, "skuld");
    let (taken, said) = hand_in(&store, &id, &READY.replace("#8", "none"));
    assert!(taken, "{said}");
    event(&store, &id, json!("Release"));
    amend(&store, &id, &["--note", "and a border"]);
    assert_builders(&store, &id);
}

#[test_id(tsh33t7)]
#[test]
fn a_refused_item_stays_skulds_and_has_no_ready_sheet() {
    let store = world();
    let out = store.ok(&[
        "content",
        "create",
        "Not from an issue",
        "--silent",
        "-l",
        "draft,repo:demo",
        "-d",
        ISSUE,
    ]);
    let id = out.lines().last().expect("an id").trim().to_string();
    store.ok(&["create-bead", &id, "--repo", "demo", "--ready"]);
    claim(&store, &id, "skuld");
    let refused = READY
        .replace("#8", "none")
        .replace("Verdict: ready", "Verdict: no\nWhy: already covered");
    let (taken, said) = hand_in(&store, &id, &refused);
    assert!(taken, "{said}");
    let held = labels(&store, &id);
    assert!(
        held.contains("\"draft\"") && !held.contains("\"plan\""),
        "opened again, it is Skuld's: {held}"
    );
}

#[test_id(tsh33t8)]
#[test]
fn a_question_goes_to_the_concierge_unless_it_is_the_operators_and_a_reply_lifts_the_hold() {
    let maildirs = testkit::TempDir::new("sheet-route-mail");
    let store = world_with(&[
        (
            "SPIRA_MAIL_KINDS",
            &testkit::manifest_dir()
                .join("../spira/mail/kinds")
                .display()
                .to_string(),
        ),
        ("SPIRA_MAIL", &maildirs.path().display().to_string()),
        // The item is in Spira's own repository: that alone sends nothing to the operator.
        ("SPIRA_HOME_REPO", "demo"),
    ]);
    let mail = store.dir().join("release/bin/mail");
    std::os::unix::fs::symlink(testkit::bin_exe("mail"), mail).unwrap();
    let delivered = |mailbox: &str| {
        let new = maildirs.path().join(mailbox).join("new");
        std::fs::read_dir(new)
            .into_iter()
            .flatten()
            .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
            .collect::<String>()
    };
    for (n, verdict, to, not_to) in [
        (1, "question", "concierge", "operator"),
        (2, "question for the operator", "operator", "concierge"),
    ] {
        let out = store.ok(&[
            "content",
            "create",
            &format!("Filed {n}"),
            "--silent",
            "-l",
            "draft,repo:demo",
            "-d",
            "A request with no issue.",
        ]);
        let id = out.lines().last().expect("an id").trim().to_string();
        store.ok(&["create-bead", &id, "--repo", "demo", "--ready"]);
        claim(&store, &id, "skuld");
        let question = format!("1. Blue {n}? I would pick blue.\n2. A border? I would pick none.");
        let pickless = READY.replace("#8", "none").replace(
            "Verdict: ready",
            &format!("Verdict: {verdict}\nQuestion: Blue or red?"),
        );
        let (taken, said) = hand_in(&store, &id, &pickless);
        assert!(!taken && said.contains("holds no pick"), "{said}");
        assert!(!delivered(to).contains("Blue or red?"), "{said}");
        let holds = |id: &str| row(&store, &["show", id])["bead"]["holds"].to_string();
        assert!(!holds(&id).contains("ask"), "{}", holds(&id));
        let asked = READY.replace("#8", "none").replace(
            "Verdict: ready",
            &format!("Verdict: {verdict}\nQuestion: {question}"),
        );
        let (taken, said) = hand_in(&store, &id, &asked);
        assert!(taken, "{said}");
        let sent = delivered(to);
        assert!(sent.contains(&question), "{to}: {said}");
        assert!(
            sent.contains("X-Spira-Default: 1. I would pick blue. 2. I would pick none.\n"),
            "{sent}"
        );
        assert!(!delivered(not_to).contains(&question), "{not_to}");
        assert!(holds(&id).contains("ask"), "{}", holds(&id));
        event(&store, &id, json!("Release"));
        store.ok(&["reply", &id, "answer-1", "h"]);
        assert!(!holds(&id).contains("ask"), "{}", holds(&id));
    }
}
