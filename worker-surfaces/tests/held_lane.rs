//! The watchers' incidents of the home repository, through the requests the program serves.

use deciders::watch_throughput::{episode_reference, Closing};
use testkit::held_lane::HeldLane;
use worker_surfaces::throughput;

#[macro_use]
extern crate spira_test_id;

#[test_id(t9pcfzl)]
#[test]
fn the_end_of_an_episode_closes_the_unheld_bead_an_earlier_release_filed_for_it() {
    let lane = HeldLane::serving("held-watchers");
    let env = lane.env();
    let env: Vec<(&str, Option<&str>)> = env.iter().map(|(k, v)| (*k, Some(v.as_str()))).collect();
    let _env = testkit::env(&env);
    let reference = episode_reference("spira", 7);
    incident::intake::file_payload_with("spira: landing stalled", b"evidence", |e| {
        e.reference = Some(reference.clone());
        e.clear = incident::clear::no_clear();
    })
    .unwrap();

    assert!(lane.alarms().is_empty(), "{:?}", lane.alarms());
    let beads: Vec<serde_json::Value> = serde_json::from_str(&lane.beads()).unwrap();
    assert_eq!(beads.len(), 1, "{beads:?}");

    let ended = Closing {
        reference,
        evidence: "moot: the landing stall on spira ended\nlanding abc".into(),
    };
    let ended = serde_json::to_string(&ended).unwrap();
    let said = throughput::close(&ended).unwrap();
    let id = beads[0]["id"].as_str().unwrap();
    assert!(said.contains(&format!("closed [{id}]")), "{said}");
    let again = throughput::close(&ended).unwrap();
    assert!(again.contains("closed []"), "{again}");
}
