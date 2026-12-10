//! `inconsistent-rows` through the scheduler's own call path: the row composed from its
//! declaration, the engine reading the live rows from a served `spira-lc` store of real rows, and
//! the prefixes the store records for the read being the declared ones.

use std::sync::Arc;

use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::{reads_against_declared, registration, ContentFacts};

const DECLARATION: &str = include_str!("../task.toml");

const ROWS: &str = r#"[
    {"bead_id":"sp-first","state":"WORKING"},
    {"bead_id":"sp-second","state":"READY","holder":"dwarf-1"},
    {"bead_id":"sp-third","state":"SUBMITTED","holder":"dwarf-2"}]"#;

#[test_id(txlh1pp)]
#[test]
fn a_working_row_with_no_holder_and_a_ready_row_with_one_are_carried_as_findings_once() {
    let store = LcStore::serving("inconsistent-rows-it");
    store.claimed("sp-unrelated", 1);
    let (declared, reg) = registration::<deciders::inconsistent_rows::Decide>(DECLARATION, &[]);
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(ContentFacts {
            store: StoreFacts {
                lc_socket: store.socket().to_path_buf(),
                bound: FETCH_BOUND,
            },
            beads: "[]".into(),
            claimable: String::new(),
            by_id: None,
            by_parent: None,
            live: Some(ROWS.into()),
        }));
    rig.tick(stream, tick).expect("the tick runs");
    assert!(rig.requested().is_empty(), "{:?}", rig.requested());
    let carried: Vec<_> = rig
        .journaled()
        .into_iter()
        .filter(|e| e.kind.tag == "inconsistent-rows.state")
        .collect();
    assert_eq!(carried.len(), 1, "{carried:?}");
    let body = format!("{:?}", carried[0]);
    assert!(body.contains("sp-first") && body.contains("WORKING with no holder"), "{body}");
    assert!(body.contains("sp-second") && body.contains("READY with a holder still set"), "{body}");
    assert!(!body.contains("sp-third"), "a submitted row keeps its holder: {body}");
    let (read, declared) = reads_against_declared(&store, &declared);
    assert_eq!(read, declared);
}

/// The planted rows on the first fetch, the store's own after it.
struct PlantedThenServed {
    planted: ContentFacts,
    served: StoreFacts,
    fetched: std::sync::atomic::AtomicBool,
}

impl runtime::facts::FactSource for PlantedThenServed {
    fn fetch(&self, task: &str, asks: &[decider::Ask]) -> Result<decider::Facts, String> {
        if self.fetched.swap(true, std::sync::atomic::Ordering::SeqCst) {
            self.served.fetch(task, asks)
        } else {
            self.planted.fetch(task, asks)
        }
    }
}

#[test_id(tub4a67)]
#[test]
fn the_rows_a_served_store_keeps_agree_with_their_holders_and_clear_a_carried_finding() {
    let store = LcStore::serving("inconsistent-rows-it-real");
    store.claimed("sp-working", 1);
    store.ok(&["create-bead", "sp-ready", "--repo", "spira", "--ready"]);
    let (declared, reg) = registration::<deciders::inconsistent_rows::Decide>(DECLARATION, &[]);
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let served = || StoreFacts {
        lc_socket: store.socket().to_path_buf(),
        bound: FETCH_BOUND,
    };
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(PlantedThenServed {
            planted: ContentFacts {
                store: served(),
                beads: "[]".into(),
                claimable: String::new(),
                by_id: None,
                by_parent: None,
                live: Some(ROWS.into()),
            },
            served: served(),
            fetched: Default::default(),
        }));
    rig.tick(stream, tick.clone()).expect("the planted tick runs");
    rig.advance(deciders::sentinel_wire::EVERY_MS).expect("a pass passes");
    rig.tick(stream, tick).expect("the served tick runs");
    let carried: Vec<String> = rig
        .journaled()
        .into_iter()
        .filter(|e| e.kind.tag == "inconsistent-rows.state")
        .map(|e| e.kind.body.clone())
        .collect();
    assert_eq!(carried.len(), 2, "{carried:?}");
    assert!(carried[0].contains("sp-first"), "{carried:?}");
    assert!(!carried[1].contains("sp-"), "{carried:?}");
    let (read, declared) = reads_against_declared(&store, &declared);
    assert_eq!(read, declared);
}
