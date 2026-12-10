//! `watch.throughput` through the scheduler's own call path: its registration with pinned bounds, the
//! engine fetching the live rows, the idle prerequisites' rows and the day's rounds from a served
//! `spira-lc` store under the task's name, and the observe answered by a double for what lies outside
//! the store.

#[macro_use]
extern crate spira_test_id;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use runtime::taskrig::TaskRig;
use runtime_host::facts::StoreFacts;
use tasks_alert::watch_throughput as t;
use testkit::lc_store::LcStore;

const TIP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn pinned() -> BTreeMap<String, String> {
    t::KEYS
        .iter()
        .map(|k| {
            let v = if *k == "SPIRA_THROUGHPUT_STALL_SECS" {
                "600"
            } else {
                "60"
            };
            (k.to_string(), v.to_string())
        })
        .collect()
}

fn event(store: &LcStore, id: &str, expect: &str, version: u32, kind: &str) {
    store.ok(&[
        "event",
        "bead",
        id,
        "--expect",
        expect,
        "--version",
        &version.to_string(),
        "--actor",
        "t",
        "--kind",
        kind,
    ]);
}

/// `sp-a` claimed and submitted at `TIP` in the repo `spira`, behind `sp-dep`, which no live row holds.
fn submitted_behind_an_idle_prerequisite(store: &LcStore) {
    let claim = r#"{"Claim":{"holder":"dwarf-1","lease_until":4102444800,"persona":"builder"}}"#;
    store.ok(&["create-bead", "sp-dep", "--repo", "spira", "--ready"]);
    store.ok(&["create-bead", "sp-a", "--repo", "spira", "--ready"]);
    event(store, "sp-a", "READY", 0, claim);
    event(
        store,
        "sp-a",
        "WORKING",
        1,
        &format!(r#"{{"Submit":{{"tip":"{TIP}"}}}}"#),
    );
    let judged = r#"{"computed_at":"2026-12-10T00:00:00Z","entries":[{"id":"sp-a","claimable":false,"blocked_by":["sp-dep"]}]}"#;
    store.ok(&["publish-readiness", "--json", judged]);
}

#[test_id(tscekx1)]
#[test]
fn the_live_rows_the_prerequisite_rows_and_the_days_rounds_are_read_from_the_store_under_the_task()
{
    let store = LcStore::serving("throughput-it");
    submitted_behind_an_idle_prerequisite(&store);
    let observe = tasks_alert::watch_throughput::Snapshot {
        readable: true,
        landings: vec![t::RepoLanding {
            repo: "spira".into(),
            ..Default::default()
        }],
        released: BTreeMap::from([("sp-a".to_string(), None)]),
        ..Default::default()
    };
    let body = serde_json::to_string(&observe).expect("a snapshot");
    let mut rig = TaskRig::new(1, t::registration(&pinned()))
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(t::OBSERVE, move |_| Ok(body.clone()))
        .double(t::FILE, |_| Ok("filed".into()))
        .double(decider::PUBLISH, |_| Ok("published".into()));
    let (_, stream, tick) = t::boot();
    rig.tick(stream, tick).expect("the tick runs");
    rig.advance(0).expect("the observe is answered at once");
    let reads: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    let read: BTreeSet<&str> = reads[t::NAME]
        .as_array()
        .unwrap_or_else(|| panic!("no read recorded under {}: {reads}", t::NAME))
        .iter()
        .filter_map(|p| p.as_str())
        .collect();
    let observes = rig
        .requested()
        .iter()
        .filter(|q| q.name == t::OBSERVE)
        .count();
    assert_eq!(
        observes, 2,
        "the live rows name an idle prerequisite, so the observe is asked again once its row is read by id: {:?}",
        rig.requested()
    );
    for prefix in ["lifecycle/", "batches/"] {
        assert!(
            read.contains(prefix),
            "{prefix} is read under the task: {read:?}"
        );
    }
    let declared = t::READS.declared();
    assert!(read.iter().all(|p| declared.contains(p)), "{read:?}");
}
