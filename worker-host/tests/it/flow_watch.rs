// The flow.watch engine path: its row, composed from its directory's declaration, asks the running
// host program for the flow series, which reads the store, the series families and the pinned
// floors; a program that is not running fails the read by name while another task still runs.

use std::sync::Arc;

use deciders::flow_watch as fw;

use crate::{hour_of, other_task_ran_after, PROGRAM};

/// Pinned away from the shipped defaults, so a key the program ignores is seen.
const PINNED: &[(&str, &str)] = &[
    (fw::LOOK_GAP_KEY, "47"),
    ("SPIRA_FLOW_VELOCITY_FLOOR", "3.5"),
    ("SPIRA_FLOW_DWELL_LIMIT_SECS", "777"),
];

struct NoFacts;

impl runtime::facts::FactSource for NoFacts {
    fn fetch(&self, _: &str, _: &[decider::Ask]) -> Result<decider::Facts, String> {
        Ok(decider::Facts::default())
    }
}

fn hour(up: bool) -> crate::Said {
    let root = testkit::TempDir::new("host-flow-watch");
    let run = root.path().join("run");
    std::fs::create_dir_all(run.join("tsd")).unwrap();
    hour_of(
        fw::NAME,
        up,
        &run,
        PINNED,
        Arc::new(NoFacts),
        Box::new(|_| None),
    )
}

#[test_id(tun1udb)]
#[test]
fn the_running_program_reads_the_flow_under_the_pinned_floors() {
    let said = hour(true);
    let read = said
        .iter()
        .find(|(n, _)| n == fw::OBSERVE)
        .unwrap_or_else(|| panic!("the read was asked: {said:#?}"));
    let body = read.1.as_ref().unwrap_or_else(|e| panic!("{e}: {said:#?}"));
    let snap: fw::FlowSnapshot = serde_json::from_str(body).expect("the answer is a snapshot");
    assert!(!snap.halted);
    assert_eq!(
        (snap.velocity_floor, snap.dwell_limit),
        (Some(3.5), Some(777))
    );
}

#[test_id(t6ya8cu)]
#[test]
fn with_the_program_not_running_the_read_fails_naming_it_and_another_task_runs() {
    let said = hour(false);
    let at = said
        .iter()
        .position(|(n, _)| n == fw::OBSERVE)
        .expect("the read was asked");
    let why = said[at].1.as_ref().unwrap_err();
    assert!(why.contains(PROGRAM), "{why}");
    assert!(other_task_ran_after(&said, at), "{said:#?}");
}
