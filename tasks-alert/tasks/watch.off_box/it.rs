//! `watch.off_box` through the scheduler's own call path: its row as the host composes it, the
//! engine fetching `ship-status` from a served `spira-lc` store whose shipper has uploaded
//! nothing, and the ship directory's read answered by a double.

#[macro_use]
extern crate spira_test_id;

use std::sync::Arc;

use decider::Decider;
use runtime::taskrig::TaskRig;
use runtime_host::facts::StoreFacts;
use tasks_alert::watch_off_box as o;
use testkit::lc_store::LcStore;

const MAX_AGE_SECS: &str = "60";
const SHIP_SECS: &str = "1";

fn pinned() -> std::collections::BTreeMap<String, String> {
    o::KEYS
        .iter()
        .map(|k| (k.to_string(), String::new()))
        .chain([
            (o::MAX_AGE_KEY.to_string(), MAX_AGE_SECS.to_string()),
            (o::SNAPSHOT_KEY.to_string(), "3600".to_string()),
            (o::SHIP_KEY.to_string(), SHIP_SECS.to_string()),
        ])
        .collect()
}

/// The served store's head, and when its shipper first saw a revision waiting: `ship-status`
/// asked until it names one.
fn waiting(store: &LcStore) -> (u64, u64) {
    for _ in 0..6000 {
        let said: serde_json::Value =
            serde_json::from_str(&store.ok(&["ship-status"])).expect("ship-status is json");
        if let (Some(head), Some(since)) = (
            said["head"].as_u64(),
            said["oldest_unshipped"]["since_ms"].as_u64(),
        ) {
            return (head, since);
        }
        std::thread::sleep(std::time::Duration::from_millis(5)); // clock-safe: a 30 s hang cap on the served shipper naming a revision waiting
    }
    panic!("the served shipper never named a revision waiting");
}

#[test_id(taz3f2u)]
#[test]
fn a_shipped_revision_older_than_the_stores_head_past_its_bound_holds_the_lag_measured_from_the_head_the_engine_fetched(
) {
    let dest = testkit::TempDir::new("off-box-dest");
    let url = format!("file://{}", dest.path().display());
    let store = LcStore::serving_with(
        "off-box-it",
        &[
            ("SPIRA_LC_BACKUP_URL", url.as_str()),
            ("SPIRA_LC_SHIP_SECS", SHIP_SECS),
            ("SPIRA_LC_SHIP_MAX_AGE_SECS", MAX_AGE_SECS),
        ],
    );
    store.ok(&["create-bead", "sp-a", "--repo", "spira", "--ready"]);
    let (head, since_ms) = waiting(&store);
    let pins = pinned();
    let config = o::Decide::configure(&decider::Values::of(
        pins.iter().map(|(k, v)| (k.as_str(), v.as_str())),
    ))
    .expect("the bounds read");
    let mut rig = TaskRig::new(1, o::registration(&pins))
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(o::OBSERVE, |_| {
            serde_json::to_string(&o::Shipped::Seen {
                shipped: 0,
                shipped_at_ms: 1_000,
                last_error: None,
                oldest_snapshot_ms: None,
            })
            .map_err(|e| e.to_string())
        })
        .double(decider::PUBLISH, |_| Ok("published".into()));
    rig.advance(since_ms + config.cycle_s * 1_000 + 1)
        .expect("the clock moves");
    let (_, stream, tick) = o::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let published: Vec<String> = rig
        .requested()
        .iter()
        .filter(|q| q.name == decider::PUBLISH)
        .map(|q| q.input.clone())
        .collect();
    let [change] = &published[..] else {
        panic!("one publish of the lag: {:?}", rig.requested());
    };
    let change: decider::Change = serde_json::from_str(change).expect("a change");
    assert_eq!(change.prefix, "watch/off-box");
    let line = &change.set["all"].text;
    assert!(
        line.starts_with(&format!("RED: control-store revisions up to {head} "))
            && line.contains("the newest uploaded revision is 0"),
        "the head is the one the engine fetched from the store: {line}"
    );
}
