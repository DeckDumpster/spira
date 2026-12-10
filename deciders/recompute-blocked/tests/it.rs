//! `recompute-blocked` through the scheduler's own call path: the row composed from its
//! declaration, the engine reading a served `spira-lc` store of real rows, the request it makes
//! for a starved plan, and the prefixes the store records being the declared reads.

use std::sync::Arc;

use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::{reads_and_undeclared, registration, ContentFacts};

const DECLARATION: &str = include_str!("../task.toml");
const RECOMPUTE: &str = "sentinel-pass.recompute_blocked";

#[test_id(t7z5i0d)]
#[test]
fn a_plan_whose_ready_rows_the_claim_view_calls_blocked_is_asked_to_recompute_and_reads_only_what_is_declared(
) {
    let store = LcStore::serving("recompute-blocked-it");
    store.ok(&["create-bead", "sp-a", "--repo", "spira", "--ready"]);
    store.ok(&["create-bead", "sp-b", "--repo", "spira", "--ready"]);
    let (declared, reg) = registration::<deciders::recompute_blocked::Decide>(
        DECLARATION,
        &[
            ("SPIRA_SCOPE_LABEL", "spira-test"),
            ("SPIRA_SKIP_RECLAIM", "0"),
        ],
    );
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(ContentFacts {
            store: StoreFacts {
                lc_socket: store.socket().to_path_buf(),
                bound: FETCH_BOUND,
            },
            beads: r#"[{"id":"sp-a","labels":["spira-test","plan"]},{"id":"sp-b","labels":["spira-test","plan"]}]"#
                .into(),
            claimable: r#"{"content_error":null,"beads":[
                {"bead_id":"sp-a","verdict":"blocked","blocker":"sp-z","content":{"labels":["spira-test","plan"]}}]}"#
                .into(),
            by_id: None,
            by_parent: None,
            live: None,
        }))
        .double(RECOMPUTE, |_| Ok(String::new()));
    rig.tick(stream, tick).expect("the tick runs");
    let asked: Vec<_> = rig.requested().iter().filter(|q| q.name == RECOMPUTE).collect();
    assert_eq!(asked.len(), 1, "{:?}", rig.requested());
    assert!(asked[0].key.starts_with("recompute:"), "{}", asked[0].key);
    let (read, undeclared) = reads_and_undeclared(&store, &declared);
    assert!(!read.is_empty(), "no read recorded under {}", declared.name);
    assert_eq!(undeclared, Vec::<String>::new());
}
