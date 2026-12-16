//! `work verdict` on a change pass, served, over an item that has already landed: the steward
//! advises, so a departure is noted and recorded, a return is refused, and nothing moves.

use std::path::Path;
use std::process::{Command, Output};

use testkit::filing_store::FilingStore;

const BRIEF: &str = "## Surfaces\n- Cards: served by `web/cards.rs`\n\n## Conventions\n- use the helper - example: `web/cards.rs`; code: `web/cards.rs`\n";
const LINE: &str = "brief: \"use the helper - example: `web/cards.rs`; code: `web/cards.rs`\"";

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn commit(repo: &Path, path: &str, text: &str, message: &str) -> String {
    std::fs::create_dir_all(repo.join(path).parent().expect("a parent")).unwrap();
    std::fs::write(repo.join(path), text).unwrap();
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", message]);
    git(repo, &["rev-parse", "HEAD"])
}

fn create(store: &FilingStore, title: &str, description: &str, labels: &str) -> String {
    let out = store.ok(&[
        "content",
        "create",
        title,
        "--silent",
        "-l",
        labels,
        "-d",
        description,
    ]);
    out.lines().last().expect("an id").trim().to_string()
}

fn state(store: &FilingStore, id: &str) -> String {
    let out = store.ok(&["list", "--ids", id]);
    let rows: serde_json::Value = serde_json::from_str(&out).expect("json");
    rows[0]["state"].as_str().expect("a state").to_string()
}

fn verdict(store: &FilingStore, pass: &str, args: &[&str], body: &str) -> Output {
    store
        .command(&testkit::bin_exe("spira-lc"))
        .args(["work", pass, "verdict"])
        .args(args)
        .args(["--stdin", body, "--actor", "steward"])
        .output()
        .expect("spira-lc runs")
}

fn said(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test_id(tgmlomv)]
#[test]
fn a_departure_on_a_landed_item_is_noted_and_recorded_and_a_return_is_refused() {
    let store = FilingStore::serving(
        "change-verdict",
        &[("SPIRA_RUNES", r#"["builder","steward"]"#)],
    );
    let repo = store.dir().join("repo");
    git(&repo, &["init", "-q", "-b", "main"]);
    let base = commit(&repo, ".spira/product.md", BRIEF, "base");
    let tip = commit(
        &repo,
        "web/cards.rs",
        "fn draw_cards_by_hand() {}\n",
        "cards",
    );
    git(&repo, &["update-ref", "refs/remotes/local/main", "HEAD"]);

    let item = create(
        &store,
        "Draw cards",
        "## Build\ndraw cards",
        "plan,repo:demo",
    );
    store.ok(&[
        "create-bead",
        &item,
        "--repo",
        "demo",
        "--submitted-tip",
        &tip,
    ]);
    store.ok(&[
        "event",
        "bead",
        &item,
        "--expect",
        "SUBMITTED",
        "--version",
        "1",
        "--actor",
        "t",
        "--kind",
        r#"{"ContentOnBase":{"proof":"ancestry:test"}}"#,
    ]);
    assert_eq!(state(&store, &item), "LANDED");
    let body = format!("Item: {item}\nRepo: demo\nReady: 1\nTip: {tip}\nBase: {base}\n");
    let pass = create(&store, "Steward pass", &body, "steward,repo:demo");
    store.ok(&["create-bead", &pass, "--repo", "demo", "--ready"]);

    let quote = ["--quote", "draw_cards_by_hand", "-"];
    let returned = verdict(
        &store,
        &pass,
        &[&["Draw cards", "return"][..], &quote].concat(),
        LINE,
    );
    assert_eq!(returned.status.code(), Some(3), "{}", said(&returned));
    assert!(
        said(&returned).contains("fits or departs"),
        "{}",
        said(&returned)
    );
    assert_eq!(state(&store, &item), "LANDED");

    let departed = verdict(
        &store,
        &pass,
        &[&["Draw cards", "departs"][..], &quote].concat(),
        LINE,
    );
    assert!(departed.status.success(), "{}", said(&departed));
    assert_eq!(state(&store, &item), "LANDED");
    let shown = store.ok(&["content", "show", &item, "--json"]);
    assert!(shown.contains("Steward verdict: departs"), "{shown}");
    assert!(shown.contains("draw_cards_by_hand"), "{shown}");
    let facts = store.ok(&[
        "fact",
        "list",
        "--ids",
        &item,
        "--kinds",
        "steward-departure",
    ]);
    assert!(facts.contains("Draw cards"), "{facts}");
}

#[test_id(tlm7gp0)]
#[test]
fn work_done_on_a_pass_that_can_give_no_verdict_closes_on_its_reason_noted_on_the_item() {
    let store = FilingStore::serving(
        "change-no-verdict",
        &[("SPIRA_RUNES", r#"["builder","steward"]"#)],
    );
    let item = create(
        &store,
        "Draw cards",
        "## Build\ndraw cards",
        "plan,repo:demo",
    );
    store.ok(&[
        "create-bead",
        &item,
        "--repo",
        "demo",
        "--submitted-tip",
        "t1",
    ]);
    let body = format!("Item: {item}\nRepo: demo\nReady: 1\nTip: t1\nBase: b0\n");
    let pass = create(&store, "Steward pass", &body, "steward,repo:demo");
    store.ok(&["create-bead", &pass, "--repo", "demo", "--ready"]);
    let done = |extra: &[&str]| {
        store
            .command(&testkit::bin_exe("spira-lc"))
            .args([
                "work",
                &pass,
                "done",
                "--delivers",
                "none",
                "--actor",
                "steward",
            ])
            .args(extra)
            .output()
            .expect("spira-lc runs")
    };

    let refused = done(&[]);
    assert_eq!(refused.status.code(), Some(3), "{}", said(&refused));
    assert!(
        said(&refused).contains("--no-verdict"),
        "{}",
        said(&refused)
    );

    let closed = done(&["--no-verdict", "the capture would not start"]);
    assert!(closed.status.success(), "{}", said(&closed));
    assert_eq!(state(&store, &pass), "DONE");
    let shown = store.ok(&["content", "show", &item, "--json"]);
    assert!(
        shown.contains("Steward gave no verdict at t1: the capture would not start"),
        "{shown}"
    );
}
