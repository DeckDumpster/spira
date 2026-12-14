//! The pass filing against a served content store whose `demo` repository fails its contract.

use std::path::Path;

use deciders::steward_change::Item;
use spira_store::lc_call::LcClient;
use testkit::filing_store::FilingStore;
use worker_git::steward_change::{act, observe, Action, Asked, Looking, Row};

#[test_id(txn3378)]
#[test]
fn the_landed_pass_of_a_contract_fix_item_is_a_contract_fix_and_no_other_is_admitted() {
    for (tag, labels, fixes) in [
        ("steward-change-fix", "repo:demo,repo-contract-fix", true),
        ("steward-change-nofix", "repo:demo", false),
    ] {
        let store = FilingStore::serving_enforcing_contract(
            tag,
            &[("SPIRA_RUNES", r#"["builder","steward"]"#)],
        );
        testkit::write_exe(
            store.dir().join("release/bin/repo-contract"),
            "#!/bin/sh\necho 'not met submit-checks: none declared'\nexit 1\n",
        );
        let out = store.ok(&[
            "content", "create", "A change", "--silent", "-l", labels, "-d", "x",
        ]);
        let id = out.lines().last().expect("an id").trim().to_string();
        store.ok(&["create-bead", &id, "--repo", "demo", "--ready"]);
        let item = Item {
            id: id.clone(),
            tip: "a".repeat(40),
            base: "b".repeat(40),
            repo: "demo".into(),
            priority: 1,
            ready_ms: 1_000,
            pass: None,
            judged: false,
            landed: true,
            recorded: false,
            captures: false,
        };
        let lc = LcClient::socket(store.socket());
        let looking = Looking {
            lc: &lc,
            run: Path::new("."),
            repo_of: &|_| Ok(None),
            git: &|_, _| Err("no git is read to file a pass".into()),
            allowed_secs: 600,
            now_secs: 1,
        };
        let filed = act(&Action::Dispatch(item), &looking, &|_, _| {});
        let listed = store.ok(&["content", "list", "--all", "--limit", "0", "--json"]);
        let pass = serde_json::from_str::<Vec<serde_json::Value>>(
            &listed[listed.find('[').expect("a list")..],
        )
        .expect("a json list")
        .into_iter()
        .find(|r| {
            r["title"]
                .as_str()
                .is_some_and(|t| t.starts_with("Steward pass:"))
        });
        if fixes {
            assert_eq!(filed, Ok("done".to_string()));
            let labels = pass.expect("a pass")["labels"].to_string();
            assert!(labels.contains("repo-contract-fix"), "{labels}");
        } else {
            let why = filed.expect_err("admitted");
            assert!(
                why.contains("demo does not meet the landing contract"),
                "{why}"
            );
            assert!(pass.is_none(), "{pass:?}");
        }
    }
}

const BRIEF: &str = "## Surfaces\n- Cards: served by `web/cards.rs`\n";

fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn commit(repo: &Path, path: &str, text: &str, message: &str) -> String {
    std::fs::create_dir_all(repo.join(path).parent().expect("a parent")).unwrap();
    std::fs::write(repo.join(path), text).unwrap();
    git(repo, &["add", "-A"]).unwrap();
    git(repo, &["commit", "-q", "-m", message]).unwrap();
    git(repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string()
}

/// A landing no fact recorded: the tip is read from git, whether the landing merged it or moved
/// the ref straight to it.
#[test_id(tj8zjpd)]
#[test]
fn a_selected_tip_that_landed_before_any_pass_is_measured_from_where_the_items_commits_begin() {
    for merged in [false, true] {
        let store = FilingStore::serving_enforcing_contract("steward-change-landed", &[]);
        let repo = store.dir().join("repo");
        git(&repo, &["init", "-q", "-b", "main"]).unwrap();
        let out = store.ok(&[
            "content",
            "create",
            "A change",
            "--silent",
            "-l",
            "repo:demo",
            "-d",
            "x",
        ]);
        let id = out.lines().last().expect("an id").trim().to_string();
        let base = commit(&repo, ".spira/product.md", BRIEF, "base");
        git(&repo, &["checkout", "-q", "-b", "work"]).unwrap();
        commit(&repo, "web/cards.rs", "one\n", &format!("{id}: one"));
        commit(&repo, "other.rs", "two\n", &format!("{id}: two"));
        let tip = commit(
            &repo,
            "third.rs",
            "3\n",
            &format!("{id}-sibling: not {id}x"),
        );
        git(&repo, &["checkout", "-q", "main"]).unwrap();
        if merged {
            commit(&repo, "unrelated", "x\n", "someone else's");
            git(&repo, &["merge", "-q", "--no-ff", "-m", "land", "work"]).unwrap();
        } else {
            git(&repo, &["merge", "-q", "--ff-only", "work"]).unwrap();
        }
        store.ok(&["create-bead", &id, "--repo", "demo", "--ready"]);

        let lc = LcClient::socket(store.socket());
        let at = repo.clone();
        let repo_of = move |_: &str| Ok(Some((at.clone(), "main".to_string())));
        let looking = Looking {
            lc: &lc,
            run: Path::new("."),
            repo_of: &repo_of,
            git: &git,
            allowed_secs: 600,
            now_secs: 1,
        };
        let asked = Asked {
            landed: vec![Row {
                bead_id: id.clone(),
                state: "LANDED".into(),
                tip: Some(tip.clone()),
                since: Some(1),
                express: true,
            }],
            ..Asked::default()
        };
        let snap: serde_json::Value =
            serde_json::from_str(&observe(&asked, &looking).expect("observed")).expect("json");
        let item = &snap["items"][0];
        assert_eq!(item["tip"], tip, "merged={merged}: {snap}");
        assert_eq!(item["base"], base, "merged={merged}: {snap}");
        assert_eq!(item["landed"], true, "{snap}");
    }
}

#[test_id(tisq3hg)]
#[test]
fn a_later_tip_that_landed_after_a_pass_on_an_earlier_one_is_still_owed_its_own() {
    let store = FilingStore::serving_enforcing_contract("steward-change-later-tip", &[]);
    let repo = store.dir().join("repo");
    git(&repo, &["init", "-q", "-b", "main"]).unwrap();
    let out = store.ok(&[
        "content",
        "create",
        "A change",
        "--silent",
        "-l",
        "repo:demo",
        "-d",
        "x",
    ]);
    let id = out.lines().last().expect("an id").trim().to_string();
    let base = commit(&repo, ".spira/product.md", BRIEF, "base");
    let first = commit(&repo, "web/cards.rs", "one\n", &format!("{id}: one"));
    let later = commit(&repo, "web/cards.rs", "two\n", &format!("{id}: two"));
    store.ok(&["create-bead", &id, "--repo", "demo", "--ready"]);
    store.ok(&[
        "fact",
        "add",
        &id,
        "--kind",
        "steward-pass",
        "--actor",
        "steward",
        "--cause",
        &format!("{first} sp-pass 1 {base}"),
    ]);

    let lc = LcClient::socket(store.socket());
    let at = repo.clone();
    let repo_of = move |_: &str| Ok(Some((at.clone(), "main".to_string())));
    let looking = Looking {
        lc: &lc,
        run: Path::new("."),
        repo_of: &repo_of,
        git: &git,
        allowed_secs: 600,
        now_secs: 1,
    };
    let asked = Asked {
        landed: vec![Row {
            bead_id: id.clone(),
            state: "LANDED".into(),
            tip: Some(later.clone()),
            since: Some(1),
            express: false,
        }],
        ..Asked::default()
    };
    let snap: serde_json::Value =
        serde_json::from_str(&observe(&asked, &looking).expect("observed")).expect("json");
    let item = &snap["items"][0];
    assert_eq!(item["tip"], later, "{snap}");
    assert_eq!(item["pass"], serde_json::Value::Null, "{snap}");
}
