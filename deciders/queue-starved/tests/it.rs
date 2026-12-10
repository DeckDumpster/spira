//! `queue-starved` through the scheduler's own call path: the row composed from its declaration,
//! the engine reading a served `spira-lc` store of real rows and the markers `source-disk`
//! publishes, the incident event it asks for once, and the prefixes the store records being the
//! declared reads.

use std::sync::Arc;

use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::{reads_against_declared, registration, ContentFacts};

const DECLARATION: &str = include_str!("../task.toml");
const MARKERS: &str = "source-disk.stack-conflicts.read";
const INCIDENT: &str = "sentinel-pass.incident_event";

#[test_id(t4tpysx)]
#[test]
fn a_queue_of_ten_ready_rows_three_held_is_one_starved_event_and_the_store_records_only_the_declared_reads(
) {
    let store = LcStore::serving("queue-starved-it");
    for n in 0..10 {
        let id = format!("sp-{n}");
        store.ok(&["create-bead", &id, "--repo", "spira", "--ready"]);
        if n < 3 {
            store.ok(&["hold", &id, "ask", "waiting on the operator", "operator"]);
        }
    }
    let (declared, reg) = registration::<deciders::queue_starved::Decide>(DECLARATION, &[]);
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
            live: None,
        }))
        .double(MARKERS, |_| Ok(r#"{"report_secs":3600,"markers":{}}"#.into()))
        .double(INCIDENT, |_| Ok(String::new()));
    rig.tick(stream, tick).expect("the tick runs");
    let asked: Vec<_> = rig.requested().iter().filter(|q| q.name == INCIDENT).collect();
    assert_eq!(asked.len(), 1, "{:?}", rig.requested());
    let input: serde_json::Value = serde_json::from_str(&asked[0].input).unwrap();
    assert_eq!(input["kind"], "queue.starved");
    assert_eq!(
        input["subject"],
        "3 of 10 READY beads are held — the builder queue is starved"
    );
    let (read, declared) = reads_against_declared(&store, &declared);
    assert_eq!(read, declared);
}
