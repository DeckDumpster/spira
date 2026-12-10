//! `lifecycle.section` through the scheduler's own call path: a turn of its row asks the store to
//! publish, the row's runner makes the call against a served `spira-lc` store, and the store's
//! `Lifecycle/all` section is there afterwards.

#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeMap;

use runtime::taskrig::TaskRig;
use spira_store::lc_call::LcClient;
use tasks_reconcile::reconcile_section as section;
use testkit::lc_store::LcStore;

fn pinned() -> BTreeMap<String, String> {
    BTreeMap::from([(section::CADENCE_KEY.to_string(), "45".to_string())])
}

#[test_id(tjdt853)]
#[test]
fn a_turn_publishes_the_lifecycle_section_in_the_store_it_was_served_from() {
    let store = LcStore::serving("lifecycle-section-it");
    let socket = store.socket().to_path_buf();
    let mut rig = TaskRig::new(1, section::registration(&pinned()))
        .expect("the row boots")
        .double(section::PUBLISH, move |_| {
            section::publish(&LcClient::socket(socket.clone()))
        });
    let held = || -> usize {
        let listed: serde_json::Value =
            serde_json::from_str(&store.ok(&["section", "list"])).expect("the list is json");
        listed["sections"].as_array().map_or(0, Vec::len)
    };
    assert_eq!(
        held(),
        0,
        "the served store holds no section before the turn"
    );
    let (_, stream, tick) = section::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let asked: Vec<&str> = rig.requested().iter().map(|q| q.name.as_str()).collect();
    assert_eq!(asked, [section::PUBLISH]);
    assert_eq!(held(), 1, "the turn's publish wrote the section");
    let got: serde_json::Value =
        serde_json::from_str(&store.ok(&["section", "get", "Lifecycle/all"]))
            .expect("the section is json");
    assert_eq!(got["section"]["metadata"]["owner"], "spira-lc", "{got}");
}
