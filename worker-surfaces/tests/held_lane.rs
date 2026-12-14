//! The watchers' incidents of the home repository, through the requests the program serves.

use deciders::watch_refusals;
use deciders::watch_throughput::{Closing, Filing};
use testkit::held_lane::HeldLane;
use worker_surfaces::{refusals, throughput};

#[macro_use]
extern crate spira_test_id;

#[test_id(t9pcfzl)]
#[test]
fn a_stall_and_a_refusal_class_are_held_as_alarms_with_no_bead_and_the_episodes_end_clears() {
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
    let refused = watch_refusals::Filing {
        key: "k".into(),
        title: "refusals over baseline".into(),
        body: "counts".into(),
    };
    throughput::file(&serde_json::to_string(&stall).unwrap()).unwrap();
    refusals::file(&serde_json::to_string(&refused).unwrap()).unwrap();

    let held: Vec<String> = lane.alarms().into_iter().map(|(t, _)| t).collect();
    assert!(
        held.contains(&"alarm/incident:throughput-stall:spira:7".to_string()) && held.len() == 2,
        "{held:?}"
    );
    assert_eq!(lane.beads().trim(), "[]");

    let closing = Closing {
        reference: stall.reference(),
        evidence: "landed".into(),
    };
    throughput::close(&serde_json::to_string(&closing).unwrap()).unwrap();
    let held: Vec<String> = lane.alarms().into_iter().map(|(t, _)| t).collect();
    assert_eq!(held, ["alarm/incident:refusals-over-baseline"]);
}
