//! `failed-unit` through the scheduler's own call path: the row composed from its declaration asks
//! the source program the declaration names and clears a unit's held alarm once the unit is no
//! longer listed.

use std::sync::{Arc, Mutex};

use runtime::event::Registration;
use runtime::taskrig::TaskRig;
use tower_readings::SweepData;

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");
const READ: &str = "source-tower.sweep.failed-units";
const CLEAR: &str = "source-tower.clear";
const CADENCE_MS: u64 = 30 * 60_000;
const HELD: &str = "incident:failed-unit-u.service";

fn row() -> Registration {
    registration::<deciders::failed_unit::Decide>(DECLARATION, &[]).1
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
        held: vec![HELD.into()],
        ..SweepData::default()
    }
}

fn recovered() -> SweepData {
    SweepData {
        failed_units: Some(vec![]),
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
        .double(CLEAR, |_| Ok("cleared".into()))
}

#[test_id(tzhztip)]
#[test]
fn a_failed_units_held_alarm_is_cleared_once_the_unit_is_no_longer_listed() {
    let mut rig = rig(vec![failed(), recovered()]);
    let (stream, tick) = boot();
    rig.tick(stream, tick).unwrap();
    assert!(asked(&rig, CLEAR).is_empty(), "the unit still stands failed");
    rig.advance(CADENCE_MS).unwrap();
    rig.tick(stream, boot().1).unwrap();
    assert_eq!(asked(&rig, CLEAR), [HELD], "{:?}", rig.requested());
}

#[test_id(txe5cd6)]
#[test]
fn a_message_that_failed_clears_nothing_and_the_row_asks_again_at_its_next_wake() {
    let mut rig = TaskRig::new(1, row())
        .expect("rig boots")
        .double(READ, |_| Err("source-tower exited: exit status: 3".into()))
        .double(CLEAR, |_| Ok("cleared".into()));
    let (stream, tick) = boot();
    rig.tick(stream, tick).unwrap();
    assert!(asked(&rig, CLEAR).is_empty());
    rig.advance(CADENCE_MS).unwrap();
    assert_eq!(asked(&rig, READ).len(), 1, "no timer asks again");
    rig.tick(stream, boot().1).unwrap();
    assert_eq!(asked(&rig, READ).len(), 2, "the row's next wake asks again");
}
