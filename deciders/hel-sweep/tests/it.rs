//! `hel.sweep` through the scheduler's own call path: the row composed from its declaration and
//! `row.toml`, woken by its tick, the live beads holding an ask read from a served `spira-lc`
//! store under the task's name, and the host program's `observe` answered by its double.

use std::sync::{Arc, Mutex};

use deciders::hel_sweep::{ObserveIn, Snapshot, STATE};
use runtime::event::EventKind;
use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::{reads_and_undeclared, registration_with_row};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const OBSERVE: &str = "hel.sweep.observe";

fn rig(
    store: &LcStore,
    seen: Arc<Mutex<Vec<ObserveIn>>>,
) -> (
    TaskRig,
    task_declaration::Declaration,
    &'static str,
    EventKind,
) {
    let (declared, reg, (stream, tick)) = registration_with_row::<deciders::hel_sweep::Decide>(
        DECLARATION,
        ROW,
        &[
            ("SPIRA_RUNTIME_HEL_SWEEP_BUDGET_SECS", "300"),
            ("SPIRA_RUN", "/run/elsewhere"),
            ("SPIRA_REAPLOG", "/run/elsewhere/reap.log"),
            ("SPIRA_SUBMITTED_LABEL", "in-review"),
            ("SPIRA_GH", "gh"),
            ("SPIRA_GH_TIMEOUT", "20"),
            ("SPIRA_RELEASE", "r1"),
            ("SPIRA_HEL_PACE_MS", "0"),
        ],
    );
    assert_eq!(reg.refused, None);
    assert_eq!(stream, "task.hel.sweep");
    let rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: FETCH_BOUND,
        }))
        .double(OBSERVE, move |input| {
            let asked: ObserveIn = serde_json::from_str(input).expect("the observe input is json");
            let snapshot = Snapshot {
                repo: asked.repo.clone(),
                ..Snapshot::default()
            };
            seen.lock().unwrap().push(asked);
            Ok(serde_json::to_string(&snapshot).unwrap())
        });
    (rig, declared, stream, tick)
}

#[test_id(tx1sw01)]
#[test]
fn the_task_registered_from_its_directory_is_woken_and_asks_the_observe_and_reads_the_store_as_its_own() {
    let store = LcStore::serving("hel-sweep-it");
    let seen = Arc::new(Mutex::new(vec![]));
    let (mut rig, declared, stream, tick) = rig(&store, seen.clone());
    rig.tick(stream, tick).expect("the tick wakes the task");
    rig.advance(1_000).expect("the settled wake runs");
    assert!(
        rig.requested().iter().any(|q| q.name == OBSERVE),
        "{:?}",
        rig.requested()
    );
    let (_, undeclared) = reads_and_undeclared(&store, &declared);
    assert_eq!(undeclared, Vec::<String>::new());
}

#[test_id(tx1sw02)]
#[test]
fn a_state_local_main_journaled_is_what_the_first_turn_resumes() {
    let store = LcStore::serving("hel-sweep-it-resume");
    let seen = Arc::new(Mutex::new(vec![]));
    let (mut rig, _, stream, tick) = rig(&store, seen.clone());
    let journaled = serde_json::json!({
        "phase": "idle",
        "last_fired": 7,
        "cursors": {"one": "spira/sp-a"},
        "refused": {"one:spira/sp-b": "tip-b"},
    });
    rig.deliver(stream, EventKind::new(STATE, &journaled.to_string()))
        .expect("the carry is journaled");
    rig.tick(stream, tick).expect("the tick wakes the task");
    rig.advance(1_000).expect("the settled wake runs");
    let state = rig
        .journaled()
        .into_iter()
        .filter(|e| e.kind.tag == STATE)
        .map(|e| e.kind.body.clone())
        .last()
        .expect("a state");
    let last: serde_json::Value = serde_json::from_str(&state).unwrap();
    assert_eq!(last["cursors"]["one"], "spira/sp-a", "{last}");
    assert_eq!(last["refused"]["one:spira/sp-b"], "tip-b", "{last}");
}
