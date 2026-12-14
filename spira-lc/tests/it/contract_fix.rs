//! `work done` on a Skuld request, against a served store whose `demo` repository has a product
//! brief and fails its landing contract: the passes it files go through `bead.sh`'s guard.

use std::process::Command;

use testkit::filing_store::FilingStore;

const BRIEF: &str = "## Purpose\nA tool.\n## Surfaces\n- a: `src/a.rs`\n## Conventions\n- r: example: `src/a.rs`; code: `src/a.rs`\n## How to run it\nrun\n## Rulings\n- 2026-12-05: \"approved\"\n## Known departures\nnone\n";
const DRAFT: &str = "### Draft: One\n\n## Build\nthe thing\nDepends: none";

fn demo(tag: &str) -> FilingStore {
    let store = FilingStore::serving_enforcing_contract(
        tag,
        &[
            (
                "SPIRA_RUNES",
                r#"["builder","skuld","steward","source-check"]"#,
            ),
            ("SPIRA_SKULD_LABEL", "skuld"),
        ],
    );
    testkit::write_exe(
        store.dir().join("release/bin/repo-contract"),
        "#!/bin/sh\necho 'not met submit-checks: none declared'\nexit 1\n",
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

fn create(store: &FilingStore, title: &str, labels: &str) -> String {
    let out = store.ok(&[
        "content", "create", title, "--silent", "-l", labels, "-d", "x",
    ]);
    out.lines().last().expect("an id").trim().to_string()
}

fn titles(store: &FilingStore, prefix: &str) -> Vec<String> {
    let out = store.ok(&["content", "list", "--all", "--limit", "0", "--json"]);
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(&out[out.find('[').expect("a list")..]).expect("a json list");
    rows.iter()
        .filter(|r| r["title"].as_str().is_some_and(|t| t.starts_with(prefix)))
        .map(|r| r["labels"].to_string())
        .collect()
}

/// `follow_up`: draft One is already an express item waiting on the request, so `work done` files
/// the source-check pass over it. The unfiled draft Two owes a steward pass, which is what has
/// `work done` run where it may start `bead.sh`.
fn done_files_its_pass_as_a_contract_fix(follow_up: bool, pass: &str) {
    for fix in [true, false] {
        let tag = format!("contract-fix-done-{follow_up}-{fix}");
        let store = demo(&tag);
        let extra = if fix { ",repo-contract-fix" } else { "" };
        let request = create(&store, "Plan the work", &format!("repo:demo,skuld{extra}"));
        store.ok(&["create-bead", &request, "--repo", "demo", "--ready"]);
        let drafts = match follow_up {
            true => format!("{DRAFT}\n\n### Draft: Two\n\n## Build\nanother\nDepends: none"),
            false => DRAFT.to_string(),
        };
        store.ok(&["work", &request, "note", &drafts, "--writer", "session"]);
        if follow_up {
            let item = create(&store, "One", "plan,repo:demo");
            store.ok(&["create-bead", &item, "--repo", "demo", "--ready"]);
            store.ok(&["express", &item]);
            store.ok(&["content", "dep", "add", &item, &request, "--type", "blocks"]);
        }
        let done = store
            .command(&testkit::bin_exe("spira-lc"))
            .args([
                "work",
                &request,
                "done",
                "--delivers",
                "the drafts",
                "--actor",
                "skuld",
            ])
            .output()
            .expect("spira-lc runs");
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&done.stdout),
            String::from_utf8_lossy(&done.stderr)
        );
        let filed = titles(&store, pass);
        if fix {
            assert_eq!(filed.len(), 1, "{filed:?}\n{said}");
            assert!(filed[0].contains("repo-contract-fix"), "{filed:?}");
        } else {
            assert!(
                said.contains("demo does not meet the landing contract"),
                "{said}"
            );
            assert!(filed.is_empty(), "{filed:?}");
        }
    }
}

#[test_id(t1skzdo)]
#[test]
fn the_steward_pass_of_a_contract_fix_request_is_admitted_and_no_other_is() {
    done_files_its_pass_as_a_contract_fix(false, "Steward pass:");
}

#[test_id(tmsffvz)]
#[test]
fn the_source_check_pass_over_a_contract_fix_follow_up_is_admitted_and_no_other_is() {
    done_files_its_pass_as_a_contract_fix(true, "Source-check pass:");
}
