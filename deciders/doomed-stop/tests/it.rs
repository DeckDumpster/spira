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
const TIP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn event(store: &LcStore, id: &str, expect: &str, version: u32, kind: &str) {
    store.ok(&[
        "event", "bead", id, "--expect", expect, "--version", &version.to_string(), "--actor", "t",
        "--kind", kind,
    ]);
}

/// `sp-prereq` submitted at `TIP` and found red by a round; `sp-doomed` working stacked on it.
fn doomed_stack(store: &LcStore) {
    let claim = r#"{"Claim":{"holder":"dwarf-1","lease_until":4102444800,"persona":"builder"}}"#;
    store.ok(&["create-bead", "sp-prereq", "--repo", "spira", "--ready"]);
    event(store, "sp-prereq", "READY", 0, claim);
    event(store, "sp-prereq", "WORKING", 1, &format!(r#"{{"Submit":{{"tip":"{TIP}"}}}}"#));
    event(
        store,
        "sp-prereq",
        "SUBMITTED",
        2,
        &format!(r#"{{"GatePass":{{"tip":"{TIP}","gate_key":"k"}}}}"#),
    );
    store.ok(&["create-bead", "sp-doomed", "--repo", "spira", "--ready"]);
    let stacked = format!(
        r#"{{"Claim":{{"holder":"dwarf-2","lease_until":4102444800,"persona":"builder","stack":{{"sp-prereq":"{TIP}"}},"stack_depth":1,"stack_max_depth":4}}}}"#
    );
    event(store, "sp-doomed", "READY", 0, &stacked);
    event(store, "sp-prereq", "CERTIFIED", 3, r#""Deliver""#);
    event(
        store,
        "sp-prereq",
        "IN_DELIVERY",
        4,
        &format!(r#"{{"Requeued":{{"tip":"{TIP}","red":true,"cause":null}}}}"#),
    );
}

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

#[test_id(t4fyo6p)]
#[test]
fn a_working_row_stacked_on_a_prerequisite_a_gate_found_red_is_asked_to_stop_through_the_store() {
    let store = LcStore::serving("doomed-stop-it-red");
    doomed_stack(&store);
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
    let asked = rig.requested();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0].key, format!("sp-doomed:sp-prereq:{TIP}"));
    let input: serde_json::Value = serde_json::from_str(&asked[0].input).unwrap();
    assert_eq!(
        (input["id"].as_str(), input["label"].as_str(), input["cause"].as_str()),
        (Some("sp-doomed"), Some("sp-prereq"), Some(TIP))
    );
}
