//! `bead.sh file` over an item that already holds the title, served: it answers with the item
//! only when the item is this filing, and otherwise refuses and writes nothing.

use std::process::Output;

use testkit::filing_store::FilingStore;

const BODY: &str = "## Build\nThe first thing.\n";

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn said(out: &Output) -> String {
    format!("{}{}", text(&out.stdout), text(&out.stderr))
}

fn bead_sh(store: &FilingStore, args: &[&str]) -> Output {
    let script = store.dir().join("release/spira/bead.sh");
    store.run(|| {
        let mut c = store.command(&script);
        c.args(args);
        c
    })
}

fn body_file(store: &FilingStore, text: &str) -> String {
    let path = store.dir().join("filing-body.md");
    std::fs::write(&path, text).unwrap();
    path.display().to_string()
}

fn file_work(store: &FilingStore, title: &str, body: &str, extra: &[&str]) -> Output {
    let body = body_file(store, body);
    let mut args = vec![
        "file",
        title,
        "--for",
        "builder",
        "--repo",
        "demo",
        "--body-file",
        &body,
    ];
    args.extend(extra);
    bead_sh(store, &args)
}

fn filed(out: &Output) -> String {
    assert!(out.status.success(), "{}", said(out));
    text(&out.stdout).trim().to_string()
}

fn titled(store: &FilingStore, title: &str) -> Vec<serde_json::Value> {
    let out = store.ok(&["content", "list", "--all", "--limit", "0", "--json"]);
    let all: Vec<serde_json::Value> =
        serde_json::from_str(&out[out.find('[').expect("a list")..]).expect("a json list");
    all.into_iter().filter(|b| b["title"] == title).collect()
}

/// Everything a refused filing must leave as it found it.
fn recorded(store: &FilingStore, id: &str) -> (String, String) {
    (
        store.ok(&["content", "show", id, "--json"]),
        store.ok(&["show", id]),
    )
}

fn close_row(store: &FilingStore, id: &str) {
    store.close_content_row(id);
    let shown = store.ok(&["content", "show", id, "--json"]);
    assert!(shown.contains(r#""status":"closed""#), "{shown}");
}

/// Ends the item's lifecycle and leaves its content row open.
fn finish(store: &FilingStore, id: &str) {
    let row: serde_json::Value = serde_json::from_str(&store.ok(&["show", id])).expect("json");
    let version = row["bead"]["version"].as_str().expect("a version");
    store.ok(&[
        "event",
        "bead",
        id,
        "--expect",
        "READY",
        "--version",
        version,
        "--actor",
        "builder",
        "--kind",
        r#"{"Done":{"delivers":"finished for the test"}}"#,
    ]);
    let shown = store.ok(&["content", "show", id, "--json"]);
    assert!(shown.contains(r#""status":"open""#), "{shown}");
}

fn assert_refused(out: &Output, id: &str, state: &str) {
    let err = text(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{}", said(out));
    assert_eq!(text(&out.stdout), "", "{err}");
    for part in [
        id,
        state,
        "nothing was created",
        "body given was not recorded",
        "under a title that says what is new",
    ] {
        assert!(err.contains(part), "{part:?} missing from: {err}");
    }
}

#[test_id(tk1nuvt)]
#[test]
fn a_filing_over_a_finished_item_with_a_new_body_is_refused_and_writes_nothing() {
    let store = FilingStore::serving("refile-finished", &[]);
    let id = filed(&file_work(&store, "the work", BODY, &[]));
    finish(&store, &id);
    for row_closed in [false, true] {
        if row_closed {
            close_row(&store, &id);
        }
        let before = recorded(&store, &id);
        for extra in [&["--express"][..], &["--express", "--json"]] {
            let out = file_work(&store, "the work", "## Build\nAnother thing.\n", extra);
            assert_refused(&out, &id, "DONE");
            assert_eq!(titled(&store, "the work").len(), 1);
            assert_eq!(recorded(&store, &id), before);
        }
    }
}

#[test_id(trwte2t)]
#[test]
fn a_filing_of_the_body_a_finished_item_holds_is_refused_once_its_row_is_closed() {
    let store = FilingStore::serving("refile-same-finished", &[]);
    let id = filed(&file_work(&store, "the work", BODY, &[]));
    finish(&store, &id);
    close_row(&store, &id);
    let out = file_work(&store, "the work", BODY, &[]);
    assert_refused(&out, &id, "DONE");
    assert_eq!(titled(&store, "the work").len(), 1);
}

#[test_id(tth7gl3)]
#[test]
fn a_same_body_retry_over_a_live_item_is_answered_with_it_and_its_state() {
    let store = FilingStore::serving("refile-live", &[]);
    let id = filed(&file_work(&store, "the work", BODY, &[]));
    let out = file_work(&store, "the work", BODY, &[]);
    assert_eq!(filed(&out), id);
    let err = text(&out.stderr);
    assert!(
        err.contains("nothing new was created") && err.contains("READY") && err.contains(&id),
        "{err}"
    );
    assert_eq!(titled(&store, "the work").len(), 1);
}

#[test_id(twey3jn)]
#[test]
fn an_insight_filed_again_after_the_request_ledger_is_the_same_insight() {
    let store = FilingStore::serving("refile-insight", &[("SPIRA_LC_REQUEST_LEDGER_SECS", "0")]);
    let body = body_file(&store, "what was seen\n");
    let file = || {
        bead_sh(
            &store,
            &["file", "seen", "--kind", "insight", "--body-file", &body],
        )
    };
    let id = filed(&file());
    assert_eq!(filed(&file()), id);
    assert_eq!(titled(&store, "seen").len(), 1);
}
