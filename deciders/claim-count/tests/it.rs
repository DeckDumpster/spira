//! `claim-count` through the scheduler's own call path: the row composed from its declaration, the
//! engine fetching the live list from a served `spira-lc` store, handing it to the decider with
//! the declared config keys' values, and running what comes back.

use std::sync::Arc;

use runtime::event::EventKind;
use runtime::taskrig::TaskRig;
use runtime_host::facts::StoreFacts;
use testkit::lc_store::LcStore;

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");

fn rig(store: &LcStore, every: &str) -> (TaskRig, &'static str, EventKind) {
    let (declared, reg) = registration::<deciders::claim_count::Decide>(
        DECLARATION,
        &[
            ("SPIRA_RUNTIME_CLAIM_COUNT_SECS", "90"),
            ("SPIRA_CLAIM_PAGE_EVERY", every),
        ],
    );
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

fn held(rig: &TaskRig) -> Vec<serde_json::Value> {
    rig.requested()
        .iter()
        .filter(|q| q.name == "watch.publish")
        .map(|q| serde_json::from_str(&q.input).expect("a publish input is json"))
        .collect()
}

#[test_id(tr8w5hn)]
#[test]
fn a_turn_holds_the_item_at_the_declared_count_and_the_store_records_the_read_the_declaration_names(
) {
    let store = LcStore::serving("claim-count-it");
    store.claimed("sp-first", 4);
    store.claimed("sp-second", 3);
    let (mut rig, stream, tick) = rig(&store, "4");
    rig.tick(stream, tick).expect("the tick runs");
    let published = held(&rig);
    assert_eq!(published.len(), 1, "{published:?}");
    let set: Vec<&str> = published[0]["set"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        (published[0]["prefix"].as_str(), set),
        (Some("watch/claim-count"), vec!["sp-first"]),
        "{published:?}"
    );
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    let prefixes: Vec<&str> = read["claim-count"]
        .as_array()
        .unwrap_or_else(|| panic!("no read recorded under claim-count: {read}"))
        .iter()
        .filter_map(|p| p.as_str())
        .collect();
    assert!(prefixes.contains(&"lifecycle/"), "{read}");
}

#[test_id(tg5b2ju)]
#[test]
fn the_count_that_holds_an_item_is_the_value_of_the_key_the_declaration_names() {
    let store = LcStore::serving("claim-count-it-config");
    store.claimed("sp-first", 4);
    store.claimed("sp-second", 3);
    let (mut rig, stream, tick) = rig(&store, "3");
    rig.tick(stream, tick).expect("the tick runs");
    let set: Vec<String> = held(&rig)[0]["set"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(set, ["sp-first", "sp-second"]);
}
