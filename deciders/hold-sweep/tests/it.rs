//! `hold-sweep` through the scheduler's own call path: the row the scheduler runs (its stream and
//! wrapper, from `runtime_watchers::hold_sweep`), the engine fetching the holds, the asks and each
//! held bead's history and row from a served `spira-lc` store under the task's name, and what lies
//! in files answered by a double of the observe.

use std::sync::Arc;

use decider::{Decider, Values};
use deciders::hold_sweep as hs;
use runtime::taskrig::TaskRig;
use runtime_host::facts::{store_call, StoreFacts, FETCH_BOUND, STORE_CALL};
use testkit::lc_store::LcStore;

const CONFIG: &[(&str, &str)] = &[
    (hs::SHADOW_KEY, ""),
    (hs::CLAIMS_KEY, "2"),
    (hs::WINDOW_KEY, "45"),
    (hs::DEADLINE_KEY, "777"),
    (hs::FALLBACK_KEY, "1"),
];

fn argv(input: &str) -> Vec<String> {
    decider::store_argv(input).expect("a store call names its argv")
}

#[test_id(tnm9f6t)]
#[test]
fn a_wait_whose_no_progress_exits_trip_the_breaker_is_held_by_a_store_write_and_the_reads_are_the_tasks(
) {
    let store = LcStore::serving("hold-sweep-it");
    store.ok(&["create-bead", "sp-held", "--repo", "spira", "--ready"]);
    for _ in 0..2 {
        store.ok(&["hold", "sp-held", "wait", "snooze-until:100", "dwarf"]);
        store.ok(&["unhold", "sp-held", "wait", "dwarf"]);
    }
    store.ok(&["hold", "sp-held", "wait", "snooze-until:100", "dwarf"]);
    let config =
        hs::Decide::configure(&Values::of(CONFIG.iter().copied())).expect("the config reads");
    let reg = runtime_watchers::hold_sweep::registration(config);
    let socket = store.socket().to_path_buf();
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: socket.clone(),
            bound: FETCH_BOUND,
        }))
        .double(hs::OBSERVE, |_| {
            serde_json::to_string(&hs::Observed::default()).map_err(|e| e.to_string())
        })
        .double(hs::START, |_| Err("no agent is started here".into()))
        .double(hs::MAIL, |_| Ok(String::new()))
        .double(hs::CASE, |_| Ok(String::new()))
        .double(hs::RECORD, |_| Ok(String::new()))
        .double(STORE_CALL, move |input| store_call(&socket, FETCH_BOUND, input));
    let (_, stream, tick) = runtime_watchers::hold_sweep::boot();
    rig.tick(stream, tick).expect("the turn reads the store");
    rig.advance(0).expect("the sweep runs to its end");

    let writes: Vec<Vec<String>> = rig
        .requested()
        .iter()
        .filter(|q| q.name == STORE_CALL)
        .map(|q| argv(&q.input))
        .collect();
    assert_eq!(writes.len(), 1, "{:?}", rig.requested());
    assert_eq!(writes[0][..3], ["hold", "sp-held", "ask"], "{writes:?}");
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    let under = read["hold-sweep"]
        .as_array()
        .unwrap_or_else(|| panic!("no read recorded under hold-sweep: {read}"));
    for prefix in ["lifecycle/", "readiness/", "planning/", "history/"] {
        assert!(
            under.iter().any(|p| p == prefix),
            "{prefix} is read under the task: {read}"
        );
    }
}
