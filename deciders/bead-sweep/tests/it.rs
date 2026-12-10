//! `bead-sweep` through the scheduler's own call path: the decider composed as the scheduler
//! composes one, the engine fetching the lifecycle reads it declares from a served `spira-lc`
//! store under the task's name, and its file reads answered by a double of the observe.

use std::sync::Arc;

use decider::{Ask, Facts};
use deciders::bead_sweep as bs;
use runtime::facts::FactSource;
use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::registration;

const DECLARATION: &str = "name = \"bead-sweep\"\nmode = \"act\"\n\
effects = [\"bead-sweep.observe\", \"bead-sweep.repair\", \"watch.publish\"]\n\
keys = [\"SPIRA_RUNTIME_BEAD_SWEEP_SECS\", \"SPIRA_ASK_LABEL\", \"SPIRA_HOME_REPO\", \
\"SPIRA_BEAD_SWEEP_HOLD_MIN\", \"SPIRA_BEAD_SWEEP_REWORK_MIN\", \"SPIRA_BEAD_SWEEP_CERT_MIN\", \
\"SPIRA_BEAD_SWEEP_WAIT_MIN\", \"SPIRA_BEAD_SWEEP_BATCH_MIN\", \"SPIRA_SCOPED_STOP_REVIEW_SECS\"]\n";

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

/// The store's facts, its content read answered with the live beads `beads`: the served fixture
/// holds the lifecycle plane and no content store.
struct Content {
    store: StoreFacts,
    beads: serde_json::Value,
}

impl FactSource for Content {
    fn fetch(&self, task: &str, asks: &[Ask]) -> Result<Facts, String> {
        let lifecycle: Vec<Ask> = asks
            .iter()
            .filter(|a| !matches!(a, Ask::Read { fact, .. } if fact == bs::CONTENT))
            .cloned()
            .collect();
        assert!(lifecycle.len() < asks.len(), "the decider reads the content");
        let mut facts = self.store.fetch(task, &lifecycle)?;
        facts
            .reads
            .insert(bs::CONTENT.into(), self.beads.to_string());
        Ok(facts)
    }
}

#[test_id(tn2ewn3)]
#[test]
fn a_live_bead_the_store_holds_no_lifecycle_row_for_is_sent_for_repair_and_the_store_records_the_reads_under_the_task(
) {
    let store = LcStore::serving("bead-sweep-it");
    store.ok(&["create-bead", "sp-rowed", "--repo", "spira", "--ready"]);
    let (declared, reg) = registration::<bs::Decide>(DECLARATION, CONFIG);
    let beads = serde_json::json!([
        {"id": "sp-rowed", "labels": ["repo:spira"], "status": "open", "priority": 2, "title": "has a row"},
        {"id": "sp-rowless", "labels": ["repo:spira"], "status": "open", "priority": 1, "title": "has none"},
    ]);
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(Content {
            store: StoreFacts {
                lc_socket: store.socket().to_path_buf(),
                bound: FETCH_BOUND,
            },
            beads,
        }))
        .double(bs::OBSERVE, |_| {
            serde_json::to_string(&bs::Files::default()).map_err(|e| e.to_string())
        })
        .double(bs::REPAIR, |_| Err("the repair is not run here".into()))
        .double("watch.publish", |_| Ok(String::new()));
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    rig.tick(stream, tick).expect("the turn reads the store");
    rig.advance(0).expect("the observe is answered at once");
    let repairs: Vec<bs::Repair> = rig
        .requested()
        .iter()
        .filter(|q| q.name == bs::REPAIR)
        .map(|q| serde_json::from_str(&q.input).expect("a repair is json"))
        .collect();
    assert_eq!(repairs.len(), 1, "{:?}", rig.requested());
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
