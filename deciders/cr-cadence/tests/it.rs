//! `cr-cadence` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by the causes it declares, asking `worker-surfaces` for the review
//! records and to stage the next review, and resuming the state the earlier release journaled.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use deciders::cr_cadence::{Carry, Decide, ReviewObs, Snapshot, NAME, OBSERVE, OPEN, STATE_TAG, STREAM};
use runtime::taskrig::TaskRig;
use runtime::EventKind;

use super::registration_with_row;

const DECLARATION: &str = include_str!("../task.toml");
/// Pinned away from the shipped defaults.
const INTERVAL_S: u64 = 17;
const CONFIG: &[(&str, &str)] = &[
    ("SPIRA_RUNTIME_CR_CADENCE_SECS", "17"),
    ("SPIRA_CR_TZ", "UTC"),
    ("SPIRA_CR_OPEN_HOUR", "6"),
    ("SPIRA_CR_STALE_DAYS", "9"),
];

fn registered() -> (task_declaration::Declaration, runtime::event::Registration) {
    registration_with_row::<Decide>(DECLARATION, "", CONFIG)
}

fn boot() -> (&'static str, EventKind) {
    let declared = registered().0;
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    (stream, tick)
}

fn snapshot(reviews: Vec<ReviewObs>, due_at: u64) -> String {
    serde_json::to_string(&Snapshot { reviews, due_at, blocker: None }).unwrap()
}

fn requests(rig: &TaskRig, name: &str) -> Vec<String> {
    rig.requested().iter().filter(|q| q.name == name).map(|q| q.input.clone()).collect()
}

fn rig(observed: Arc<Mutex<String>>, open: Result<&'static str, &'static str>) -> TaskRig {
    TaskRig::new(1, registered().1)
        .expect("the row boots")
        .double(OBSERVE, move |_| Ok(observed.lock().unwrap().clone()))
        .double(OPEN, move |_| open.map(str::to_string).map_err(str::to_string))
        .double("watch.publish", |_| Ok(String::new()))
}

#[test_id(tv03g6n)]
#[test]
fn the_directory_alone_declares_the_two_requests_the_four_keys_and_no_period() {
    let (declared, _) = registered();
    assert_eq!((declared.name.as_str(), declared.stream_name().as_str()), (NAME, STREAM));
    assert_eq!(declared.effects, [OBSERVE, OPEN]);
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert!(declared.pools.is_empty(), "both requests run in the host pool, the default");
    assert_eq!(declared.keys.len(), 4);
}

struct Pins {
    config: BTreeMap<String, String>,
    run: std::path::PathBuf,
}

impl task_kernel::Settings for Pins {
    fn task_config(&self) -> &BTreeMap<String, String> {
        &self.config
    }
    fn run_dir(&self) -> &Path {
        &self.run
    }
    fn queue_dir(&self) -> &Path {
        Path::new("")
    }
    fn repo_map(&self) -> &Path {
        Path::new("")
    }
    fn wiki(&self) -> &Path {
        Path::new("")
    }
    fn observing(&self, _: &str) -> bool {
        false
    }
}

#[test_id(t3wnl1i)]
#[test]
fn the_row_wakes_on_the_review_directory_and_each_review_record_directory_in_it() {
    let run = testkit::TempDir::new("cr-cadence-watch");
    std::fs::create_dir_all(run.path().join("cr/cr-001")).unwrap();
    let pins = Pins {
        config: CONFIG.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        run: run.path().to_path_buf(),
    };
    let watched = task_kernel::decide::watched::<Decide, _>(&pins);
    assert_eq!(watched, [run.path().join("cr"), run.path().join("cr/cr-001")]);
    let unset = Pins { run: std::path::PathBuf::new(), ..pins };
    assert!(task_kernel::decide::watched::<Decide, _>(&unset).is_empty());
}

#[test_id(tx6m7vd)]
#[test]
fn a_wake_asks_for_the_records_and_a_review_due_now_is_staged_once_across_the_wakes_after_it() {
    let (stream, tick) = boot();
    let observed = Arc::new(Mutex::new(snapshot(vec![], 1)));
    let mut rig = rig(observed, Ok("staged"));
    rig.tick(stream, tick).unwrap();
    rig.advance(3 * INTERVAL_S * 1000).unwrap();
    assert_eq!(requests(&rig, OPEN).len(), 1, "{:?}", rig.requested());
    assert!(!requests(&rig, OBSERVE).is_empty());
}

#[test_id(t62t88f)]
#[test]
fn the_state_the_earlier_release_journaled_is_resumed_so_a_review_already_requested_is_not_opened_again() {
    let (stream, tick) = boot();
    let journaled = Carry { anchor: Some(5), requested: Some(1), ..Carry::default() };
    let observed = Arc::new(Mutex::new(snapshot(vec![], 1)));
    let mut rig = rig(observed, Ok("staged"));
    rig.deliver(stream, EventKind::new(STATE_TAG, &serde_json::to_string(&journaled).unwrap())).unwrap();
    rig.tick(stream, tick).unwrap();
    let observes = requests(&rig, OBSERVE);
    assert_eq!(observes.len(), 1);
    assert!(observes[0].contains("\"anchor\":5"), "the journaled carry is what the read is given: {}", observes[0]);
    assert!(requests(&rig, OPEN).is_empty(), "{:?}", rig.requested());
}

#[test_id(t2bv4ko)]
#[test]
fn an_open_that_failed_is_held_as_a_condition_and_a_read_that_failed_or_was_lost_at_a_restart_opens_nothing() {
    let (stream, tick) = boot();
    let observed = Arc::new(Mutex::new(snapshot(vec![], 1)));
    let mut failed = rig(observed, Err("cr refused"));
    failed.tick(stream, tick.clone()).unwrap();
    failed.advance(INTERVAL_S * 1000).unwrap();
    assert_eq!(requests(&failed, OPEN).len(), 1, "{:?}", failed.requested());
    assert!(requests(&failed, "watch.publish").iter().any(|p| p.contains("cr refused")), "{:?}", failed.requested());

    let mut down = TaskRig::new(1, registered().1).unwrap().double(OBSERVE, |_| Err("worker-surfaces exited".into()));
    down.tick(stream, tick.clone()).unwrap();
    assert!(requests(&down, OPEN).is_empty());

    let mut lost = TaskRig::new(1, registered().1).unwrap().hanging(OBSERVE);
    lost.tick(stream, tick).unwrap();
    lost.reopen(registered().1).unwrap();
    lost.boot_again().unwrap();
    assert!(requests(&lost, OPEN).is_empty());
}
