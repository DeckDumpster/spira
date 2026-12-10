//! `sentinel-call` through the scheduler's own call path: its row as the host composes it, the
//! engine fetching the claim view it declares from a served `spira-lc` store, and the reads
//! outside the store answered by a double of the observe.

#[macro_use]
extern crate spira_test_id;

use std::sync::Arc;

use runtime::taskrig::TaskRig;
use runtime_host::facts::StoreFacts;
use tasks_sentinel::sentinel_call as sc;
use testkit::lc_store::LcStore;

/// A running world with room for one builder, whose ready count is the READY rows of the claim
/// view the decider handed over.
fn running_world_with_room(input: &str) -> Result<String, String> {
    let asked: sc::ObserveIn = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let view: serde_json::Value = serde_json::from_str(
        asked
            .claimable
            .as_deref()
            .ok_or("no claim view was handed over")?,
    )
    .map_err(|e| e.to_string())?;
    let ready = view["beads"]
        .as_array()
        .ok_or("the claim view holds no beads")?
        .iter()
        .filter(|b| b["row"]["state"] == "READY")
        .count();
    let snap = sc::Snapshot {
        roster: vec!["builder".into()],
        ready_by_rune: [("builder".to_string(), Some(ready as u32))].into(),
        urgent: Some(vec![]),
        express_ready: Some(0),
        max_live: Some(4),
        max_dwarves: Some(4),
        ..sc::Snapshot::default()
    };
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

#[test_id(t6756r6)]
#[test]
fn a_turn_over_a_store_holding_one_ready_item_starts_its_runes_dwarf_and_the_store_records_the_read_under_the_task(
) {
    let store = LcStore::serving("sentinel-call-it");
    store.ok(&["create-bead", "sp-one", "--repo", "spira", "--ready"]);
    let pinned = sc::KEYS
        .iter()
        .map(|k| (k.to_string(), String::new()))
        .collect();
    let mut rig = TaskRig::new(1, sc::registration(pinned))
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(sc::OBSERVE, running_world_with_room)
        .double(sc::UNIT_START, |_| Ok("started".into()))
        .double(sc::METRIC, |_| Ok("pushed".into()));
    let (_, stream, tick) = sc::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let starts: Vec<sc::Start> = rig
        .requested()
        .iter()
        .filter(|q| q.name == sc::UNIT_START)
        .map(|q| serde_json::from_str(&q.input).expect("a start input is json"))
        .collect();
    assert_eq!(
        starts.iter().map(|s| s.rune.as_str()).collect::<Vec<_>>(),
        ["builder"],
        "{:?}",
        rig.requested()
    );
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    assert!(
        read.get(sc::NAME).is_some(),
        "no read recorded under {}: {read}",
        sc::NAME
    );
}
