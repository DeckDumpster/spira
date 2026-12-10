//! `incident.probe` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by the cause it declares, asking `worker-host` for the look and
//! `worker-surfaces` for the send, and doing both under a halt.

use runtime::event::{Registration, HALT_STREAM, SCHEDULER_HALTED};
use runtime::taskrig::{Requested, TaskRig};
use runtime::EventKind;

use deciders::incident_probe::{Decide, Snapshot, CADENCE_MS, OBSERVE, SEND};

use super::registration_with_row;

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");

fn config(run: &'static str) -> Vec<(&'static str, &'static str)> {
    vec![("SPIRA_RUN", run)]
}

fn composed(run: &'static str) -> (task_declaration::Declaration, Registration) {
    registration_with_row::<Decide>(DECLARATION, ROW, &config(run))
}

fn boot(declared: &task_declaration::Declaration) -> (&'static str, EventKind) {
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    (stream, tick)
}

fn rig(reg: Registration) -> TaskRig {
    TaskRig::new(3, reg)
        .expect("the row boots")
        .double(OBSERVE, |_| Ok(serde_json::to_string(&Snapshot::default()).unwrap()))
        .double(SEND, |_| Ok("probe delivered as m1".into()))
}

fn sends(rig: &TaskRig) -> Vec<&Requested> {
    rig.requested().iter().filter(|q| q.name == SEND).collect()
}

#[test_id(tg6ps2n)]
#[test]
fn the_directory_alone_declares_the_period_the_pool_of_the_send_and_that_both_requests_run_through_a_halt() {
    let (declared, _) = composed("run");
    assert_eq!(declared.name, "incident.probe");
    assert_eq!(declared.signal, [OBSERVE, SEND]);
    assert_eq!(declared.pools.get(SEND), Some(&task_declaration::Pool::Store));
    assert_eq!(declared.pools.len(), 1, "the look runs in the host pool, which is the default");
    let period = declared.period.as_ref().expect("an hourly probe has a period");
    assert_eq!(period.duty, task_declaration::Duty::Probe);
    assert!(!period.why.trim().is_empty());
    let pinned = std::collections::BTreeMap::from([("SPIRA_RUN".to_string(), "run".to_string())]);
    assert_eq!(task_kernel::decide::period_ms::<Decide>(&["SPIRA_RUN"], &pinned), CADENCE_MS);
}

#[test_id(ts5ewm8)]
#[test]
fn a_wake_asks_the_look_and_then_one_send_keyed_by_the_tick() {
    let (declared, reg) = composed("run");
    let (stream, tick) = boot(&declared);
    let mut rig = rig(reg);
    rig.tick(stream, tick).expect("the tick runs");
    let look = rig.requested().iter().find(|q| q.name == OBSERVE).expect("a look");
    assert!(!look.journaled, "the look is memory only");
    let [send] = &sends(&rig)[..] else {
        panic!("expected one send: {:?}", rig.requested())
    };
    assert_eq!(send.key, format!("incident_probe/{}", look.at));
    assert!(send.journaled);
}

#[test_id(t9m3dqc)]
#[test]
fn the_task_wakes_on_the_hour_and_probes_again_not_sooner_under_a_key_of_that_hour() {
    let (declared, reg) = composed("run");
    let (stream, tick) = boot(&declared);
    let mut rig = rig(reg);
    rig.tick(stream, tick).expect("the tick runs");
    rig.advance(CADENCE_MS - 1).expect("the clock moves");
    assert_eq!(sends(&rig).len(), 1);
    rig.advance(1).expect("the clock moves");
    let sent = sends(&rig);
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1].key, format!("incident_probe/{CADENCE_MS}"));
    assert_ne!(sent[0].key, sent[1].key);
}

#[test_id(tq7hr4f)]
#[test]
fn a_run_directory_the_settings_lack_registers_the_task_refused_and_it_sends_nothing() {
    let (declared, reg) = registration_with_row::<Decide>(DECLARATION, ROW, &[]);
    let (stream, tick) = boot(&declared);
    let mut rig = rig(reg);
    rig.tick(stream, tick).expect("the tick runs");
    assert!(sends(&rig).is_empty());
    let status = rig.engine().status();
    let task = status.tasks.iter().find(|t| t.name == declared.name).expect("registered");
    assert!(
        task.refused.as_deref().is_some_and(|why| why.contains("SPIRA_RUN")),
        "{:?}",
        task.refused
    );
}

fn halted_rig(reg: Registration) -> TaskRig {
    let mut rig = rig(reg);
    rig.deliver(HALT_STREAM, EventKind::new(SCHEDULER_HALTED, "test"))
        .expect("the halt is delivered");
    rig
}

#[test_id(tc1fk6b)]
#[test]
fn under_a_halt_the_task_still_looks_and_sends() {
    let (declared, reg) = composed("run");
    let (stream, tick) = boot(&declared);
    let mut rig = halted_rig(reg);
    rig.tick(stream, tick).expect("the tick runs");
    assert!(rig.requested().iter().any(|q| q.name == OBSERVE), "{:?}", rig.requested());
    assert_eq!(sends(&rig).len(), 1, "{:?}", rig.requested());
}

#[test_id(t0n8gwy)]
#[test]
fn the_same_row_without_the_declared_signal_requests_has_its_send_held_by_the_halt() {
    let (declared, _) = composed("run");
    let (stream, tick) = boot(&declared);
    let mut undeclared = declared.clone();
    undeclared.signal.clear();
    let keys: Vec<&str> = undeclared.keys.iter().map(String::as_str).collect();
    let effects: Vec<&str> = undeclared.effects.iter().map(String::as_str).collect();
    let config: std::collections::BTreeMap<String, String> =
        [("SPIRA_RUN".to_string(), "run".to_string())].into();
    let reg = task_kernel::decide::registration_on::<Decide>(
        &undeclared.name,
        undeclared.stream.as_deref(),
        undeclared.tick.as_deref(),
        true,
        &keys,
        &effects,
        &config,
    );
    let mut rig = halted_rig(reg);
    rig.tick(stream, tick).expect("the tick runs");
    assert!(sends(&rig).is_empty(), "{:?}", rig.requested());
}
