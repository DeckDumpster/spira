//! `incident.probe` through the scheduler's own call path: its registration with the pinned run
//! directory, the look at the last attempt answered by a double, one turn through the engine.

#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeMap;

use runtime::taskrig::TaskRig;
use tasks_alert::incident_probe as p;

fn pinned() -> BTreeMap<String, String> {
    p::KEYS
        .iter()
        .map(|k| (k.to_string(), "nowhere/run".to_string()))
        .collect()
}

fn rig(pinned: &BTreeMap<String, String>) -> TaskRig {
    let mut rig = TaskRig::new(3, p::registration(pinned))
        .expect("the row boots")
        .double(p::OBSERVE, |_| {
            Ok(serde_json::to_string(&p::Snapshot::default()).unwrap())
        })
        .double(p::SEND, |_| Ok("probe delivered as m1".into()));
    let (_, stream, tick) = p::boot();
    rig.tick(stream, tick).expect("the tick runs");
    rig
}

fn sends(rig: &TaskRig) -> Vec<&runtime::taskrig::Requested> {
    rig.requested()
        .iter()
        .filter(|q| q.name == p::SEND)
        .collect()
}

#[test_id(tr2h9wa)]
#[test]
fn a_tick_through_the_engine_asks_the_look_and_then_one_send_keyed_by_the_tick() {
    let rig = rig(&pinned());
    let look = rig
        .requested()
        .iter()
        .find(|q| q.name == p::OBSERVE)
        .expect("a look");
    assert!(!look.journaled);
    let [send] = &sends(&rig)[..] else {
        panic!("expected one send: {:?}", rig.requested())
    };
    assert_eq!(send.key, format!("incident_probe/{}", look.at));
    assert!(send.journaled);
}

#[test_id(tm9emrq)]
#[test]
fn the_task_wakes_on_the_hour_and_probes_again_not_sooner_under_a_key_of_that_hour() {
    let mut rig = rig(&pinned());
    rig.advance(p::CADENCE_MS - 1).expect("the clock moves");
    assert_eq!(sends(&rig).len(), 1);
    rig.advance(1).expect("the clock moves");
    let sent = sends(&rig);
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1].key, format!("incident_probe/{}", p::CADENCE_MS));
    assert_ne!(sent[0].key, sent[1].key);
}

#[test_id(tz1c5mo)]
#[test]
fn a_run_directory_the_settings_lack_registers_the_task_refused_and_it_sends_nothing() {
    let rig = rig(&BTreeMap::new());
    assert!(sends(&rig).is_empty());
    let status = rig.engine().status();
    let task = status
        .tasks
        .iter()
        .find(|t| t.name == p::NAME)
        .expect("the task is registered");
    assert!(
        task.refused
            .as_deref()
            .is_some_and(|why| why.contains("SPIRA_RUN")),
        "{:?}",
        task.refused
    );
}
