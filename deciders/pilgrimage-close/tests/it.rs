//! `pilgrimage-close` through the scheduler's own call path: the row composed from its
//! declaration, the engine reading a served `spira-lc` store of real rows, the epic's children by
//! id and the branches `source-disk` publishes, the close it asks for once, and the prefixes the
//! store records being the declared reads.

use std::sync::Arc;

use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::{reads_against_declared, registration, ContentFacts};

const DECLARATION: &str = include_str!("../task.toml");
const BRANCHES: &str = "source-disk.push-branches.read";
const CLOSE: &str = "sentinel-pass.pilgrimage_close";

#[test_id(tz5jfzg)]
#[test]
fn an_epic_whose_closed_children_the_open_list_omits_is_closed_once_after_they_and_their_rows_are_asked_for() {
    let store = LcStore::serving("pilgrimage-close-it");
    store.claimed("sp-unrelated", 1);
    let (declared, reg) = registration::<deciders::pilgrimage_close::Decide>(
        DECLARATION,
        &[
            ("SPIRA_EPIC_LABELS", "spira-test"),
            ("SPIRA_DEFAULT_WATCHERS", "watcher"),
            ("SPIRA_OPERATOR_ACTOR", "operator"),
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
            beads: r#"[{"id":"sp-e","title":"The epic","issue_type":"epic","status":"open","labels":["spira-test"]}]"#
                .into(),
            by_parent: Some(
                r#"[{"id":"sp-a","parent":"sp-e","status":"closed"},{"id":"sp-b","parent":"sp-e","status":"closed"}]"#
                    .into(),
            ),
            claimable: String::new(),
            live: None,
            by_id: Some(
                r#"[{"bead_id":"sp-a","state":"LANDED"},{"bead_id":"sp-b","state":"LANDED"}]"#.into(),
            ),
        }))
        .double(BRANCHES, |_| Ok(r#"{"branches":{}}"#.into()))
        .double(CLOSE, |_| Ok(String::new()));
    let closes = |rig: &TaskRig| rig.requested().iter().filter(|q| q.name == CLOSE).count();
    rig.tick(stream, tick.clone()).expect("the tick runs");
    assert_eq!(closes(&rig), 0, "the epic's children are asked for first");
    for _ in 0..3 {
        rig.advance(1_000).expect("the next turn runs");
    }
    let asked: Vec<_> = rig.requested().iter().filter(|q| q.name == CLOSE).collect();
    assert_eq!(asked.len(), 1, "{:?}", rig.requested());
    assert_eq!(asked[0].key, "sp-e");
    let input: serde_json::Value = serde_json::from_str(&asked[0].input).unwrap();
    assert_eq!(input["subject"], "PILGRIMAGE COMPLETE — sp-e: The epic");
    assert_eq!(input["subscribers"], serde_json::json!(["watcher"]));
    let (read, declared) = reads_against_declared(&store, &declared);
    assert_eq!(read, declared);
}
