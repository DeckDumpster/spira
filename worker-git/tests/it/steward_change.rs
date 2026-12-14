//! The pass filing against a served content store whose `demo` repository fails its contract.

use std::path::Path;

use deciders::steward_change::Item;
use spira_store::lc_call::LcClient;
use testkit::filing_store::FilingStore;
use worker_git::steward_change::{act, Action, Looking};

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
            title: "A change".into(),
            priority: 1,
            ready_ms: 1_000,
            due_ms: 2_000,
            pass: None,
            judged: false,
            express: false,
            landed: true,
            read_after: true,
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
