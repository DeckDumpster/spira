//! `work done` on a Skuld request, served: no steward is called before filing, and a request
//! filed from a GitHub issue goes through the source check like any other.

use std::process::{Command, Output};

use testkit::filing_store::FilingStore;

const BRIEF: &str = "## Purpose\nA tool.\n## Surfaces\n- a: `src/a.rs`\n## Conventions\n- r: example: `src/a.rs`; code: `src/a.rs`\n## How to run it\nrun\n## Rulings\n- 2026-12-05: \"approved\"\n## Known departures\nnone\n";

fn demo(tag: &str) -> FilingStore {
    let store = FilingStore::serving(
        tag,
        &[
            (
                "SPIRA_RUNES",
                r#"["builder","skuld","steward","source-check"]"#,
            ),
            ("SPIRA_SKULD_LABEL", "skuld"),
        ],
    );
    let repo = store.dir().join("repo");
    std::fs::create_dir_all(repo.join(".spira")).unwrap();
    std::fs::write(repo.join(".spira/product.md"), BRIEF).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["add", "-A"],
        &["commit", "-q", "-m", "base"],
        &["update-ref", "refs/remotes/local/main", "HEAD"],
    ] {
        let done = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .status()
            .expect("git runs");
        assert!(done.success(), "git {args:?}");
    }
    store
}

fn create(store: &FilingStore, title: &str, extra: &[&str]) -> String {
    let mut args = vec!["content", "create", title, "--silent", "-d", "x"];
    args.extend_from_slice(extra);
    let out = store.ok(&args);
    out.lines().last().expect("an id").trim().to_string()
}

fn said(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn work(store: &FilingStore, bead: &str, args: &[&str]) -> Output {
    store
        .command(&testkit::bin_exe("spira-lc"))
        .args(["work", bead])
        .args(args)
        .output()
        .expect("spira-lc runs")
}

fn listed(store: &FilingStore) -> Vec<serde_json::Value> {
    let out = store.ok(&["content", "list", "--all", "--limit", "0", "--json"]);
    serde_json::from_str(&out[out.find('[').expect("a list")..]).expect("a json list")
}

/// An issue-sourced request of `body`, DONE with `notes` on it.
fn issue_request(store: &FilingStore, body: &str, notes: &str) -> String {
    let out = store.ok(&[
        "content",
        "create",
        "Plan the work",
        "--silent",
        "-d",
        body,
        "-l",
        "repo:demo,skuld",
        "--external-ref",
        "github:o/r#7",
    ]);
    let request = out.lines().last().expect("an id").trim().to_string();
    store.ok(&["create-bead", &request, "--repo", "demo", "--ready"]);
    store.ok(&["work", &request, "note", notes, "--writer", "session"]);
    request
}

fn done(store: &FilingStore, request: &str) {
    let done = work(
        store,
        request,
        &["done", "--delivers", "the drafts", "--actor", "skuld"],
    );
    assert!(done.status.success(), "{}", said(&done));
}

/// The source-check pass over `request`, as the skuld-drafts decider files it.
fn pass_over(store: &FilingStore, request: &str) -> String {
    let body = format!("Request: {request}\nRepo: demo\nReady: 1\nDrafts: ff\n");
    let out = store.ok(&[
        "content",
        "create",
        "Source-check pass",
        "--silent",
        "-l",
        "source-check,repo:demo",
        "-d",
        &body,
    ]);
    let pass = out.lines().last().expect("an id").trim().to_string();
    store.ok(&["create-bead", &pass, "--repo", "demo", "--ready"]);
    pass
}

const DRAFT: &str = "### Draft: One\n\n## Build\nthe thing\nDepends: none\n";
const IMAGE_BODY: &str = "The page\n![view](https://example.com/view.png)";

#[test_id(thd6jz8)]
#[test]
fn work_done_on_an_issue_sourced_request_leaves_its_amendment_for_the_source_check() {
    let store = demo("issue-sourced-amend");
    for body in [IMAGE_BODY, "The page, in words."] {
        let survivor = create(&store, "Old work", &["-l", "plan,repo:demo"]);
        store.ok(&["create-bead", &survivor, "--repo", "demo", "--ready"]);
        let notes = format!("### Amend {survivor}: Old work\n\nnew evidence\n");
        let request = issue_request(&store, body, &notes);
        done(&store, &request);
        let shown = store.ok(&["content", "show", &survivor, "--json"]);
        assert!(!shown.contains("new evidence"), "{body}: {shown}");
        let held = store.ok(&["content", "show", &request, "--json"]);
        assert!(held.contains("skuld_held."), "{body}: {held}");
        let rows = listed(&store);
        assert!(
            !rows.iter().any(|r| r["title"]
                .as_str()
                .is_some_and(|t| t.starts_with("Steward pass"))),
            "{rows:?}"
        );
    }
}

#[test_id(toxcywm)]
#[test]
fn work_done_on_an_issue_sourced_request_files_its_source_check_pass() {
    for (tag, body) in [
        ("issue-sourced-pass-image", IMAGE_BODY),
        ("issue-sourced-pass-words", "The page, in words."),
    ] {
        let store = demo(tag);
        let request = issue_request(&store, body, DRAFT);
        let item = create(&store, "One", &["-l", "plan,repo:demo"]);
        store.ok(&["create-bead", &item, "--repo", "demo", "--ready"]);
        store.ok(&["express", &item]);
        store.ok(&["content", "dep", "add", &item, &request, "--type", "blocks"]);
        done(&store, &request);
        let passes = listed(&store)
            .into_iter()
            .filter(|r| {
                r["title"]
                    .as_str()
                    .is_some_and(|t| t.starts_with("Source-check pass:"))
            })
            .count();
        assert_eq!(passes, 1, "{body}");
    }
}

#[test_id(t67trhr)]
#[test]
fn the_pass_over_an_issue_sourced_request_is_shown_the_issues_artifacts() {
    let store = demo("issue-sourced-packet");
    let request = issue_request(&store, IMAGE_BODY, DRAFT);
    done(&store, &request);
    let pass = pass_over(&store, &request);
    let shown = work(
        &store,
        &pass,
        &["source-verdict", "show", "--actor", "source-check"],
    );
    assert!(
        said(&shown).contains("# The issue's artifacts\n\n- https://example.com/view.png\n"),
        "{}",
        said(&shown)
    );
}

#[test_id(tdwy2d9)]
#[test]
fn a_pass_over_an_item_from_an_issue_is_refused_an_ask_and_told_to_note_the_departure() {
    let store = demo("issue-sourced-ask");
    let request = create(
        &store,
        "Plan the work",
        &["-l", "repo:demo,skuld", "--external-ref", "github:o/r#7"],
    );
    let item = create(
        &store,
        "One",
        &[
            "-l",
            "plan,repo:demo",
            "--metadata-field",
            &format!("drafted_by={request}"),
        ],
    );
    let pass = store.ok(&[
        "content",
        "create",
        "Steward pass",
        "--silent",
        "-l",
        "steward,repo:demo",
        "-d",
        &format!("Item: {item}\nRepo: demo\nReady: 1\n"),
    ]);
    let pass = pass.lines().last().expect("an id").trim().to_string();
    store.ok(&["create-bead", &pass, "--repo", "demo", "--ready"]);
    for call in [
        &[
            "ask",
            "--subject",
            "May the brief change?",
            "--kind",
            "question",
            "--default",
            "no",
            "--actor",
            "steward",
        ][..],
        &[
            "blocked",
            "May the brief change?",
            "--default",
            "no",
            "--to",
            "concierge",
            "--actor",
            "steward",
        ],
    ] {
        let out = work(&store, &pass, call);
        assert_eq!(out.status.code(), Some(3), "{}", said(&out));
        assert!(said(&out).contains("departs"), "{}", said(&out));
    }
}

#[test_id(t2llcfl)]
#[test]
fn the_redraft_and_decline_verbs_act_on_a_gapped_issue_sourced_request() {
    let store = demo("issue-sourced-verbs");
    let request = issue_request(&store, IMAGE_BODY, DRAFT);
    done(&store, &request);
    let pass = pass_over(&store, &request);
    let ledger = "artifact: https://example.com/view.png | unnamed";
    let judged = store
        .command(&testkit::bin_exe("spira-lc"))
        .args(["work", &pass, "source-verdict", "gaps", "1"])
        .args(["--stdin", ledger, "--actor", "source-check"])
        .output()
        .expect("spira-lc runs");
    assert!(judged.status.success(), "{}", said(&judged));
    let redraft = work(
        &store,
        "-",
        &["skuld-redraft", &request, "--actor", "skuld-drafts"],
    );
    assert!(said(&redraft).contains("done"), "{}", said(&redraft));
    let title = "Plan the work";
    let redrafted = listed(&store)
        .into_iter()
        .filter(|r| r["title"] == title && r["id"] != request.as_str())
        .count();
    assert_eq!(redrafted, 1, "{}", said(&redraft));
    let decline = work(
        &store,
        "-",
        &[
            "skuld-decline",
            &request,
            "One",
            "gaps",
            "--actor",
            "skuld-drafts",
        ],
    );
    assert!(said(&decline).contains("done"), "{}", said(&decline));
    let row = store.ok(&["content", "show", &request, "--json"]);
    assert!(row.contains("skuld_declined."), "{row}");
}
