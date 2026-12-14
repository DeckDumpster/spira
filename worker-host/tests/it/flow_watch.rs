// The flow.watch engine path: its row, composed from its directory's declaration, asks the running
// host program for the flow read, which records the backlog from the store; a program that is not
// running fails the read by name while another task still runs.

use std::sync::Arc;

use deciders::flow_watch as fw;

use crate::{hour_of, other_task_ran_after, PROGRAM};

const PINNED: &[(&str, &str)] = &[(fw::LOOK_GAP_KEY, "47")];

struct NoFacts;

impl runtime::facts::FactSource for NoFacts {
    fn fetch(&self, _: &str, _: &[decider::Ask]) -> Result<decider::Facts, String> {
        Ok(decider::Facts::default())
    }
}

/// What the hour's effects answered, and the run directory they worked in.
fn hour(up: bool) -> (crate::Said, testkit::TempDir) {
    let root = testkit::TempDir::new("host-flow-watch");
    let run = root.path().join("run");
    std::fs::create_dir_all(run.join("tsd")).unwrap();
    let said = hour_of(
        fw::NAME,
        up,
        &run,
        PINNED,
        Arc::new(NoFacts),
        Box::new(|_| None),
    );
    (said, root)
}

#[test_id(tmcx4xw)]
#[test]
fn the_running_program_reads_the_flow_and_records_the_backlog() {
    let (said, root) = hour(true);
    let read = said
        .iter()
        .find(|(n, _)| n == fw::OBSERVE)
        .unwrap_or_else(|| panic!("the read was asked: {said:#?}"));
    let body = read.1.as_ref().unwrap_or_else(|e| panic!("{e}: {said:#?}"));
    let snap: fw::FlowSnapshot = serde_json::from_str(body).expect("the answer is a snapshot");
    assert!(!snap.halted);
    assert_eq!(snap.backlog, Ok(0));
    let samples = std::fs::read_to_string(root.path().join("run/tsd/backlog.jsonl")).unwrap();
    assert!(samples.contains("\"count\":0"), "{samples}");
}

#[test_id(t6ya8cu)]
#[test]
fn with_the_program_not_running_the_read_fails_naming_it_and_another_task_runs() {
    let (said, _root) = hour(false);
    let at = said
        .iter()
        .position(|(n, _)| n == fw::OBSERVE)
        .expect("the read was asked");
    let why = said[at].1.as_ref().unwrap_err();
    assert!(why.contains(PROGRAM), "{why}");
    assert!(other_task_ran_after(&said, at), "{said:#?}");
}
