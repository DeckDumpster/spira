//! `steward-overruled` through the scheduler's own call path: the row composed from its
//! declaration, the engine fetching the facts and the items they are on from a served `spira-lc`
//! store, and running what comes back.

use std::sync::Arc;

use runtime::event::EventKind;
use runtime::taskrig::TaskRig;
use runtime_host::facts::StoreFacts;
use testkit::lc_store::LcStore;

use super::{reads_and_undeclared, registration};

const DECLARATION: &str = include_str!("../task.toml");

fn rig(store: &LcStore) -> (TaskRig, &'static str, EventKind) {
    let (declared, reg) = registration::<deciders::steward_overruled::Decide>(DECLARATION, &[]);
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double("watch.publish", |_| Ok(String::new()));
    (rig, stream, tick)
}

fn returned(store: &LcStore, item: &str) {
    store.ok(&["create-bead", item, "--repo", "spira", "--ready"]);
    store.ok(&[
        "fact",
        "add",
        item,
        "--kind",
        "steward-verdict",
        "--actor",
        "steward",
        "--cause",
        &format!("tip-{item} return\nit skips the helper"),
    ]);
}

#[test_id(tr8wd1x)]
#[test]
fn a_turn_reads_the_returns_and_their_products_from_the_store_and_holds_the_overruled_share() {
    let store = LcStore::serving("steward-overruled-it");
    for n in 0..10 {
        returned(&store, &format!("sp-r{n}"));
    }
    for item in ["sp-r1", "sp-r2"] {
        store.ok(&[
            "fact",
            "add",
            item,
            "--kind",
            "steward-overrule",
            "--actor",
            "pat",
            "--cause",
            &format!("tip-{item} by=pat\nit is right"),
        ]);
    }
    let (mut rig, stream, tick) = rig(&store);
    rig.tick(stream, tick).expect("the tick runs");
    let published: Vec<serde_json::Value> = rig
        .requested()
        .iter()
        .filter(|q| q.name == "watch.publish")
        .map(|q| serde_json::from_str(&q.input).expect("a publish input is json"))
        .collect();
    assert_eq!(published.len(), 1, "{published:?}");
    assert_eq!(published[0]["prefix"], "watch/steward-overruled");
    let line = published[0]["set"]["spira"]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(
        line.contains("sp-r1") && line.contains("sp-r2"),
        "{published:?}"
    );
}

#[test_id(tn3mtpg)]
#[test]
fn every_store_read_a_turn_makes_is_declared_and_only_facts_wake_the_row() {
    let store = LcStore::serving("steward-overruled-it-reads");
    returned(&store, "sp-r0");
    let (mut rig, stream, tick) = rig(&store);
    rig.tick(stream, tick).expect("the tick runs");
    let declared = task_declaration::parse(DECLARATION).expect("the declaration parses");
    let (read, undeclared) = reads_and_undeclared(&store, &declared);
    assert!(
        read.contains(&"lifecycle/".to_string()),
        "the store recorded no lifecycle/ read under {}: {read:?}",
        declared.name
    );
    assert_eq!(
        undeclared,
        Vec::<String>::new(),
        "{} read these store prefixes and its task.toml names none of them as a wake or a read",
        declared.name
    );
    assert_eq!(
        declared.wakes,
        ["facts/"],
        "what the row only looks at wakes nothing"
    );
}
