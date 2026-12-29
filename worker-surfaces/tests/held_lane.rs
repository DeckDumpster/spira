//! The watchers' incidents of the home repository, through the requests the program serves.

use deciders::watch_throughput::Filing;
use testkit::held_lane::HeldLane;
use worker_surfaces::throughput;

#[macro_use]
extern crate spira_test_id;

#[test_id(t9pcfzl)]
#[test]
fn a_stall_files_a_bead_and_holds_no_alarm() {
    let lane = HeldLane::serving("held-watchers");
    let env = lane.env();
    let env: Vec<(&str, Option<&str>)> = env.iter().map(|(k, v)| (*k, Some(v.as_str()))).collect();
    let _env = testkit::env(&env);
    let stall = Filing {
        repo: "spira".into(),
        last_landing: 7,
        title: "spira: landing stalled".into(),
        body: "evidence".into(),
        line: "P0 spira: landing stalled".into(),
    };
    throughput::file(&serde_json::to_string(&stall).unwrap()).unwrap();

    assert!(lane.alarms().is_empty(), "{:?}", lane.alarms());
    let beads: Vec<serde_json::Value> = serde_json::from_str(&lane.beads()).unwrap();
    assert_eq!(beads.len(), 1, "{beads:?}");
}
