//! `bead-sweep` through the scheduler's own call path: the row the scheduler runs (its stream, row
//! codec and wrapper, from `runtime_watchers::bead_sweep`), the engine fetching the lifecycle reads
//! the decider declares from a served `spira-lc` store under the task's name, and the live beads and
//! file reads answered by a double of the observe.

use std::sync::Arc;

use decider::{Decider, Values};
use deciders::bead_sweep as bs;
use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

const CONFIG: &[(&str, &str)] = &[
    ("SPIRA_RUNTIME_BEAD_SWEEP_SECS", "120"),
    ("SPIRA_ASK_LABEL", "asked"),
    ("SPIRA_HOME_REPO", "home"),
    ("SPIRA_BEAD_SWEEP_HOLD_MIN", "61"),
    ("SPIRA_BEAD_SWEEP_REWORK_MIN", "31"),
    ("SPIRA_BEAD_SWEEP_CERT_MIN", "31"),
    ("SPIRA_BEAD_SWEEP_WAIT_MIN", "31"),
    ("SPIRA_BEAD_SWEEP_BATCH_MIN", "21"),
    ("SPIRA_SCOPED_STOP_REVIEW_SECS", "3601"),
];

#[test_id(tn2ewn3)]
#[test]
fn a_live_bead_the_store_holds_no_lifecycle_row_for_is_sent_for_repair_and_the_store_records_the_reads_under_the_task(
) {
    let store = LcStore::serving("bead-sweep-it");
    store.ok(&["create-bead", "sp-rowed", "--repo", "spira", "--ready"]);
    let config =
        bs::Decide::configure(&Values::of(CONFIG.iter().copied())).expect("the config reads");
    let reg = runtime_watchers::bead_sweep::registration(config);
    let live = |id: &str, priority, title: &str| bs::Bead {
        id: id.into(),
        labels: vec!["repo:spira".into()],
        open: true,
        priority,
        title: title.into(),
        ..bs::Bead::default()
    };
    let files = bs::Files {
        content: vec![
            live("sp-rowed", 2, "has a row"),
            live("sp-rowless", 1, "has none"),
        ],
        ..bs::Files::default()
    };
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: FETCH_BOUND,
        }))
        .double(bs::OBSERVE, move |_| {
            serde_json::to_string(&files).map_err(|e| e.to_string())
        })
        .double(bs::REPAIR, |_| Err("the repair is not run here".into()))
        .double("watch.publish", |_| Ok(String::new()));
    let (_, stream, tick) = runtime_watchers::bead_sweep::boot();
    rig.tick(stream, tick).expect("the turn reads the store");
    rig.advance(0).expect("the observe is answered at once");
    let repairs: Vec<bs::Repair> = rig
        .requested()
        .iter()
        .filter(|q| q.name == bs::REPAIR)
        .map(|q| serde_json::from_str(&q.input).expect("a repair is json"))
        .collect();
    assert_eq!(repairs.len(), 1, "{:?}", rig.requested());
    let observes = rig
        .requested()
        .iter()
        .filter(|q| q.name == bs::OBSERVE)
        .count();
    assert_eq!(
        observes, 2,
        "the first answer carries the ids to read by id and asks again"
    );
    assert_eq!(repairs[0].ids, ["sp-rowless"]);
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    let under = read["bead-sweep"]
        .as_array()
        .unwrap_or_else(|| panic!("no read recorded under bead-sweep: {read}"));
    assert!(
        under.iter().any(|p| p == "lifecycle/"),
        "the lifecycle reads are the task's: {read}"
    );
}
