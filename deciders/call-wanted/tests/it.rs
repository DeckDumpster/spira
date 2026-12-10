//! `call-wanted` through the scheduler's own call path: the row composed from its declaration, the
//! engine reading the claim view from a served `spira-lc` store of real rows, the `call.wanted` it
//! emits for `sentinel-call`, and the prefixes the store records for the read being the declared ones.

use std::sync::Arc;

use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::{reads_and_undeclared, registration, ContentFacts};

const DECLARATION: &str = include_str!("../task.toml");

fn turn(store: &LcStore, claimable: &str) -> (TaskRig, task_declaration::Declaration) {
    let (declared, reg) = registration::<deciders::call_wanted::Decide>(
        DECLARATION,
        &[("SPIRA_SCOPE_LABEL", "spira-test")],
    );
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(ContentFacts {
            store: StoreFacts {
                lc_socket: store.socket().to_path_buf(),
                bound: FETCH_BOUND,
            },
            beads: String::new(),
            claimable: claimable.to_string(),
            by_id: None,
            by_parent: None,
            live: None,
        }));
    rig.tick(stream, tick).expect("the tick runs");
    (rig, declared)
}

fn called(rig: &TaskRig) -> Vec<String> {
    rig.journaled()
        .iter()
        .filter(|e| e.kind.tag == "call.wanted")
        .map(|e| e.kind.body.clone())
        .collect()
}

#[test_id(tkpcut1)]
#[test]
fn a_plan_bead_the_claim_view_calls_claimable_wakes_the_call_and_the_store_records_only_the_declared_reads(
) {
    let store = LcStore::serving("call-wanted-it");
    store.ok(&["create-bead", "sp-ready", "--repo", "spira", "--ready"]);
    let claimable = r#"{"content_error":null,"beads":[
        {"bead_id":"sp-ready","verdict":"claimable","content":{"labels":["spira-test","plan"]}}]}"#;
    let (rig, declared) = turn(&store, claimable);
    assert_eq!(called(&rig), [r#"{"plan_ready":1}"#]);
    let (read, undeclared) = reads_and_undeclared(&store, &declared);
    assert!(!read.is_empty(), "no read recorded under {}", declared.name);
    assert_eq!(undeclared, Vec::<String>::new());
}

#[test_id(t0c6sh2)]
#[test]
fn a_claim_view_with_no_plan_bead_claimable_wakes_no_one() {
    let store = LcStore::serving("call-wanted-it-none");
    store.ok(&["create-bead", "sp-ready", "--repo", "spira", "--ready"]);
    let (rig, _) = turn(&store, r#"{"content_error":null,"beads":[]}"#);
    assert!(called(&rig).is_empty());
}
