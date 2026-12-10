//! `watch.runtime` through the scheduler's own call path: its row's registration, the engine
//! fetching the live beads it declares from a served `spira-lc` store under the task's name, the
//! observe answered by a double naming a Node line past its end of life, and the filing it asks for.

#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeMap;
use std::sync::Arc;

use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use tasks_watch::watch_runtime::{self, Bump, NodeTexts, Repo, Snapshot};
use testkit::lc_store::LcStore;

/// 2026-10-21T00:00:00Z in epoch milliseconds.
const TODAY_MS: u64 = 1_792_540_800_000;

/// One repository pinning Node 18 and an upstream whose table ended that line in 2025.
fn past_end_of_life() -> Snapshot {
    let repo = Repo {
        name: "web".into(),
        path: "r/web".into(),
        ref_: "main".into(),
        files: [(".nvmrc".to_string(), Some("18\n".to_string()))].into(),
        naming: BTreeMap::new(),
    };
    let node = NodeTexts {
        schedule: r#"{"v18":{"end":"2025-04-30"},"v22":{"end":"2027-04-30"}}"#.into(),
        index: r#"[{"version":"v22.11.0","lts":"Jod"}]"#.into(),
    };
    Snapshot {
        repos: vec![repo],
        rust: Err("rust table not served".into()),
        node: Ok(serde_json::to_string(&node).unwrap()),
        python: Err("python table not served".into()),
    }
}

#[test_id(tkz2n8c)]
#[test]
fn a_turn_over_a_node_line_past_its_end_of_life_asks_its_one_bump_and_the_store_records_the_read_under_the_task(
) {
    let store = LcStore::serving("watch-runtime-it");
    store.ok(&["create-bead", "sp-one", "--repo", "web", "--ready"]);
    let observed = serde_json::to_string(&past_end_of_life()).unwrap();
    let mut rig = TaskRig::new(
        1,
        watch_runtime::registration(Ok(watch_runtime::Config {
            run: "nowhere/run".into(),
        })),
    )
    .expect("the row boots")
    .with_facts(Arc::new(StoreFacts {
        lc_socket: store.socket().to_path_buf(),
        bound: FETCH_BOUND,
    }))
    .double(watch_runtime::OBSERVE, move |_| Ok(observed.clone()))
    .double(watch_runtime::FILE_BUMP, |_| Ok("sp-new\n".into()))
    .double(watch_runtime::METRICS, |_| Ok(String::new()))
    .double(watch_runtime::LOG, |_| Ok(String::new()));
    rig.advance(TODAY_MS).expect("the clock moves");
    let (_, stream, tick) = watch_runtime::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let bumps: Vec<Bump> = rig
        .requested()
        .iter()
        .filter(|q| q.name == watch_runtime::FILE_BUMP)
        .map(|q| serde_json::from_str(&q.input).expect("a bump's input is json"))
        .collect();
    assert_eq!(bumps.len(), 1, "{:?}", rig.requested());
    assert_eq!(
        (bumps[0].key.as_str(), bumps[0].repo.as_str()),
        ("web\tnode", "web")
    );
    assert!(
        bumps[0].title.starts_with("bump node 18 to 22"),
        "{}",
        bumps[0].title
    );
    let reads: BTreeMap<String, Vec<String>> =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    assert!(
        reads
            .get(watch_runtime::NAME)
            .is_some_and(|p| p.iter().any(|k| k.starts_with("lifecycle/"))),
        "{reads:?}"
    );
}
