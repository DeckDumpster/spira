//! `dead-holder-reclaim` through the scheduler's own call path: the row composed from its
//! declaration, the engine reading the live rows from a served `spira-lc` store, the source
//! program answered by its double, and the writes it asks for run on that store.

use std::sync::Arc;

use deciders::sentinel_wire::{Liveness, LIVENESS_READ};
use runtime::event::EventKind;
use runtime::taskrig::TaskRig;
use runtime_host::facts::{store_call, StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");
const STOP: &str = "sentinel-pass.stop_holder";

/// A WORKING row held by `dwarf-1`.
fn working(store: &LcStore, id: &str) {
    store.ok(&["create-bead", id, "--repo", "spira", "--ready"]);
    let claim = r#"{"Claim":{"holder":"dwarf-1","lease_until":4102444800,"persona":"builder"}}"#;
    store.ok(&[
        "event", "bead", id, "--expect", "READY", "--version", "0", "--actor", "t", "--kind", claim,
    ]);
}

fn rig(store: &LcStore, alive: bool) -> (TaskRig, &'static str, EventKind) {
    let (declared, reg) = registration::<deciders::dead_holder_reclaim::Decide>(
        DECLARATION,
        &[
            ("SPIRA_RECLAIM_GRACE_SECS", "10800"),
            ("SPIRA_SKIP_RECLAIM", "0"),
        ],
    );
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let socket = store.socket().to_path_buf();
    let rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: socket.clone(),
            bound: FETCH_BOUND,
        }))
        .double(LIVENESS_READ, move |_| {
            Ok(serde_json::to_string(&Liveness {
                holder_alive: [("sp-w".to_string(), alive)].into(),
                session_gone: [("dwarf-1".to_string(), true)].into(),
                ..Liveness::default()
            })
            .unwrap())
        })
        .double("store.call", move |input| store_call(&socket, FETCH_BOUND, input))
        .double(STOP, |_| Ok("stopped".into()));
    (rig, stream, tick)
}

fn argvs(rig: &TaskRig) -> Vec<Vec<String>> {
    rig.requested()
        .iter()
        .filter(|q| q.name == "store.call")
        .filter_map(|q| decider::store_argv(&q.input))
        .collect()
}

#[test_id(tgpw0ez)]
#[test]
fn a_working_row_whose_holder_the_source_reports_dead_is_reclaimed_by_one_event_and_a_reclaimed_fact() {
    let store = LcStore::serving("dead-holder-reclaim-it");
    working(&store, "sp-w");
    let (mut rig, stream, tick) = rig(&store, false);
    rig.tick(stream, tick).expect("the tick runs");
    rig.advance(0).expect("the source's answer is decided on");
    let events: Vec<_> = argvs(&rig)
        .into_iter()
        .filter(|a| a.first().map(String::as_str) == Some("event"))
        .collect();
    assert_eq!(events.len(), 1, "{:?}", rig.requested());
    assert_eq!(events[0][2], "sp-w");
    assert_eq!(events[0].last().map(String::as_str), Some("\"HolderDead\""));
    let shown: serde_json::Value = serde_json::from_str(&store.ok(&["show", "sp-w"])).unwrap();
    assert_ne!(shown["bead"]["state"], "WORKING", "{shown}");
    assert!(
        store.ok(&["fact", "list", "sp-w"]).contains("reclaimed"),
        "the reclaimed fact is in the store"
    );
}

#[test_id(tx3h4n2)]
#[test]
fn a_working_row_whose_holder_the_source_reports_alive_is_asked_to_stop_and_left_in_the_store() {
    let store = LcStore::serving("dead-holder-reclaim-it-alive");
    working(&store, "sp-w");
    let (mut rig, stream, tick) = rig(&store, true);
    rig.tick(stream, tick).expect("the tick runs");
    rig.advance(0).expect("the source's answer is decided on");
    assert!(argvs(&rig).is_empty(), "{:?}", rig.requested());
    let stops: Vec<_> = rig.requested().iter().filter(|q| q.name == STOP).collect();
    assert_eq!(stops.len(), 1, "{:?}", rig.requested());
    let shown: serde_json::Value = serde_json::from_str(&store.ok(&["show", "sp-w"])).unwrap();
    assert_eq!(shown["bead"]["state"], "WORKING");
}
