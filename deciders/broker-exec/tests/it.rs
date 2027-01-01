//! `broker.exec` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by a request's arrival in the store, asking `worker-host` to run each
//! queued request from the facts it declared, and finishing as stale one whose runner was lost.

use std::sync::{Arc, Mutex};

use deciders::broker_exec::{Decide, Job, NAME, QUEUED, RUN, RUNNING, STALE_GRACE_MS};
use runtime::taskrig::TaskRig;
use serde_json::json;

use super::{declared_wake, registration_with_row, Pins};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");

fn registered() -> (task_declaration::Declaration, runtime::event::Registration) {
    registration_with_row::<Decide>(DECLARATION, ROW, &[])
}

fn boot(declared: &task_declaration::Declaration) -> (&'static str, runtime::EventKind) {
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    (stream, tick)
}

/// The store's queued and running work requests, as `work-request list` prints them.
#[derive(Default)]
struct Requests {
    queued: Mutex<Vec<serde_json::Value>>,
    running: Mutex<Vec<serde_json::Value>>,
}

impl runtime::facts::FactSource for Requests {
    fn fetch(&self, _: &str, asks: &[decider::Ask]) -> Result<decider::Facts, String> {
        let mut facts = decider::Facts::default();
        for ask in asks {
            if let decider::Ask::Read { fact, .. } = ask {
                let rows = match fact.as_str() {
                    QUEUED => self.queued.lock().unwrap().clone(),
                    RUNNING => self.running.lock().unwrap().clone(),
                    other => return Err(format!("{other} is not a read of broker.exec")),
                };
                facts.reads.insert(fact.clone(), json!(rows).to_string());
            }
        }
        Ok(facts)
    }
}

fn rig(store: &Arc<Requests>) -> TaskRig {
    TaskRig::new(1, registered().1)
        .expect("the row boots")
        .with_facts(store.clone())
        .double(RUN, |_| Ok("ran".into()))
}

fn runs(rig: &TaskRig) -> Vec<(String, Job)> {
    rig.requested()
        .iter()
        .filter(|q| q.name == RUN)
        .map(|q| (q.key.clone(), serde_json::from_str(&q.input).unwrap()))
        .collect()
}

#[test_id(t2h12j9)]
#[test]
fn the_directory_alone_declares_the_run_in_the_broker_pool_and_the_request_prefixes_that_wake_it() {
    let (declared, _) = registered();
    assert_eq!(declared.name, NAME);
    assert_eq!(declared.stream.as_deref(), Some("broker.exec"));
    assert_eq!(declared.effects, [RUN]);
    assert_eq!(declared.wakes, ["work-requests/", "work-request-index/"]);
    assert!(declared.reads.is_empty() && declared.keys.is_empty() && declared.signal.is_empty());
    assert_eq!(declared.period, None, "a request's arrival wakes it, never a poll");
    assert_eq!(declared.pools.get(RUN), Some(&task_declaration::Pool::Broker));
    assert_eq!(declared.pools.len(), 1);
    let wake = declared_wake::<Decide>(&declared, &Pins::of(&[], std::path::Path::new("run")));
    assert_eq!(wake.min_gap_ms, 1_000);
    assert!(wake.files.is_empty() && wake.topics.is_empty());
}

#[test_id(tn0ux5r)]
#[test]
fn a_wake_asks_each_queued_request_to_run_once_under_its_id_and_a_quiet_store_asks_nothing() {
    let store = Arc::new(Requests::default());
    let mut quiet = rig(&store);
    let (stream, tick) = boot(&registered().0);
    quiet.tick(stream, tick.clone()).unwrap();
    assert!(runs(&quiet).is_empty());

    *store.queued.lock().unwrap() = vec![json!({"id": "r1", "bound_ms": 30_000})];
    let mut rig = rig(&store);
    rig.tick(stream, tick).unwrap();
    let asked = runs(&rig);
    assert_eq!(asked.len(), 1, "{:?}", rig.requested());
    assert_eq!(asked[0].0, "broker.exec:r1");
    assert_eq!(asked[0].1, Job { id: "r1".into(), bound_ms: 30_000, ..Job::default() });
}

#[test_id(tnd3l69)]
#[test]
fn a_request_whose_runner_was_lost_at_a_restart_is_finished_as_stale_at_its_bound_and_not_run_again() {
    let store = Arc::new(Requests::default());
    *store.queued.lock().unwrap() = vec![json!({"id": "r1", "bound_ms": 30_000})];
    let (stream, tick) = boot(&registered().0);
    let mut lost = TaskRig::new(1, registered().1)
        .unwrap()
        .with_facts(store.clone())
        .hanging(RUN);
    lost.tick(stream, tick).unwrap();
    assert_eq!(runs(&lost).len(), 1);

    *store.queued.lock().unwrap() = vec![];
    *store.running.lock().unwrap() = vec![json!({"id": "r1", "bound_ms": 30_000, "started_at": 0})];
    lost.reopen(registered().1).unwrap();
    lost.boot_again().unwrap();
    assert_eq!(runs(&lost).len(), 1, "the lost run is not asked again: {:?}", runs(&lost));
    lost.advance(30_000 + STALE_GRACE_MS + 1_000).unwrap();
    let asked = runs(&lost);
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert_eq!(asked[1].0, "broker.exec:r1:stale");
    assert!(asked[1].1.stale);
}

#[test_id(tq4m8rw)]
#[test]
fn a_restart_asks_a_request_read_as_lost_to_be_cut_at_once_and_its_second_run_under_a_key_of_its_own() {
    let store = Arc::new(Requests::default());
    *store.queued.lock().unwrap() = vec![json!({"id": "r1", "bound_ms": 30_000})];
    let (stream, tick) = boot(&registered().0);
    let mut rig = TaskRig::new(1, registered().1)
        .unwrap()
        .with_facts(store.clone())
        .hanging(RUN);
    rig.tick(stream, tick).unwrap();

    *store.queued.lock().unwrap() = vec![];
    *store.running.lock().unwrap() =
        vec![json!({"id": "r1", "bound_ms": 30_000, "started_at": 0, "lost": true})];
    rig.reopen(registered().1).unwrap();
    rig.boot_again().unwrap();
    let asked = runs(&rig);
    assert_eq!(asked.len(), 2, "no time has passed: {asked:?}");
    assert_eq!(asked[1].0, "broker.exec:r1:lost");
    assert!(asked[1].1.lost && !asked[1].1.stale);

    *store.running.lock().unwrap() = vec![];
    *store.queued.lock().unwrap() = vec![json!({"id": "r1", "bound_ms": 30_000, "rerun": true})];
    rig.advance(2_000).unwrap();
    rig.boot_again().unwrap();
    assert_eq!(runs(&rig).last().unwrap().0, "broker.exec:r1:again");
}

#[test_id(tntghuh)]
#[test]
fn a_run_that_failed_is_not_asked_again_by_itself_and_an_event_on_another_stream_wakes_nothing() {
    let store = Arc::new(Requests::default());
    *store.queued.lock().unwrap() = vec![json!({"id": "r1", "bound_ms": 1_000})];
    let (stream, tick) = boot(&registered().0);
    let mut rig = TaskRig::new(1, registered().1)
        .unwrap()
        .with_facts(store)
        .double(RUN, |_| Err("worker-host exited".into()));
    rig.tick(stream, tick.clone()).unwrap();
    rig.advance(10 * 60_000).unwrap();
    assert_eq!(runs(&rig).len(), 1, "{:?}", rig.requested());
    rig.deliver("watch.mend", tick).unwrap();
    assert_eq!(runs(&rig).len(), 1);
}
