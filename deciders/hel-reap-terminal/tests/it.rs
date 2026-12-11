//! `hel.reap_terminal` through the scheduler's own call path: the row composed from its
//! declaration and `row.toml`, woken by its tick, with the host program's `observe` answered by
//! its double and the rows of the listed names read from a served `spira-lc` store.

use std::sync::{Arc, Mutex};

use deciders::hel_reap_terminal::{Decide, Entry, Listing, ObserveIn, Snapshot};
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
            ("SPIRA_RUNTIME_HEL_REAP_TERMINAL_CALENDAR", "*-*-* *:20:00"),
            ("SPIRA_RUNTIME_HEL_REAP_TERMINAL_JITTER_SECS", "60"),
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

fn held_rig(
    store: &LcStore,
    run: &testkit::TempDir,
    held: Arc<Mutex<bool>>,
    seen: Arc<Mutex<Vec<ObserveIn>>>,
) -> (TaskRig, &'static str, EventKind) {
    store.ok(&["create-bead", "sp-other", "--repo", "spira", "--ready"]);
    let config = [
        ("SPIRA_RUNTIME_HEL_REAP_TERMINAL_CALENDAR", "*-*-* *:20:00"),
        ("SPIRA_RUNTIME_HEL_REAP_TERMINAL_JITTER_SECS", "60"),
        ("SPIRA_SCRATCH_MAX_AGE_HOURS", "48"),
        ("SPIRA_RUN", run.path().to_str().unwrap()),
        ("SPIRA_REAPLOG", "elsewhere/reap.log"),
        ("SPIRA_RELEASE", "r1"),
    ];
    let (declared, reg, (stream, tick)) = registration_with_boot::<Decide>(DECLARATION, ROW, &config);
    let wake = declared_wake::<Decide>(&declared, &Pins::of(&config, run.path()));
    let rig = TaskRig::new(1, reg.with_wake(wake))
        .expect("the row boots")
        .with_sweep()
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: FETCH_BOUND,
        }))
        .double(OBSERVE, move |input| {
            let asked: ObserveIn = serde_json::from_str(input).expect("the observe input is json");
            let scan = asked.rows.is_some();
            seen.lock().unwrap().push(asked);
            if !scan {
                return Ok(serde_json::to_string(&Listing {
                    halted: false,
                    names: vec!["x".into()],
                })
                .unwrap());
            }
            let entry = Entry {
                name: "x".into(),
                is_dir: true,
                age_secs: 0,
                held: held.lock().unwrap().then(|| "hold-x.pid".to_string()),
                ..Default::default()
            };
            Ok(serde_json::to_string(&Snapshot { entries: vec![entry] }).unwrap())
        });
    (rig, stream, tick)
}

fn scans(seen: &Mutex<Vec<ObserveIn>>) -> usize {
    seen.lock().unwrap().iter().filter(|a| a.rows.is_some()).count()
}

const MIN_MS: u64 = 60_000;

#[test_id(tx1ter3)]
#[test]
fn a_held_entry_costs_no_pass_after_the_first_over_two_hours() {
    let store = LcStore::serving("hel-reap-terminal-it-held");
    let run = testkit::TempDir::new("reap-terminal-run");
    let seen = Arc::new(Mutex::new(vec![]));
    let (mut rig, stream, tick) = held_rig(&store, &run, Arc::new(Mutex::new(true)), seen.clone());
    rig.tick(stream, tick).expect("the tick wakes the task");
    rig.advance(MIN_MS).expect("the first pass runs");
    assert_eq!(scans(&seen), 1, "{:?}", seen.lock().unwrap());
    rig.advance(2 * 60 * MIN_MS).expect("two quiet hours");
    assert_eq!(scans(&seen), 1, "a held entry re-armed the row");
}

#[test_id(tx1ter4)]
#[test]
fn a_holder_record_removed_wakes_the_row_and_its_pass_arms_the_entrys_scratch_deadline() {
    let store = LcStore::serving("hel-reap-terminal-it-holder");
    let run = testkit::TempDir::new("reap-terminal-run");
    let seen = Arc::new(Mutex::new(vec![]));
    let held = Arc::new(Mutex::new(true));
    let (mut rig, stream, tick) = held_rig(&store, &run, held.clone(), seen.clone());
    rig.tick(stream, tick).expect("the tick wakes the task");
    rig.advance(MIN_MS).expect("the first pass runs");
    assert_eq!(scans(&seen), 1, "{:?}", seen.lock().unwrap());
    rig.advance(30 * MIN_MS).expect("settled");
    rig.deliver_files(&[run.path().join("hold-x.lease").to_str().unwrap()])
        .expect("a renewal is delivered");
    rig.advance(30 * MIN_MS).expect("settled");
    assert_eq!(scans(&seen), 1, "a lease renewal woke the row");
    *held.lock().unwrap() = false;
    rig.deliver_files(&[run.path().join("hold-x.pid").to_str().unwrap()])
        .expect("the removal is delivered");
    rig.advance(MIN_MS).expect("settled");
    assert_eq!(scans(&seen), 2, "the removal woke nothing");
    rig.advance(47 * 60 * MIN_MS).expect("settled");
    assert_eq!(scans(&seen), 2, "the scratch deadline has not come");
    rig.advance(2 * 60 * MIN_MS).expect("past the scratch age");
    assert_eq!(scans(&seen), 3, "the entry's scratch-age deadline was not armed");
}
