//! `landing-stale` through the scheduler's own call path: the row composed from its declaration,
//! the live rows fetched from a served `spira-lc` store holding a real CERTIFIED row, and the
//! `source-disk` program answered by its double with a landing that ended long ago.

use std::sync::Arc;

use deciders::landing_start::{Seen, FACT, PROGRAM};
use deciders::landing_stale::{Escalation, ASK};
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

#[test_id(tq1md4s)]
#[test]
fn a_certified_row_with_a_landing_idle_past_the_limit_asks_once() {
    let store = LcStore::serving("landing-stale-it");
    certified(&store);
    let (declared, reg) = registration::<deciders::landing_stale::Decide>(
        DECLARATION,
        &[
            ("SPIRA_LAND_STALE", "600"),
            ("SPIRA_LAND_ESCALATE_EVERY", "3600"),
        ],
    );
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let stale = serde_json::to_string(&Seen {
        world_running: true,
        age_secs: Some(9_000),
        log_tail: "boom".into(),
        ..Seen::default()
    })
    .unwrap();
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(&format!("{PROGRAM}.{FACT}"), move |_| Ok(stale.clone()))
        .double(ASK, |_| Ok("asked".into()));
    rig.tick(stream, tick).expect("the tick runs");
    let asked: Vec<_> = rig.requested().iter().filter(|q| q.name == ASK).cloned().collect();
    assert_eq!(asked.len(), 1, "{:?}", rig.requested());
    let ask: Escalation = serde_json::from_str(&asked[0].input).unwrap();
    assert!(ask.subject.contains("9000s") && ask.text.ends_with("boom\n"), "{ask:?}");
}
