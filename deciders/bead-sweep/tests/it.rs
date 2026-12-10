//! `bead-sweep` through the scheduler's own call path: the row the scheduler runs (its stream, row
//! codec and wrapper, from `runtime_watchers::bead_sweep`), the engine fetching the lifecycle reads
//! the decider declares from a served `spira-lc` store under the task's name, the live content beads
//! answered at the fact source in the JSON `content list` prints, and the file reads answered by a
//! double of the observe.

use std::sync::{Arc, Mutex};

use decider::{Ask, Decider, Facts, Values};
use deciders::bead_sweep as bs;
use runtime::facts::FactSource;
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

/// The served store answers every declared read but the content beads, which are answered here as
/// `content list` prints them; each task a fetch was made under is kept.
struct WithContent {
    store: StoreFacts,
    printed: String,
    fetched_under: Mutex<Vec<String>>,
}

impl FactSource for WithContent {
    fn fetch(&self, task: &str, asks: &[Ask]) -> Result<Facts, String> {
        let is_content = |a: &&Ask| matches!(a, Ask::Read { fact, .. } if fact == bs::CONTENT);
        if asks.iter().any(|a| is_content(&a)) {
            self.fetched_under.lock().unwrap().push(task.to_string());
        }
        let rest: Vec<Ask> = asks.iter().filter(|a| !is_content(a)).cloned().collect();
        let mut facts = self.store.fetch(task, &rest)?;
        facts
            .reads
            .insert(bs::CONTENT.to_string(), self.printed.clone());
        Ok(facts)
    }
}

#[test_id(tn2ewn3)]
#[test]
fn an_open_bead_with_no_lifecycle_row_is_sent_for_repair_and_a_blocked_one_is_not_and_the_store_records_the_reads_under_the_task(
) {
    let store = LcStore::serving("bead-sweep-it");
    store.ok(&["create-bead", "sp-rowed", "--repo", "spira", "--ready"]);
    let config =
        bs::Decide::configure(&Values::of(CONFIG.iter().copied())).expect("the config reads");
    let reg = runtime_watchers::bead_sweep::registration(config);
    let printed = serde_json::json!([
        {"id": "sp-rowed", "status": "open", "labels": ["repo:spira"], "priority": 2, "title": "has a row"},
        {"id": "sp-rowless", "status": "open", "labels": ["repo:spira"], "priority": 1, "title": "has none"},
        {"id": "sp-blocked", "status": "blocked", "labels": ["repo:spira"], "priority": 1, "title": "blocked, no row"},
    ])
    .to_string();
    let facts = Arc::new(WithContent {
        store: StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: FETCH_BOUND,
        },
        printed,
        fetched_under: Mutex::default(),
    });
    let files = serde_json::to_string(&bs::Files::default()).expect("files are json");
    assert!(!files.contains("content"), "the observe answers no content beads: {files}");
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(facts.clone())
        .double(bs::OBSERVE, move |_| Ok(files.clone()))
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
    let under = facts.fetched_under.lock().unwrap();
    assert!(
        !under.is_empty() && under.iter().all(|t| t == "bead-sweep"),
        "{under:?}"
    );
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    let recorded = read["bead-sweep"]
        .as_array()
        .unwrap_or_else(|| panic!("no read recorded under bead-sweep: {read}"));
    assert!(
        recorded.iter().any(|p| p == "lifecycle/"),
        "the lifecycle reads are the task's: {read}"
    );
}
