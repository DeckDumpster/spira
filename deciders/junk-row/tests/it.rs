//! `junk-row` through the scheduler's own call path: the row composed from its declaration, the
//! engine fetching the READY rows and the beads the store holds from a served `spira-lc` store,
//! and the `drop` it requests run on that store.

use std::sync::Arc;

use runtime::event::EventKind;
use runtime::taskrig::TaskRig;
use runtime_host::facts::{store_call, StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");

fn rig(store: &LcStore) -> (TaskRig, &'static str, EventKind) {
    let (declared, reg) = registration::<deciders::junk_row::Decide>(
        DECLARATION,
        &[
            ("SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS", "60"),
            ("SPIRA_RECONCILER_INEFFECTUAL_HANDOFF", "3"),
            ("SPIRA_RECONCILER_GRACE_SECS", "600"),
            ("SPIRA_INCIDENT_PRIORITY", "3"),
            ("SPIRA_INCIDENT_LABEL", "incident"),
            ("SPIRA_SCOPE_LABEL", "spira-test"),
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

#[test_id(t8vrkqj)]
#[test]
fn a_store_that_cannot_say_which_beads_exist_gets_no_drop() {
    let store = LcStore::serving("junk-row-it");
    store.ok(&["create-bead", "sp-ready", "--repo", "spira", "--ready"]);
    let (mut rig, stream, tick) = rig(&store);
    for _ in 0..2 {
        rig.tick(stream, tick.clone()).expect("the tick runs");
        rig.advance(0).expect("the turn runs");
    }
    assert!(rig.requested().is_empty(), "{:?}", rig.requested());
    assert!(store.ok(&["list", "--state", "READY"]).contains("sp-ready"));
}

#[test_id(twhmjx0)]
#[test]
fn the_store_records_each_read_under_the_deciders_name() {
    let store = LcStore::serving("junk-row-reads");
    store.ok(&["create-bead", "sp-ready", "--repo", "spira", "--ready"]);
    let (mut rig, stream, tick) = rig(&store);
    rig.tick(stream, tick).expect("the tick runs");
    rig.advance(0).expect("the turn runs");
    let reads = store.ok(&["task-reads"]);
    assert!(reads.contains("junk-row") && reads.contains("lifecycle/"), "{reads}");
}
