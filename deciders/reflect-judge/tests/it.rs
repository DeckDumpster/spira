//! `reflect-judge` through the scheduler's own call path: the row composed from its declaration,
//! the engine reading a served `spira-lc` store of real rows, the judgement it asks for on a stuck
//! plan once inside the cooldown, and the prefixes the store records being the declared reads.

use std::sync::Arc;

use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::{reads_and_undeclared, registration, ContentFacts};

const DECLARATION: &str = include_str!("../task.toml");
const REFLECT: &str = "sentinel-pass.reflect";

#[test_id(tq0tcph)]
#[test]
fn a_stuck_plan_is_judged_once_with_its_open_beads_and_the_store_records_only_the_declared_reads() {
    let store = LcStore::serving("reflect-judge-it");
    store.ok(&["create-bead", "sp-a", "--repo", "spira", "--ready"]);
    store.ok(&["create-bead", "sp-b", "--repo", "spira", "--ready"]);
    let (declared, reg) = registration::<deciders::reflect_judge::Decide>(
        DECLARATION,
        &[
            ("SPIRA_SCOPE_LABEL", "spira-test"),
            ("SPIRA_SKIP_RECLAIM", "0"),
            ("SPIRA_INFERENCE_EVERY", "7200"),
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
            claimable: r#"{"content_error":null,"beads":[]}"#.into(),
            by_id: None,
            by_parent: None,
            live: None,
        }))
        .double(REFLECT, |_| Ok(String::new()));
    rig.tick(stream, tick.clone()).expect("the tick runs");
    let judged = |rig: &TaskRig| rig.requested().iter().filter(|q| q.name == REFLECT).count();
    assert_eq!(judged(&rig), 1, "{:?}", rig.requested());
    let input: serde_json::Value = serde_json::from_str(&rig.requested()[0].input).unwrap();
    assert_eq!(input, serde_json::json!({"ids":["sp-a","sp-b"]}));
    rig.advance(3_600_000).expect("an hour passes");
    rig.tick(stream, tick).expect("the tick runs again");
    assert_eq!(judged(&rig), 1, "{:?}", rig.requested());
    let (read, undeclared) = reads_and_undeclared(&store, &declared);
    assert!(!read.is_empty(), "no read recorded under {}", declared.name);
    assert_eq!(undeclared, Vec::<String>::new());
}
