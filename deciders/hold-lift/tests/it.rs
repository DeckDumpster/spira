//! `hold-lift` through the scheduler's own call path: the row composed from its declaration, the
//! engine reading the live waits and each held bead's history from a served `spira-lc` store, and
//! the `unhold` it requests run on that store.

use std::sync::Arc;

use runtime::event::EventKind;
use runtime::taskrig::TaskRig;
use runtime_host::facts::{store_call, StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");

fn rig(store: &LcStore) -> (TaskRig, &'static str, EventKind) {
    let (declared, reg) = registration::<deciders::hold_lift::Decide>(
        DECLARATION,
        &[
            ("SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS", "60"),
            ("SPIRA_RECONCILER_INEFFECTUAL_HANDOFF", "3"),
            ("SPIRA_RECONCILER_GRACE_SECS", "600"),
            ("SPIRA_INCIDENT_PRIORITY", "3"),
            ("SPIRA_INCIDENT_LABEL", "incident"),
            ("SPIRA_SCOPE_LABEL", "spira-test"),
            ("SPIRA_NO_PROGRESS_BREAKER_CLAIMS", "3"),
            ("SPIRA_NO_PROGRESS_BREAKER_WINDOW_MINUTES", "30"),
        ],
    );
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let socket = store.socket().to_path_buf();
    let facts = StoreFacts {
        lc_socket: socket.clone(),
        bound: FETCH_BOUND,
    };
    let rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(facts))
        .double("store.call", move |input| store_call(&socket, FETCH_BOUND, input));
    (rig, stream, tick)
}

fn waiting(store: &LcStore, id: &str, until: u64) {
    store.ok(&["create-bead", id, "--repo", "spira", "--ready"]);
    store.ok(&["hold", id, "wait", &format!("snooze-until:{until}"), "operator"]);
}

fn live_waits(store: &LcStore) -> Vec<String> {
    let listed: Vec<serde_json::Value> =
        serde_json::from_str(&store.ok(&["list", "--hold", "wait", "--live"]))
            .expect("the list is json");
    listed
        .iter()
        .filter_map(|r| r["bead_id"].as_str().map(str::to_string))
        .collect()
}

fn sweep(rig: &mut TaskRig, stream: &'static str, tick: EventKind) {
    rig.tick(stream, tick).expect("the tick runs");
    rig.advance(0).expect("the sweep reads one history a turn");
}

#[test_id(t8znyuc)]
#[test]
fn a_wait_past_its_time_is_lifted_and_one_still_running_is_not() {
    let store = LcStore::serving("hold-lift-it");
    waiting(&store, "sp-elapsed", 1);
    waiting(&store, "sp-running", 4_000_000_000);
    let (mut rig, stream, tick) = rig(&store);
    rig.advance(10_000).expect("the clock moves");
    sweep(&mut rig, stream, tick);
    assert_eq!(live_waits(&store), ["sp-running"]);
    let lifted: Vec<_> = rig
        .requested()
        .iter()
        .filter(|q| q.name == "store.call")
        .map(|q| decider::store_argv(&q.input).expect("an argv"))
        .collect();
    assert_eq!(lifted, [["unhold", "sp-elapsed", "wait", "reconciler"]]);
}

#[test_id(tl9yhmr)]
#[test]
fn the_store_records_each_read_under_the_deciders_name() {
    let store = LcStore::serving("hold-lift-it-reads");
    waiting(&store, "sp-elapsed", 1);
    let (mut rig, stream, tick) = rig(&store);
    rig.advance(10_000).expect("the clock moves");
    sweep(&mut rig, stream, tick);
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    let prefixes: Vec<&str> = read["hold-lift"]
        .as_array()
        .unwrap_or_else(|| panic!("no read recorded under hold-lift: {read}"))
        .iter()
        .filter_map(|p| p.as_str())
        .collect();
    assert!(prefixes.contains(&"lifecycle/"), "{read}");
}
