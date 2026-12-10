//! `open-children` through the scheduler's own call path: the row composed from its declaration,
//! the engine reading a served `spira-lc` store of real rows, the label it asks for on a parent
//! with an open child, and the prefixes the store records being the declared reads.

use std::sync::Arc;

use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::{reads_against_declared, registration, ContentFacts};

const DECLARATION: &str = include_str!("../task.toml");
const LABEL: &str = "sentinel-pass.content_label";

#[test_id(txntybq)]
#[test]
fn a_ready_parent_with_a_ready_child_is_labelled_and_the_store_records_only_the_declared_reads() {
    let store = LcStore::serving("open-children-it");
    store.ok(&["create-bead", "sp-parent", "--repo", "spira", "--ready"]);
    store.ok(&["create-bead", "sp-child", "--repo", "spira", "--ready"]);
    let (declared, reg) = registration::<deciders::open_children::Decide>(
        DECLARATION,
        &[
            ("SPIRA_SCOPE_LABEL", "spira-test"),
            ("SPIRA_OPEN_CHILDREN_LABEL", "has-open-children"),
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
            beads: r#"[{"id":"sp-parent","labels":["spira-test"]},
                       {"id":"sp-child","labels":["spira-test"],"parent":"sp-parent"}]"#
                .into(),
            claimable: String::new(),
            by_id: None,
            by_parent: None,
            live: None,
        }))
        .double(LABEL, |_| Ok(String::new()));
    rig.tick(stream, tick).expect("the tick runs");
    let asked = rig.requested();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0].key, "sp-parent:has-open-children:add");
    let input: serde_json::Value = serde_json::from_str(&asked[0].input).unwrap();
    assert_eq!(
        input,
        serde_json::json!({"id":"sp-parent","label":"has-open-children","op":"add"})
    );
    let (read, declared) = reads_against_declared(&store, &declared);
    assert_eq!(read, declared);
}
