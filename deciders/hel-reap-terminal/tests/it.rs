//! `hel.reap_terminal` through the scheduler's own call path: the row composed from its
//! declaration and `row.toml`, woken by its tick, with the host program's `observe` answered by
//! its double and the rows of the listed names read from a served `spira-lc` store.

use std::sync::{Arc, Mutex};

use deciders::hel_reap_terminal::{Decide, Listing, ObserveIn};
use runtime::event::EventKind;
use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::{declared_wake, registration_with_boot, Pins};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const OBSERVE: &str = "hel.reap_terminal.observe";
const STATE: &str = "hel.reap_terminal.state";

fn rig(
    store: &LcStore,
    seen: Arc<Mutex<Vec<ObserveIn>>>,
) -> (TaskRig, &'static str, EventKind) {
    let (declared, reg, (stream, tick)) = registration_with_boot::<Decide>(
        DECLARATION,
        ROW,
        &[
            ("SPIRA_RUNTIME_HEL_REAP_TERMINAL_SECS", "1200"),
            ("SPIRA_SCRATCH_MAX_AGE_HOURS", "48"),
            ("SPIRA_RUN", "elsewhere"),
            ("SPIRA_REAPLOG", "elsewhere/reap.log"),
            ("SPIRA_RELEASE", "r1"),
        ],
    );
    assert_eq!(reg.refused, None);
    assert_eq!(stream, "task.hel.reap_terminal");
    assert_eq!(declared.period, None);
    let rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: FETCH_BOUND,
        }))
        .double(OBSERVE, move |input| {
            let asked: ObserveIn = serde_json::from_str(input).expect("the observe input is json");
            seen.lock().unwrap().push(asked);
            Ok(serde_json::to_string(&Listing {
                halted: false,
                names: vec!["sp-b".into()],
            })
            .unwrap())
        });
    (rig, stream, tick)
}

fn states(rig: &TaskRig) -> Vec<String> {
    rig.journaled()
        .into_iter()
        .filter(|e| e.kind.tag == STATE)
        .map(|e| e.kind.body.clone())
        .collect()
}

#[test_id(tx1ter1)]
#[test]
fn the_task_registered_from_its_directory_is_woken_and_asks_for_the_listing_first() {
    let store = LcStore::serving("hel-reap-terminal-it");
    let seen = Arc::new(Mutex::new(vec![]));
    let (mut rig, stream, tick) = rig(&store, seen.clone());
    rig.tick(stream, tick).expect("the tick wakes the task");
    rig.advance(1_000).expect("the settled wake runs");
    let asked = seen.lock().unwrap().clone();
    assert_eq!(asked.first(), Some(&ObserveIn { rows: None }), "{asked:?}");
}

#[test_id(tx1ter2)]
#[test]
fn a_state_local_main_journaled_mid_pass_is_what_the_first_turn_acts_on() {
    let store = LcStore::serving("hel-reap-terminal-it-resume");
    let seen = Arc::new(Mutex::new(vec![]));
    let (mut rig, stream, tick) = rig(&store, seen.clone());
    let journaled = serde_json::json!({
        "phase": "reaping",
        "last_fired": 7,
        "open": ["sp-a"],
        "roots": {"sp-a": "repos/one"},
        "prune": ["one"],
    });
    rig.deliver(stream, EventKind::new(STATE, &journaled.to_string()))
        .expect("the carry is journaled");
    rig.tick(stream, tick).expect("the tick wakes the task");
    rig.advance(1_000).expect("the settled wake runs");
    let asked = seen.lock().unwrap().clone();
    assert_eq!(asked, vec![ObserveIn { rows: None }], "a pass ended by its listing asks no scan");
    let last: serde_json::Value = serde_json::from_str(states(&rig).last().expect("a state")).unwrap();
    assert_eq!(last["last_fired"], 7, "{last}");
    assert_eq!(last["open"], serde_json::json!([]), "{last}");
}

#[test_id(twjy2si)]
#[test]
fn the_registered_row_keeps_at_least_the_seconds_key_between_two_turns() {
    let declared = task_declaration::parse(DECLARATION).expect("the declaration parses");
    let run = testkit::TempDir::new("hel-reap-terminal-gap");
    let keys: Vec<(&str, &str)> = declared
        .keys
        .iter()
        .map(|k| match k.as_str() {
            "SPIRA_RUNTIME_HEL_REAP_TERMINAL_SECS" => (k.as_str(), "777"),
            _ => (k.as_str(), "48"),
        })
        .collect();
    let wake = declared_wake::<Decide>(&declared, &Pins::of(&keys, run.path()));
    assert_eq!(wake.min_gap_ms, 777_000);
}
