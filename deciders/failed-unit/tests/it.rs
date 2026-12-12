//! `failed-unit` through the scheduler's own call path: the row composed from its declaration asks
//! the source program the declaration names, raises one alarm when a unit has stood failed past the
//! warning age, and clears it when the unit is no longer listed.

use std::sync::{Arc, Mutex};

use runtime::event::Registration;
use runtime::taskrig::TaskRig;
use tower_readings::SweepData;

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");
const READ: &str = "source-tower.sweep.failed-units";
const ALARM: &str = "source-tower.alarm";
const CLEAR: &str = "source-tower.clear";
const WARN_MS: u64 = 15 * 60_000;
const CADENCE_MS: u64 = 30 * 60_000;
const HELD: &str = "incident:failed-unit-u.service";

fn row() -> Registration {
    registration::<deciders::failed_unit::Decide>(
        DECLARATION,
        &[("SPIRA_DB", "db-under-test"), ("SPIRA_HOME_REPO", "repo-under-test")],
    )
    .1
}

fn boot() -> (&'static str, runtime::EventKind) {
    let name = task_declaration::parse(DECLARATION).unwrap().name;
    let (_, stream, tick) = task_kernel::decide::boot(&name);
    (stream, tick)
}

/// What the source answers next: the failed unit, then the unit gone with its alarm held.
fn source(answers: Arc<Mutex<Vec<SweepData>>>) -> impl Fn(&str) -> Result<String, String> {
    move |_| {
        let mut answers = answers.lock().unwrap();
        let next = if answers.len() > 1 {
            answers.remove(0)
        } else {
            answers[0].clone()
        };
        serde_json::to_string(&next).map_err(|e| e.to_string())
    }
}

fn failed() -> SweepData {
    SweepData {
        failed_units: Some(vec!["u.service".into()]),
        failed_invocations: [("u.service".to_string(), "run-1".to_string())].into(),
        limits: tower_readings::Limits {
            failed_units_warn_mins: 15,
            ..Default::default()
        },
        ..SweepData::default()
    }
}

fn recovered() -> SweepData {
    SweepData {
        failed_units: Some(vec![]),
        held: vec![HELD.into()],
        ..failed()
    }
}

fn asked(rig: &TaskRig, name: &str) -> Vec<String> {
    rig.requested()
        .iter()
        .filter(|q| q.name == name)
        .map(|q| q.input.clone())
        .collect()
}

fn rig(answers: Vec<SweepData>) -> TaskRig {
    TaskRig::new(1, row())
        .expect("rig boots")
        .double(READ, source(Arc::new(Mutex::new(answers))))
        .double(ALARM, |_| Ok("noted".into()))
        .double(CLEAR, |_| Ok("cleared".into()))
}

#[test_id(tzhztip)]
#[test]
fn a_unit_standing_failed_past_the_warning_age_raises_one_alarm_and_its_recovery_clears_it() {
    let mut rig = rig(vec![failed(), failed(), recovered()]);
    let (stream, tick) = boot();
    rig.tick(stream, tick).unwrap();
    assert!(asked(&rig, ALARM).is_empty(), "a unit just seen failing is not yet alarmed");
    rig.advance(WARN_MS).unwrap();
    let raised = asked(&rig, ALARM);
    assert_eq!(raised.len(), 1, "{:?}", rig.requested());
    assert!(raised[0].contains("incident:failed-unit-u.service") && raised[0].contains("db-under-test"));
    rig.advance(CADENCE_MS).unwrap();
    assert_eq!(asked(&rig, READ).len(), 2, "no timer reads again");
    rig.tick(stream, boot().1).unwrap();
    assert_eq!(asked(&rig, ALARM).len(), 1, "a standing condition is not raised again");
    assert_eq!(asked(&rig, CLEAR), [HELD], "{:?}", rig.requested());
}

#[test_id(txe5cd6)]
#[test]
fn a_message_that_failed_raises_nothing_and_the_row_asks_again_at_its_next_wake() {
    let mut rig = TaskRig::new(1, row())
        .expect("rig boots")
        .double(READ, |_| Err("source-tower exited: exit status: 3".into()))
        .double(ALARM, |_| Ok("noted".into()))
        .double(CLEAR, |_| Ok("cleared".into()));
    let (stream, tick) = boot();
    rig.tick(stream, tick).unwrap();
    assert!(asked(&rig, ALARM).is_empty() && asked(&rig, CLEAR).is_empty());
    rig.advance(CADENCE_MS).unwrap();
    assert_eq!(asked(&rig, READ).len(), 1, "no timer asks again");
    rig.tick(stream, boot().1).unwrap();
    assert_eq!(asked(&rig, READ).len(), 2, "the row's next wake asks again");
}
