//! `landing-start` through the scheduler's own call path: the row composed from its declaration,
//! the live rows fetched from a served `spira-lc` store holding a real CERTIFIED row, and the
//! `source-disk` program answered by its double.

use std::collections::BTreeSet;
use std::sync::Arc;

use deciders::landing_start::{Seen, FACT, PROGRAM, START};
use runtime::taskrig::TaskRig;
use runtime_host::facts::StoreFacts;
use testkit::lc_store::LcStore;

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");
const TIP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn certified(store: &LcStore) {
    let event = |expect: &str, version: u32, kind: &str| {
        store.ok(&[
            "event", "bead", "sp-c", "--expect", expect, "--version", &version.to_string(),
            "--actor", "t", "--kind", kind,
        ]);
    };
    store.ok(&["create-bead", "sp-c", "--repo", "spira", "--ready"]);
    event(
        "READY",
        0,
        r#"{"Claim":{"holder":"dwarf-1","lease_until":4102444800,"persona":"builder"}}"#,
    );
    event("WORKING", 1, &format!(r#"{{"Submit":{{"tip":"{TIP}"}}}}"#));
    event(
        "SUBMITTED",
        2,
        &format!(r#"{{"GatePass":{{"tip":"{TIP}","gate_key":"k"}}}}"#),
    );
}

fn idle() -> String {
    serde_json::to_string(&Seen {
        world_running: true,
        age_secs: Some(60),
        ..Seen::default()
    })
    .unwrap()
}

#[test_id(tv9ujb1)]
#[test]
fn a_certified_row_with_the_unit_idle_asks_for_the_landing_start_once_and_reads_only_what_the_declaration_names(
) {
    let store = LcStore::serving("landing-start-it");
    certified(&store);
    let (declared, reg) = registration::<deciders::landing_start::Decide>(
        DECLARATION,
        &[
            ("SPIRA_LAND_MAXSEC", "4321"),
            ("SPIRA_LANDING_LOG_CAP_MB", "7"),
            ("SPIRA_LANDING_LOG_KEEP", "3"),
        ],
    );
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(&format!("{PROGRAM}.{FACT}"), |_| Ok(idle()))
        .double(START, |_| Ok("started".into()));
    rig.tick(stream, tick).expect("the tick runs");
    let asked: Vec<_> = rig.requested().iter().filter(|q| q.name == START).cloned().collect();
    assert_eq!(asked.len(), 1, "{:?}", rig.requested());
    let input: serde_json::Value = serde_json::from_str(&asked[0].input).unwrap();
    assert_eq!(
        input,
        serde_json::json!({"max_secs": 4321, "log_cap_mb": 7, "log_keep": 3})
    );
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    let read: BTreeSet<&str> = read["landing-start"]
        .as_array()
        .unwrap_or_else(|| panic!("no read recorded under landing-start: {read}"))
        .iter()
        .filter_map(|p| p.as_str())
        .collect();
    let declared: BTreeSet<&str> = declared.reads.iter().map(String::as_str).collect();
    assert_eq!(read, declared);
}
