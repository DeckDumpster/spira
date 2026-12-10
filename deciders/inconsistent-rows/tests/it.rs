//! `inconsistent-rows` through the scheduler's own call path: the row composed from its
//! declaration, the engine reading the live rows from a served `spira-lc` store of real rows, and
//! the prefixes the store records for the read being the declared ones.

use std::sync::Arc;

use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::{reads_against_declared, registration};

const DECLARATION: &str = include_str!("../task.toml");

#[test_id(txlh1pp)]
#[test]
fn a_turn_over_a_store_of_consistent_rows_records_no_finding_and_reads_only_what_the_declaration_names(
) {
    let store = LcStore::serving("inconsistent-rows-it");
    store.claimed("sp-first", 1);
    store.ok(&["create-bead", "sp-second", "--repo", "spira", "--ready"]);
    let (declared, reg) = registration::<deciders::inconsistent_rows::Decide>(DECLARATION, &[]);
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: FETCH_BOUND,
        }));
    rig.tick(stream, tick).expect("the tick runs");
    assert!(rig.requested().is_empty(), "{:?}", rig.requested());
    let carried: Vec<_> = rig
        .journaled()
        .into_iter()
        .filter(|e| e.kind.tag == "inconsistent-rows.state")
        .collect();
    assert!(carried.is_empty(), "{carried:?}");
    let (read, declared) = reads_against_declared(&store, &declared);
    assert_eq!(read, declared);
}
