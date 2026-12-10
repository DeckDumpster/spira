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
/// view the decider handed over; the re-check reads the same world.
fn running_world_with_room(input: &str) -> Result<String, String> {
    let asked: sc::ObserveIn = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let mut snap = sc::Snapshot {
        roster: vec!["builder".into()],
        runes: [("builder".to_string(), sc::RuneCfg::default())].into(),
        urgent: Some(vec![]),
        express_ready: Some(0),
        max_live: Some(4),
        max_dwarves: Some(4),
        ..sc::Snapshot::default()
    };
    if asked.recheck.is_some() {
        return serde_json::to_string(&snap).map_err(|e| e.to_string());
    }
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
    snap.ready_by_rune = [("builder".to_string(), Some(ready as u32))].into();
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

fn pinned() -> std::collections::BTreeMap<String, String> {
    sc::KEYS
        .iter()
        .map(|k| (k.to_string(), String::new()))
        .collect()
}

#[test_id(t6756r6)]
#[test]
fn a_turn_over_a_store_holding_one_ready_item_starts_its_runes_dwarf_and_the_store_records_the_read_under_the_task(
) {
    let store = LcStore::serving("sentinel-call-it");
    store.ok(&["create-bead", "sp-one", "--repo", "spira", "--ready"]);
    let mut rig = TaskRig::new(1, sc::registration(pinned()))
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

#[test_id(tmpbbq7)]
#[test]
fn a_paused_account_is_noted_only_in_memory_and_looked_at_again_when_the_pause_ends_under_the_sweep(
) {
    const PAUSE_MS: u64 = 600_000;
    let periodless = runtime::event::Wake {
        min_gap_ms: sc::CADENCE_MS,
        ..Default::default()
    };
    let rig =
        TaskRig::new(1, sc::registration(pinned()).with_wake(periodless)).expect("the row boots");
    let ends_s = (rig.now() + PAUSE_MS) / 1000;
    let mut rig = rig.with_sweep().double(sc::OBSERVE, move |_| {
        let snap = sc::Snapshot {
            capacity: sc::Capacity::Paused,
            capacity_ends_s: Some(ends_s as i64),
            roster: vec!["builder".into()],
            ready_by_rune: [("builder".to_string(), Some(1))].into(),
            urgent: Some(vec![]),
            express_ready: Some(0),
            ..sc::Snapshot::default()
        };
        serde_json::to_string(&snap).map_err(|e| e.to_string())
    });
    let (_, stream, tick) = sc::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let observes = |rig: &TaskRig| {
        rig.requested()
            .iter()
            .filter(|q| q.name == sc::OBSERVE)
            .count()
    };
    assert_eq!(observes(&rig), 1);
    assert!(
        rig.journaled().iter().all(|e| e.kind.tag != sc::REFUSED),
        "the refusal is journaled"
    );
    rig.advance(PAUSE_MS - 30_000).expect("the clock runs");
    assert_eq!(observes(&rig), 1, "looked again before the pause ended");
    rig.advance(60_000).expect("the clock runs");
    assert_eq!(
        observes(&rig),
        2,
        "not looked at again when the pause ended"
    );
    assert!(rig.requested().iter().all(|q| q.name != sc::UNIT_START));
}

#[test_id(tc6fjub)]
#[test]
fn a_call_wanted_heard_from_another_tasks_stream_is_observed_and_its_answers_reach_the_carry_it_left(
) {
    let mut rig = TaskRig::new(1, sc::registration(pinned()))
        .expect("the row boots")
        .double(sc::OBSERVE, |_| {
            let snap = sc::Snapshot {
                roster: vec!["builder".into()],
                runes: [("builder".to_string(), sc::RuneCfg::default())].into(),
                ready_by_rune: [("builder".to_string(), Some(1))].into(),
                urgent: Some(vec![]),
                express_ready: Some(0),
                max_live: Some(4),
                max_dwarves: Some(4),
                ..sc::Snapshot::default()
            };
            serde_json::to_string(&snap).map_err(|e| e.to_string())
        })
        .double(sc::UNIT_START, |_| Ok("started".into()))
        .double(sc::METRIC, |_| Ok("pushed".into()));
    rig.deliver(
        "task.sentinel-pass",
        runtime::event::EventKind::new(sc::CALL_WANTED, ""),
    )
    .expect("the call.wanted lands");
    let asked: Vec<&str> = rig.requested().iter().map(|q| q.name.as_str()).collect();
    assert_eq!(
        asked,
        [sc::OBSERVE, sc::OBSERVE, sc::UNIT_START, sc::METRIC],
        "the pass's observe, its re-check, the start and its count: {:?}",
        rig.requested()
    );
}
