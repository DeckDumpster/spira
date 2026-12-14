// The hold-sweep engine path: its row, composed from its directory's declaration, asks the running
// host program for what lies in files and the held-run marker; a program that is not running
// fails the read by name while another task still runs.

use std::sync::Arc;

use deciders::hold_sweep as hs;

use crate::{hour_of, other_task_ran_after, PROGRAM};

struct NoFacts;

impl runtime::facts::FactSource for NoFacts {
    fn fetch(&self, _: &str, _: &[decider::Ask]) -> Result<decider::Facts, String> {
        Ok(decider::Facts::default())
    }
}

fn hour(up: bool, held: bool) -> crate::Said {
    let root = testkit::TempDir::new("host-hold-sweep");
    let run = root.path().join("run");
    std::fs::create_dir_all(run.join("hold-diagnosis")).unwrap();
    if held {
        std::fs::write(run.join("world.halted"), "halted\n").unwrap();
    }
    hour_of(
        hs::NAME,
        up,
        &run,
        &[],
        Arc::new(NoFacts),
        Box::new(|_| None),
    )
}

#[test_id(trmeps4)]
#[test]
fn the_running_program_answers_the_look_and_a_held_run_is_reported_halted() {
    let said = hour(true, true);
    let read = said
        .iter()
        .find(|(n, _)| n == hs::OBSERVE)
        .unwrap_or_else(|| panic!("the look was asked: {said:#?}"));
    let body = read.1.as_ref().unwrap_or_else(|e| panic!("{e}: {said:#?}"));
    let seen: hs::Observed = serde_json::from_str(body).expect("the answer is what was observed");
    assert!(seen.halted, "{body}");
}

#[test_id(tav1e3b)]
#[test]
fn with_the_program_not_running_the_look_fails_naming_it_and_another_task_runs() {
    let said = hour(false, false);
    let at = said
        .iter()
        .position(|(n, _)| n == hs::OBSERVE)
        .expect("the look was asked");
    let why = said[at].1.as_ref().unwrap_err();
    assert!(why.contains(PROGRAM), "{why}");
    assert!(
        said.iter()
            .all(|(n, _)| n != hs::START && n != "store.call"),
        "{said:#?}"
    );
    assert!(other_task_ran_after(&said, at), "{said:#?}");
}
