//! `duties` through the scheduler's own call path: its row as the host composes it, the engine
//! fetching the open duties, the rounds and the item states it declares from a served `spira-lc`
//! store holding one duty whose release is active, and the disk's release look answered by a double.

#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeMap;
use std::sync::Arc;

use runtime::taskrig::TaskRig;
use runtime_host::facts::StoreFacts;
use tasks_intake::duties as d;
use testkit::lc_store::LcStore;

fn pinned() -> BTreeMap<String, String> {
    d::KEYS
        .iter()
        .map(|k| (k.to_string(), "releases-pinned".to_string()))
        .collect()
}

#[test_id(tj3bq7m)]
#[test]
fn a_duty_whose_release_is_active_is_marked_due_and_the_store_records_the_reads_under_the_task() {
    let store = LcStore::serving("duties-it");
    let made: serde_json::Value = serde_json::from_str(&store.ok(&[
        "create-duty",
        "--owner",
        "owner-x",
        "--text",
        "tell me",
        "--deadline",
        "1",
        "--when",
        "release-active=r1",
    ]))
    .expect("create-duty answers the duty");
    let key = format!(
        "duties/{}/due/{}",
        made["duty_id"].as_str().unwrap(),
        made["version"]
    );
    let mut rig = TaskRig::new(1, d::registration(&pinned()))
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(d::RELEASE, |_| {
            Ok(r#"{"active":{"name":"r1","commit":"abc"}}"#.into())
        });
    let (_, stream, tick) = d::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let asked: Vec<String> = rig.requested().iter().map(|q| q.name.clone()).collect();
    assert!(
        asked.contains(&d::MARK_DUE.to_string()),
        "no mark-due asked: {asked:?}"
    );
    let due = rig
        .requested()
        .iter()
        .find(|q| q.name == d::MARK_DUE)
        .expect("mark-due")
        .clone();
    assert_eq!(due.key, key);
    let release = rig
        .requested()
        .iter()
        .find(|q| q.name == d::RELEASE)
        .expect("release")
        .clone();
    let ask: d::ReleaseAsk = serde_json::from_str(&release.input).expect("the ask is json");
    assert_eq!(ask.releases, "releases-pinned");
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    let recorded = read[d::NAME].to_string();
    for prefix in ["lifecycle/", "batches/"] {
        assert!(
            recorded.contains(prefix),
            "no read under {prefix} recorded for {}: {read}",
            d::NAME
        );
    }
}
