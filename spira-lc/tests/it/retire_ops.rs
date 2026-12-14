//! `spira-lc retire-ops-items`: the one-time end of the unfinished items of a retired lane.

use testkit::filing_store::FilingStore;

const ACTOR: &str = "release-activation";

fn create(store: &FilingStore, title: &str, labels: &str) -> String {
    let out = store.ok(&[
        "content",
        "create",
        title,
        "--silent",
        "-l",
        labels,
        "-d",
        "## Build\nthe thing",
    ]);
    let id = out.lines().last().expect("an id").trim().to_string();
    store.ok(&["create-bead", &id, "--repo", "demo", "--ready"]);
    id
}

fn json(store: &FilingStore, args: &[&str]) -> serde_json::Value {
    let out = store.ok(args);
    let from = out.find(['[', '{']).expect("json");
    serde_json::from_str(&out[from..]).expect("parses")
}

fn state(store: &FilingStore, id: &str) -> String {
    json(store, &["show", id])["bead"]["state"]
        .as_str()
        .expect("a state")
        .to_string()
}

fn close_reason(store: &FilingStore, id: &str) -> String {
    let shown = json(store, &["content", "show", id, "--json"]);
    let row = shown.as_array().map(|a| a[0].clone()).unwrap_or(shown);
    row["close_reason"].as_str().unwrap_or_default().to_string()
}

#[test_id(tg034i3)]
#[test]
fn the_unfinished_incident_items_are_dropped_once_and_another_personas_is_left_alone() {
    let store = FilingStore::unserved("retire-ops", &[]);
    let one = create(&store, "A unit failed", "incident,spira,repo:demo");
    let two = create(&store, "The store is slow", "incident,spira,repo:demo");
    let mender = create(
        &store,
        "A red suite",
        "incident,mender-failure,spira,repo:demo",
    );
    let before = state(&store, &mender);

    let said = store.ok(&["retire-ops-items", "--actor", ACTOR]);

    for id in [&one, &two] {
        assert_eq!(state(&store, id), "DROPPED", "{said}");
        assert_eq!(close_reason(&store, id), "Ops retired", "{id}");
        let history = store.ok(&["history", id]);
        assert!(history.contains(ACTOR), "{id}: {history}");
    }
    assert_eq!(state(&store, &mender), before);
    assert_eq!(close_reason(&store, &mender), "");

    let again = store.ok(&["retire-ops-items", "--actor", ACTOR]);
    assert!(again.contains("0 item(s) dropped"), "{again}");
}

#[test_id(tng0uml)]
#[test]
fn a_served_store_drops_the_items_its_next_start_finds() {
    let mut store =
        FilingStore::serving_until("retire-ops-served", "retire-ops-items: 0 item(s) dropped");
    let one = create(&store, "A unit failed", "incident,spira,repo:demo");
    let mender = create(
        &store,
        "A red suite",
        "incident,mender-failure,spira,repo:demo",
    );
    let before = state(&store, &mender);
    // The first start found nothing and marked itself done; this box has not retired anything.
    std::fs::remove_file(store.dir().join("run/ops-retired")).expect("the marker");

    store.restart_serve("retire-ops-items: 1 item(s) dropped");

    assert_eq!(state(&store, &one), "DROPPED");
    assert_eq!(close_reason(&store, &one), "Ops retired");
    let history = store.ok(&["history", &one]);
    assert!(history.contains("spira-lc.serve"), "{history}");
    assert_eq!(state(&store, &mender), before);
}
