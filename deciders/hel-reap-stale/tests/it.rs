//! `hel.reap_stale` through the scheduler's own call path: the row composed from its declaration,
//! the engine fetching the rows of the listed trees from a served `spira-lc` store under the
//! task's name, and the host program's `observe` answered by its double.

use std::sync::{Arc, Mutex};

use deciders::hel_reap_stale::{Decide, Listing, ObserveIn, Snapshot, STATES};
use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::registration_with_row;

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const OBSERVE: &str = "hel.reap_stale.observe";

fn rig(store: &LcStore, seen: Arc<Mutex<Vec<ObserveIn>>>) -> (TaskRig, &'static str, runtime::event::EventKind) {
    let (_, reg, (stream, tick)) = registration_with_row::<Decide>(
        DECLARATION,
        ROW,
        &[
            ("SPIRA_RUNTIME_HEL_REAP_STALE_SECS", "600"),
            ("SPIRA_RUNTIME_HEL_REAP_STALE_IDLE_HOURS", "24"),
            ("SPIRA_RUN", "/run/elsewhere"),
            ("SPIRA_REAPLOG", "/run/elsewhere/reap.log"),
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
    let seen = Arc::new(Mutex::new(vec![]));
    let (mut rig, stream, tick) = rig(&store, seen.clone());
    rig.tick(stream, tick).expect("the tick wakes the task");
    for _ in 0..3 {
        rig.advance(1_000).expect("the settled wake runs");
    }
    let asked = seen.lock().unwrap().clone();
    assert_eq!(asked.first(), Some(&ObserveIn { rows: None }), "{asked:?}");
    assert!(
        asked.iter().any(|a| a.rows.is_some()),
        "the second ask carries the rows read for {STATES}: {asked:?}"
    );
    assert!(rig.requested().iter().all(|q| q.name == OBSERVE));
}
