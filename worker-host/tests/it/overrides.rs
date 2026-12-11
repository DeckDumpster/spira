// The overrides engine path: its row, composed from its directory's declaration, asks the running
// host program for a pass, which finds nothing declared and starts nothing; a program that is not
// running fails the pass by name while another task still runs.

use std::sync::Arc;

use deciders::overrides as ov;

use crate::{hour_of, other_task_ran_after, PROGRAM};

struct NoFacts;

impl runtime::facts::FactSource for NoFacts {
    fn fetch(&self, _: &str, _: &[decider::Ask]) -> Result<decider::Facts, String> {
        Ok(decider::Facts::default())
    }
}

fn hour(up: bool) -> crate::Said {
    let root = testkit::TempDir::new("host-overrides");
    let run = root.path().join("run");
    let declared = root.path().join("overrides");
    std::fs::create_dir_all(&declared).unwrap();
    let declared = declared.to_string_lossy().into_owned();
    hour_of(
        ov::NAME,
        up,
        &run,
        &[(ov::INTERVAL_KEY, "61"), (ov::DIR_KEY, &declared)],
        Arc::new(NoFacts),
        Box::new(|_| None),
    )
}

#[test_id(towdtk9)]
#[test]
fn the_running_program_answers_a_pass_over_a_directory_declaring_no_override_and_starts_nothing() {
    let said = hour(true);
    let pass = said
        .iter()
        .find(|(n, _)| n == ov::APPLY)
        .unwrap_or_else(|| panic!("the pass was asked: {said:#?}"));
    assert_eq!(pass.1.as_deref(), Ok(""), "{said:#?}");
}

#[test_id(tpxw5h2)]
#[test]
fn with_the_program_not_running_the_pass_fails_naming_it_and_another_task_runs() {
    let said = hour(false);
    let at = said
        .iter()
        .position(|(n, _)| n == ov::APPLY)
        .expect("the pass was asked");
    let why = said[at].1.as_ref().unwrap_err();
    assert!(why.contains(PROGRAM), "{why}");
    assert!(other_task_ran_after(&said, at), "{said:#?}");
}
