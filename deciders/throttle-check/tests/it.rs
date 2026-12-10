//! `throttle-check` through the scheduler's own call path: the engine fetching the declared store
//! reads from a served `spira-lc` store, handing them to the decider with the declared config keys'
//! values, and the source program asked what the rows need.

use std::sync::{Arc, Mutex};

use deciders::sentinel_wire::{QueueAsk, QueueSeen, ALARM, QUEUE_READ, THROTTLE};
use runtime::taskrig::TaskRig;
use runtime_host::facts::StoreFacts;
use testkit::lc_store::LcStore;

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");

fn rig(
    store: &LcStore,
    asks: &Arc<Mutex<Vec<QueueAsk>>>,
) -> (TaskRig, &'static str, runtime::event::EventKind) {
    let (declared, reg) = registration::<deciders::throttle_check::Decide>(
        DECLARATION,
        &[
            ("SPIRA_QUEUE_THROTTLE_DEPTH_AT", "7"),
            ("SPIRA_QUEUE_THROTTLE_RELEASE_AT", "3"),
            ("SPIRA_QUEUE_THROTTLE_STALL_MINS", "45"),
            ("SPIRA_QUEUE_THROTTLE_OVERRIDE", "on"),
        ],
    );
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let asks = asks.clone();
    let rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(QUEUE_READ, move |input| {
            asks.lock()
                .unwrap()
                .push(serde_json::from_str(input).expect("the ask is json"));
            Ok(serde_json::to_string(&QueueSeen {
                rows: vec![],
                stamped: false,
                noted: vec![],
                holders: vec![],
                lock_files: 0,
            })
            .unwrap())
        })
        .double(ALARM, |_| Ok(String::new()))
        .double(THROTTLE, |_| Ok(String::new()));
    (rig, stream, tick)
}

#[test_id(tphfoxl)]
#[test]
fn a_turn_over_an_empty_queue_asks_the_source_about_the_rows_the_store_gave_and_writes_nothing() {
    let store = LcStore::serving("throttle-check-it");
    let asks = Arc::new(Mutex::new(vec![]));
    let (mut rig, stream, tick) = rig(&store, &asks);
    rig.tick(stream, tick).expect("the tick runs");
    let asked = asks.lock().unwrap().clone();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].rows.is_empty(), "{asked:?}");
    let writes = rig
        .requested()
        .iter()
        .filter(|q| q.name == ALARM || q.name == THROTTLE)
        .count();
    assert_eq!(writes, 0);
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    assert!(read["throttle-check"].is_array(), "{read}");
}
