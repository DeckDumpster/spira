//! `work done` on a Skuld request, served: no steward is called before filing, and a request
//! filed from a GitHub issue has nothing held.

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

#[test_id(trdn172)]
#[test]
fn work_done_on_an_issue_sourced_request_holds_nothing_and_dispatches_no_steward_pass() {
    let store = demo("issue-sourced-done");
    let survivor = create(&store, "Old work", &["-l", "plan,repo:demo"]);
    store.ok(&["create-bead", &survivor, "--repo", "demo", "--ready"]);
    let replaced = create(&store, "Stale work", &["-l", "plan,repo:demo"]);
    store.ok(&["create-bead", &replaced, "--repo", "demo", "--ready"]);
    let request = create(
        &store,
        "Plan the work",
        &["-l", "repo:demo,skuld", "--external-ref", "github:o/r#7"],
    );
    store.ok(&["create-bead", &request, "--repo", "demo", "--ready"]);
    let notes = format!(
        "### Draft: One\n\n## Build\nthe thing\nDepends: none\n\n### Amend {survivor}: Old work\n\nnew evidence\n\n### Replace {replaced}: Stale work\n\n## Build\nthe replacement thing\n"
    );
    store.ok(&["work", &request, "note", &notes, "--writer", "session"]);
    let done = work(
        &store,
        &request,
        &["done", "--delivers", "the drafts", "--actor", "skuld"],
    );
    assert!(done.status.success(), "{}", said(&done));
    let rows = listed(&store);
    assert!(
        !rows.iter().any(|r| r["title"]
            .as_str()
            .is_some_and(|t| t.starts_with("Steward pass"))),
        "{rows:?}"
    );
    let row = |id: &str| {
        rows.iter()
            .find(|r| r["id"] == id)
            .unwrap_or_else(|| panic!("{id}: {rows:?}"))
    };
    assert!(
        !row(&request)["metadata"]
            .to_string()
            .contains("skuld_held."),
        "{}",
        row(&request)
    );
    let shown = store.ok(&["content", "show", &survivor, "--json"]);
    assert!(shown.contains("new evidence"), "{shown}");
}

#[test_id(t3wxouz)]
#[test]
fn work_done_on_an_ordinary_request_in_a_briefed_repository_files_no_steward_pass() {
    let store = demo("ordinary-done");
    let request = create(&store, "Plan the work", &["-l", "repo:demo,skuld"]);
    store.ok(&["create-bead", &request, "--repo", "demo", "--ready"]);
    let notes = "### Draft: One\n\n## Build\nthe thing\nDepends: none\n";
    store.ok(&["work", &request, "note", notes, "--writer", "session"]);
    let done = work(
        &store,
        &request,
        &["done", "--delivers", "the drafts", "--actor", "skuld"],
    );
    assert!(done.status.success(), "{}", said(&done));
    let rows = listed(&store);
    assert!(
        !rows.iter().any(|r| r["title"]
            .as_str()
            .is_some_and(|t| t.starts_with("Steward pass"))),
        "{rows:?}"
    );
    let row = store.ok(&["list", "--bare", "--ids", &request]);
    assert!(row.contains("DONE"), "{row}");
}

#[test_id(teia8un)]
#[test]
fn the_redraft_and_decline_verbs_touch_nothing_of_an_issue_sourced_request() {
    let store = demo("issue-sourced-verbs");
    let request = create(
        &store,
        "Plan the work",
        &["-l", "repo:demo,skuld", "--external-ref", "github:o/r#7"],
    );
    store.ok(&["create-bead", &request, "--repo", "demo", "--ready"]);
    let notes = "### Draft: One\n\n## Build\nthe thing\nDepends: none\n";
    store.ok(&["work", &request, "note", notes, "--writer", "session"]);
    let before = listed(&store);
    let redraft = work(
        &store,
        "-",
        &["skuld-redraft", &request, "--actor", "skuld-drafts"],
    );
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
    assert!(said(&redraft).contains("waiting"), "{}", said(&redraft));
    assert!(
        said(&decline).contains("declines none"),
        "{}",
        said(&decline)
    );
    assert_eq!(listed(&store), before);
}
