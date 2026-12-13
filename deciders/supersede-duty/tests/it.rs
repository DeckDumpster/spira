//! `supersede-duty` through the scheduler's own call path: the row composed from its declaration,
//! the engine fetching the manual holds and the successors' states from a served `spira-lc`
//! store under the task's name, and the store calls it answers with.

use std::sync::Arc;

use decider::{Ask, Facts};
use runtime::event::EventKind;
use runtime::facts::FactSource;
use runtime::taskrig::TaskRig;
use runtime_host::facts::{store_call, StoreFacts, FETCH_BOUND, STORE_CALL};
use testkit::lc_store::LcStore;

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");

/// The store's facts, with the successors' states read as `states` says.
struct Successors {
    store: StoreFacts,
    states: Option<serde_json::Value>,
}

impl FactSource for Successors {
    fn fetch(&self, task: &str, asks: &[Ask]) -> Result<Facts, String> {
        let mut facts = self.store.fetch(task, asks)?;
        if let Some(states) = &self.states {
            facts.reads.insert("states".into(), states.to_string());
        }
        Ok(facts)
    }
}

fn argv(input: &str) -> Vec<String> {
    let v: serde_json::Value = serde_json::from_str(input).expect("a store call is json");
    v["argv"]
        .as_array()
        .expect("a store call names its argv")
        .iter()
        .filter_map(|a| a.as_str().map(str::to_string))
        .collect()
}

/// The row over `store`. A store call runs on the store unless the successors' states are
/// handed over, when it is answered as done: what a write does to the store is spira-lc's.
fn rig(store: &LcStore, states: Option<serde_json::Value>) -> (TaskRig, &'static str, EventKind) {
    let (declared, reg) = registration::<deciders::supersede_duty::Decide>(
        DECLARATION,
        &[("SPIRA_RUNTIME_SUPERSEDE_DUTY_SECS", "90")],
    );
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let socket = store.socket().to_path_buf();
    let runs_on_store = states.is_none();
    let rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(Successors {
            store: StoreFacts {
                lc_socket: socket.clone(),
                bound: FETCH_BOUND,
            },
            states,
        }))
        .double(STORE_CALL, move |input| {
            if !runs_on_store {
                return Ok(String::new());
            }
            store_call(&socket, FETCH_BOUND, input)
        })
        .double("watch.publish", |_| Ok(String::new()));
    (rig, stream, tick)
}

fn held_for(store: &LcStore, id: &str, successor: &str) {
    store.ok(&["create-bead", id, "--repo", "spira", "--ready"]);
    let hold = format!(
        r#"{{"Hold":{{"kind":"Manual","cause":"supersede-request","detail":"{successor}"}}}}"#
    );
    store.ok(&[
        "event",
        "bead",
        id,
        "--expect",
        "READY",
        "--version",
        "0",
        "--actor",
        "t",
        "--kind",
        &hold,
    ]);
}

fn store_calls(rig: &TaskRig) -> Vec<Vec<String>> {
    rig.requested()
        .iter()
        .filter(|q| q.name == STORE_CALL)
        .map(|q| argv(&q.input))
        .collect()
}

fn read_under_the_task(store: &LcStore) -> Vec<String> {
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    read["supersede-duty"]
        .as_array()
        .unwrap_or_else(|| panic!("no read recorded under supersede-duty: {read}"))
        .iter()
        .filter_map(|p| p.as_str().map(str::to_string))
        .collect()
}

#[test_id(t1wysj4)]
#[test]
fn an_item_held_manual_whose_successor_landed_is_superseded_through_store_call_and_the_read_is_the_tasks(
) {
    let store = LcStore::serving("supersede-duty-landed");
    store.ok(&["create-bead", "sp-new", "--repo", "spira", "--ready"]);
    held_for(&store, "sp-old", "sp-new");
    let landed = serde_json::json!([{"bead_id": "sp-new", "state": "LANDED"}]);
    let (mut rig, stream, tick) = rig(&store, Some(landed));
    rig.tick(stream, tick).expect("the tick runs");
    rig.advance(0)
        .expect("the successor's state is read at once");
    let note = "supersede-request confirmed: sp-new is LANDED. Superseded by sp-new.";
    assert_eq!(
        store_calls(&rig),
        [
            vec!["supersede", "sp-old", "sp-new", "supersede-duty"],
            vec!["bd-supersede", "sp-old", "sp-new"],
            vec!["bd-note", "sp-old", note, "--writer", "supersede-duty"],
        ]
    );
    assert!(
        read_under_the_task(&store).contains(&"lifecycle/".to_string()),
        "the manual holds are read under supersede-duty"
    );
}

#[test_id(t3r1nx8)]
#[test]
fn an_item_whose_successor_has_not_landed_is_unheld_and_the_store_records_the_reads_under_the_task()
{
    let store = LcStore::serving("supersede-duty-unheld");
    store.ok(&["create-bead", "sp-new", "--repo", "spira", "--ready"]);
    held_for(&store, "sp-old", "sp-new");
    let (mut rig, stream, tick) = rig(&store, None);
    rig.tick(stream, tick).expect("the tick runs");
    rig.advance(0)
        .expect("the successor's state is read at once");
    assert_eq!(
        store_calls(&rig)[0],
        ["unhold", "sp-old", "manual", "supersede-duty"]
    );
    let holds = store.ok(&["holds", "sp-old"]);
    assert!(!holds.contains("manual"), "{holds}");
    assert!(read_under_the_task(&store).contains(&"lifecycle/".to_string()));
}

#[test_id(tb1u41p)]
#[test]
fn an_item_holding_an_ask_is_sent_no_supersede_until_the_ask_is_answered() {
    let store = LcStore::serving("supersede-duty-asked");
    store.ok(&["create-bead", "sp-new", "--repo", "spira", "--ready"]);
    held_for(&store, "sp-old", "sp-new");
    store.ok(&[
        "event",
        "bead",
        "sp-old",
        "--expect",
        "READY",
        "--version",
        "1",
        "--actor",
        "t",
        "--kind",
        r#"{"Hold":{"kind":"Ask","cause":"operator-question","detail":"which successor?"}}"#,
    ]);
    let landed = serde_json::json!([{"bead_id": "sp-new", "state": "LANDED"}]);
    let (mut rig, stream, tick) = rig(&store, Some(landed));
    rig.tick(stream, tick.clone()).expect("the tick runs");
    rig.advance(0)
        .expect("the successor's state is read at once");
    assert!(store_calls(&rig).is_empty(), "{:?}", store_calls(&rig));

    store.ok(&[
        "event",
        "bead",
        "sp-old",
        "--expect",
        "READY",
        "--version",
        "2",
        "--actor",
        "t",
        "--kind",
        r#"{"Reply":{"message_id":"m1"}}"#,
    ]);
    rig.advance(90_000).expect("the next interval runs");
    rig.tick(stream, tick).expect("the tick runs");
    assert_eq!(
        store_calls(&rig)[0],
        ["supersede", "sp-old", "sp-new", "supersede-duty"]
    );
}
