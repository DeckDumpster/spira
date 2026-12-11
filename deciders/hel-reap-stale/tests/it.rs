//! `hel.reap_stale` through the scheduler's own call path: the row composed from its declaration,
//! the engine fetching the rows of the listed trees from a served `spira-lc` store under the
//! task's name, and the host program's `observe` answered by its double.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use decider::Decider as _;
use deciders::hel_reap_stale::{Decide, Listing, ObserveIn, Snapshot, Worktree, STATES};
use runtime::event::EventKind;
use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::{declared_wake, registration_with_boot, Pins};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const STATE: &str = "hel.reap_stale.state";
const OBSERVE: &str = "hel.reap_stale.observe";

fn rig(store: &LcStore, seen: Arc<Mutex<Vec<ObserveIn>>>) -> (TaskRig, &'static str, runtime::event::EventKind) {
    let (_, reg, (stream, tick)) = registration_with_boot::<Decide>(
        DECLARATION,
        ROW,
        &[
            ("SPIRA_RUNTIME_HEL_REAP_STALE_SECS", "600"),
            ("SPIRA_RUNTIME_HEL_REAP_STALE_IDLE_HOURS", "24"),
            ("SPIRA_RUN", "elsewhere"),
            ("SPIRA_REAPLOG", "elsewhere/reap.log"),
            ("SPIRA_RELEASE", "r1"),
        ],
    );
    assert_eq!(reg.refused, None);
    let rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: FETCH_BOUND,
        }))
        .double(OBSERVE, move |input| {
            let asked: ObserveIn = serde_json::from_str(input).expect("the observe input is json");
            let listing = asked.rows.is_none();
            seen.lock().unwrap().push(asked);
            Ok(match listing {
                true => serde_json::to_string(&Listing {
                    halted: false,
                    ids: vec!["sp-a".into()],
                })
                .unwrap(),
                false => serde_json::to_string(&Snapshot::default()).unwrap(),
            })
        });
    (rig, stream, tick)
}

#[test_id(tx1stl1)]
#[test]
fn the_task_registered_from_its_directory_is_woken_and_asks_the_listing_then_the_rows_of_what_it_listed() {
    let store = LcStore::serving("hel-reap-stale-it");
    store.ok(&["create-bead", "sp-a", "--repo", "spira", "--ready"]);
    let seen = Arc::new(Mutex::new(vec![]));
    let (mut rig, stream, tick) = rig(&store, seen.clone());
    rig.tick(stream, tick).expect("the tick wakes the task");
    for _ in 0..3 {
        rig.advance(1_000).expect("the settled wake runs");
    }
    let asked = seen.lock().unwrap().clone();
    assert_eq!(asked.first(), Some(&ObserveIn { rows: None }), "{asked:?}");
    let rows = asked
        .iter()
        .find_map(|a| a.rows.as_ref())
        .unwrap_or_else(|| panic!("the second ask carries the rows read for {STATES}: {asked:?}"));
    assert!(rows.contains_key("sp-a"), "{rows:?}");
    assert!(rig.requested().iter().all(|q| q.name == OBSERVE));
}

#[test_id(tx1stl2)]
#[test]
fn a_state_local_main_journaled_mid_pass_is_what_the_first_turn_acts_on() {
    let store = LcStore::serving("hel-reap-stale-it-resume");
    let seen = Arc::new(Mutex::new(vec![]));
    let (mut rig, stream, tick) = rig(&store, seen.clone());
    rig.deliver(stream, EventKind::new(STATE, r#"{"phase":"reaping"}"#))
        .expect("the carry is journaled");
    rig.tick(stream, tick).expect("the tick wakes the task");
    for _ in 0..3 {
        rig.advance(1_000).expect("the settled wake runs");
    }
    let asked = seen.lock().unwrap().clone();
    assert_eq!(asked, vec![ObserveIn { rows: None }], "a pass ended by its listing asks no scan");
}

const CONFIG: [(&str, &str); 5] = [
    ("SPIRA_RUNTIME_HEL_REAP_STALE_SECS", "600"),
    ("SPIRA_RUNTIME_HEL_REAP_STALE_IDLE_HOURS", "24"),
    ("SPIRA_RUN", "elsewhere"),
    ("SPIRA_REAPLOG", "elsewhere/reap.log"),
    ("SPIRA_RELEASE", "r1"),
];
const HOUR_MS: u64 = 3_600_000;
const SETTLE_MS: u64 = 3_000;
const SCAN_AFTER_MS: u64 = 1_000;

/// The row woken by the files of `run`, its host program answering as the tree `sp-a` is held or
/// not, and counting the listings it is asked for.
fn watching(
    store: &LcStore,
    run: &std::path::Path,
    held: Arc<AtomicBool>,
) -> (TaskRig, &'static str, EventKind, Arc<Mutex<usize>>) {
    let (declared, reg, (stream, tick)) =
        registration_with_boot::<Decide>(DECLARATION, ROW, &CONFIG);
    assert_eq!(reg.refused, None);
    let config = Decide::configure(&decider::Values::of(CONFIG)).expect("the config is read");
    let wake = runtime::Wake {
        backstop_ms: declared.period.as_ref().map(|_| Decide::period_ms(&config)),
        ..declared_wake::<Decide>(&declared, &Pins::of(&CONFIG, run))
    };
    let listings = Arc::new(Mutex::new(0));
    let counted = listings.clone();
    let rig = TaskRig::new(1, reg.with_wake(wake))
        .expect("the row boots")
        .with_sweep()
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: FETCH_BOUND,
        }))
        .double(OBSERVE, move |input| {
            let asked: ObserveIn = serde_json::from_str(input).expect("the observe input is json");
            let held = held.load(Ordering::SeqCst);
            Ok(match asked.rows {
                None => {
                    *counted.lock().unwrap() += 1;
                    let ids = if held { vec![] } else { vec!["sp-a".to_string()] };
                    serde_json::to_string(&Listing { halted: false, ids }).unwrap()
                }
                Some(_) => serde_json::to_string(&Snapshot {
                    halted: false,
                    repos: vec![deciders::hel_reap_stale::Repo {
                        worktrees: vec![Worktree {
                            id: "sp-a".into(),
                            ..Worktree::default()
                        }],
                        ..Default::default()
                    }],
                })
                .unwrap(),
            })
        });
    (rig, stream, tick, listings)
}

fn listed(listings: &Arc<Mutex<usize>>) -> usize {
    *listings.lock().unwrap()
}

#[test_id(tm4cw8e)]
#[test]
fn a_held_tree_costs_the_row_no_pass_over_two_hours() {
    let store = LcStore::serving("hel-reap-stale-held");
    store.ok(&["create-bead", "sp-a", "--repo", "spira", "--ready"]);
    let run = testkit::TempDir::new("reap-stale-held");
    let (mut rig, stream, tick, listings) = watching(&store, run.path(), Arc::new(AtomicBool::new(true)));
    rig.tick(stream, tick).expect("the tick wakes the task");
    assert_eq!(listed(&listings), 1);
    rig.advance(2 * HOUR_MS).expect("two hours pass");
    assert_eq!(listed(&listings), 1, "nothing moved, so nothing is observed again");
}

#[test_id(tn7ys2d)]
#[test]
fn the_end_of_a_holder_record_wakes_the_row_and_its_pass_arms_the_trees_own_idle_deadline() {
    let store = LcStore::serving("hel-reap-stale-holder-end");
    store.ok(&["create-bead", "sp-a", "--repo", "spira", "--ready"]);
    let idle_ms = 24 * HOUR_MS;
    let after = |record: &str| {
        let run = testkit::TempDir::new("reap-stale-holder-end");
        let held = Arc::new(AtomicBool::new(true));
        let (mut rig, stream, tick, listings) = watching(&store, run.path(), held.clone());
        rig.tick(stream, tick).expect("the tick wakes the task");
        rig.advance(HOUR_MS).expect("an hour passes");
        let before = listed(&listings);
        held.store(false, Ordering::SeqCst);
        let path = run.path().join(record);
        rig.deliver_files(&[path.to_str().unwrap()]).expect("the record's end is delivered");
        rig.advance(SETTLE_MS).expect("the pass settles");
        let woken = listed(&listings) - before;
        rig.advance(idle_ms + SCAN_AFTER_MS - SETTLE_MS - 1).expect("the idle window nearly ends");
        let early = listed(&listings) - before - woken;
        rig.advance(1).expect("the idle window ends");
        (woken, early, listed(&listings) - before - woken)
    };
    for record in ["hold-x.pid", "dwarf-builder-x.pid", "hold-x.unit"] {
        assert_eq!(after(record), (1, 0, 1), "{record}");
    }
    assert_eq!(after("dwarf-builder-x.lease").0, 0, "a lease renewal wakes nothing");
}

#[test_id(tp3ke5r)]
#[test]
fn the_removal_of_a_keep_marker_in_a_tree_wakes_the_row() {
    let store = LcStore::serving("hel-reap-stale-keep");
    store.ok(&["create-bead", "sp-a", "--repo", "spira", "--ready"]);
    let run = testkit::TempDir::new("reap-stale-keep");
    let tree = run.path().join("worktree/sp-a");
    testkit::mkdirs(std::slice::from_ref(&tree));
    let held = Arc::new(AtomicBool::new(true));
    let (mut rig, stream, tick, listings) = watching(&store, run.path(), held.clone());
    rig.tick(stream, tick).expect("the tick wakes the task");
    held.store(false, Ordering::SeqCst);
    rig.deliver_files(&[tree.join("notes.md").to_str().unwrap()]).expect("an ordinary file changes");
    rig.advance(HOUR_MS).expect("an hour passes");
    assert_eq!(listed(&listings), 1, "only the marker wakes the row");
    rig.deliver_files(&[tree.join(".spira-keep").to_str().unwrap()]).expect("the marker is removed");
    rig.advance(SETTLE_MS).expect("the pass settles");
    assert_eq!(listed(&listings), 2);
}

#[test_id(tq5dz9h)]
#[test]
fn the_row_declares_the_holder_records_and_the_end_of_any_unit_as_causes() {
    let run = testkit::TempDir::new("reap-stale-declared");
    let pins = Pins::of(&CONFIG, run.path());
    let files = task_kernel::decide::watched::<Decide, _>(&pins);
    for record in deciders::hel_reap_stale::HOLDER_RECORDS {
        assert!(files.contains(&run.path().join(record)), "{record}");
    }
    assert_eq!(task_kernel::decide::units::<Decide, _>(&pins), ["*"]);
}
