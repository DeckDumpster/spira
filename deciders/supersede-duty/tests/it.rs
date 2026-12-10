//! `supersede-duty` through the scheduler's own call path: the row composed from its declaration,
//! the engine fetching the manual holds and the successors' states from a served `spira-lc`
//! store, and the writes it answers with run on that store.

use std::sync::Arc;

use runtime::event::EventKind;
use runtime::taskrig::TaskRig;
use runtime_host::facts::StoreFacts;
use testkit::lc_store::LcStore;

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");

fn rig(store: &LcStore) -> (TaskRig, &'static str, EventKind) {
    let (declared, reg) = registration::<deciders::supersede_duty::Decide>(
        DECLARATION,
        &[("SPIRA_RUNTIME_SUPERSEDE_DUTY_SECS", "90")],
    );
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let socket = store.socket().to_path_buf();
    let rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: socket.clone(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double("store.call", move |input| {
            let v: serde_json::Value = serde_json::from_str(input).map_err(|e| e.to_string())?;
            let argv: Vec<&str> = v["argv"]
                .as_array()
                .ok_or("no argv")?
                .iter()
                .filter_map(|a| a.as_str())
                .collect();
            task_kernel::world::lc_call(&socket, &argv).map_err(|e| e.to_string())
        })
        .double("watch.publish", |_| Ok(String::new()));
    (rig, stream, tick)
}

fn event(store: &LcStore, id: &str, expect: &str, version: &str, kind: &str) {
    store.ok(&[
        "event",
        "bead",
        id,
        "--expect",
        expect,
        "--version",
        version,
        "--actor",
        "t",
        "--kind",
        kind,
    ]);
}

fn held_for(store: &LcStore, id: &str, successor: &str) {
    store.ok(&["create-bead", id, "--repo", "spira", "--ready"]);
    let hold = format!(
        r#"{{"Hold":{{"kind":"Manual","cause":"supersede-request","detail":"{successor}"}}}}"#
    );
    event(store, id, "READY", "0", &hold);
}

#[test_id(t3r1nx8)]
#[test]
fn an_item_whose_successor_has_not_landed_is_unheld_and_the_store_records_the_reads_under_the_task()
{
    let store = LcStore::serving("supersede-duty-it");
    store.ok(&["create-bead", "sp-new", "--repo", "spira", "--ready"]);
    held_for(&store, "sp-old", "sp-new");
    let (mut rig, stream, tick) = rig(&store);
    rig.tick(stream, tick).expect("the tick runs");
    rig.advance(0)
        .expect("the successor's state is read at once");
    let writes: Vec<String> = rig
        .requested()
        .iter()
        .filter(|q| q.name == "store.call")
        .map(|q| q.input.clone())
        .collect();
    assert!(
        writes[0].contains(r#"["unhold","sp-old","manual","supersede-duty"]"#),
        "{writes:?}"
    );
    let holds = store.ok(&["holds", "sp-old"]);
    assert!(!holds.contains("manual"), "{holds}");
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    let prefixes: Vec<&str> = read["supersede-duty"]
        .as_array()
        .unwrap_or_else(|| panic!("no read recorded under supersede-duty: {read}"))
        .iter()
        .filter_map(|p| p.as_str())
        .collect();
    assert!(prefixes.contains(&"lifecycle/"), "{read}");
}
