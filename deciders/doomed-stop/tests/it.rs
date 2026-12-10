//! `doomed-stop` through the scheduler's own call path: the row composed from its declaration, the
//! engine fetching the live rows from a served `spira-lc` store holding real rows, and the
//! prefixes the store records for the read being the ones the declaration names.

use std::collections::BTreeSet;
use std::sync::Arc;

use runtime::taskrig::TaskRig;
use runtime_host::facts::StoreFacts;
use testkit::lc_store::LcStore;

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");

#[test_id(t9k1uer)]
#[test]
fn a_turn_over_a_store_of_real_rows_stops_no_one_and_reads_only_what_the_declaration_names() {
    let store = LcStore::serving("doomed-stop-it");
    store.claimed("sp-first", 1);
    store.claimed("sp-second", 2);
    let (declared, reg) = registration::<deciders::doomed_stop::Decide>(DECLARATION, &[]);
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double("sentinel-pass.stop_doomed", |_| Ok(String::new()));
    rig.tick(stream, tick).expect("the tick runs");
    assert!(rig.requested().is_empty(), "{:?}", rig.requested());
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    let read: BTreeSet<&str> = read["doomed-stop"]
        .as_array()
        .unwrap_or_else(|| panic!("no read recorded under doomed-stop: {read}"))
        .iter()
        .filter_map(|p| p.as_str())
        .collect();
    let declared: BTreeSet<&str> = declared.reads.iter().map(String::as_str).collect();
    assert_eq!(read, declared);
}
