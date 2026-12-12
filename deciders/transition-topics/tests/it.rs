//! `transition-topics` through the scheduler's own call path: the row composed from its
//! declaration, the engine reading the live and ended records from a served `spira-lc` store, a
//! double of `source-reconciler` holding a stale retained value, and the republish it requests
//! sent to that store under the task's name, as the runtime runs a task's effects.

use std::sync::Arc;

use runtime::event::EventKind;
use runtime::ports::task_scope::as_task;
use runtime::taskrig::TaskRig;
use runtime_host::facts::{store_call, StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::{reads_and_undeclared, registration};

const DECLARATION: &str = include_str!("../task.toml");
/// The rig's clock starts at 0 and a record's `since` is the store's wall clock: the wake a
/// backstop this long after the first turn is the one that finds the transition old enough to be
/// owed its message, and the one that reads the ended record the first turn chose to follow.
const BACKSTOP_SECS: u64 = 4_102_444_800;

fn rig(store: &LcStore, held: serde_json::Value) -> (TaskRig, &'static str, EventKind) {
    let backstop = BACKSTOP_SECS.to_string();
    let (declared, reg) = registration::<deciders::transition_topics::Decide>(
        DECLARATION,
        &[
            ("SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS", backstop.as_str()),
            ("SPIRA_RECONCILER_INEFFECTUAL_HANDOFF", "3"),
            ("SPIRA_RECONCILER_GRACE_SECS", "600"),
            ("SPIRA_INCIDENT_PRIORITY", "3"),
            ("SPIRA_INCIDENT_LABEL", "incident"),
            ("SPIRA_SCOPE_LABEL", "spira-test"),
        ],
    );
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let socket = store.socket().to_path_buf();
    let task = declared.name.clone();
    let states = serde_json::json!({ "states": held }).to_string();
    let rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: socket.clone(),
            bound: FETCH_BOUND,
        }))
        .double(deciders::reconciler_wire::STATES_READ, move |_| {
            Ok(states.clone())
        })
        .double("store.call", move |input| {
            as_task(&task, || store_call(&socket, FETCH_BOUND, input))
        });
    (rig, stream, tick)
}

/// `sp-live` is live; `sp-gone` was done by hand, its retained value still a state it can leave.
fn records(store: &LcStore) {
    for id in ["sp-live", "sp-gone"] {
        store.ok(&["create-bead", id, "--repo", "spira", "--ready"]);
    }
    store.ok(&[
        "event",
        "bead",
        "sp-gone",
        "--expect",
        "READY",
        "--version",
        "0",
        "--actor",
        "test",
        "--kind",
        r#"{"Done":{"delivers":"a note"}}"#,
    ]);
}

#[test_id(thqbuie)]
#[test]
fn every_store_read_a_republishing_turn_makes_falls_under_a_prefix_its_declaration_names() {
    let store = LcStore::serving("transition-topics-it-reads");
    records(&store);
    let held = serde_json::json!({
        "sp-live": {"state": "WORKING", "at": 1},
        "sp-gone": {"state": "READY", "at": 1},
    });
    let (mut rig, stream, tick) = rig(&store, held);
    rig.tick(stream, tick.clone()).expect("the tick runs");
    rig.advance(BACKSTOP_SECS * 1000)
        .expect("the clock reaches the backstop");
    rig.tick(stream, tick).expect("the backstop wake runs");
    let republished: Vec<_> = rig
        .requested()
        .iter()
        .filter(|q| q.name == "store.call")
        .map(|q| decider::store_argv(&q.input).expect("an argv"))
        .collect();
    assert_eq!(
        republished,
        [["republish-state", "sp-gone"]],
        "the ended record the first turn followed is read and its stale value republished"
    );
    let declared = task_declaration::parse(DECLARATION).expect("the declaration parses");
    let (read, undeclared) = reads_and_undeclared(&store, &declared);
    assert!(
        read.contains(&"lifecycle/".to_string()),
        "the store recorded no lifecycle/ read under {}: {read:?}",
        declared.name
    );
    assert_eq!(
        undeclared,
        Vec::<String>::new(),
        "{} read these store prefixes and its task.toml names none of them as a wake or a read",
        declared.name
    );
}
