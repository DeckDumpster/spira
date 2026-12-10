//! `watch.store_unit` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by the end of the unit the config names, asking `worker-host` for the
//! unit's state and `worker-surfaces` for the mail, and resuming the state the earlier release
//! journaled.

use runtime::event::{Registration, TopicChanged, TOPIC_STREAM};
use runtime::taskrig::TaskRig;
use runtime::EventKind;

use deciders::watch_store_unit::{
    Carry, Decide, Snapshot, Stored, MAIL, OBSERVE, STATE, UNIT_KEY,
};
use task_kernel::alert::Alert;
use task_kernel::answers::WATCH_PUBLISH;

use super::{declared_wake, registration_with_row, Pins};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const UNIT: &str = "store-b.service";

fn config() -> Vec<(&'static str, &'static str)> {
    vec![(UNIT_KEY, UNIT), ("SPIRA_DOLT_DATA", "/data")]
}

fn composed() -> (task_declaration::Declaration, Registration) {
    registration_with_row::<Decide>(DECLARATION, ROW, &config())
}

fn boot(declared: &task_declaration::Declaration) -> (&'static str, EventKind) {
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    (stream, tick)
}

fn unit_named(up: bool, state: &str) -> String {
    serde_json::to_string(&Snapshot::Unit {
        unit: UNIT.into(),
        up,
        state: state.into(),
    })
    .unwrap()
}

fn rig(reg: Registration, observed: String) -> TaskRig {
    TaskRig::new(1, reg)
        .expect("the row boots")
        .double(OBSERVE, move |_| Ok(observed.clone()))
        .double(MAIL, |_| Ok("sent".into()))
        .double(WATCH_PUBLISH, |_| Ok("published".into()))
}

fn count(rig: &TaskRig, name: &str) -> usize {
    rig.requested().iter().filter(|q| q.name == name).count()
}

#[test_id(tjc4dsa)]
#[test]
fn the_directory_alone_declares_the_stream_the_pool_of_the_mail_and_that_the_mail_runs_through_a_halt() {
    let (declared, _) = composed();
    assert_eq!(declared.name, "watch.store_unit");
    assert_eq!(declared.stream.as_deref(), Some("watch.store_unit"));
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert_eq!(declared.signal, [MAIL]);
    assert_eq!(declared.pools.get(MAIL), Some(&task_declaration::Pool::Store));
    assert_eq!(declared.pools.len(), 1, "the observe runs in the host pool, which is the default");
    assert_eq!(boot(&declared).0, "watch.store_unit");
}

#[test_id(tnk0e6u)]
#[test]
fn the_end_of_the_unit_the_config_names_wakes_the_row_to_observe_and_another_units_does_not() {
    let run = testkit::TempDir::new("store-unit-wake");
    let pins = Pins::of(&config(), run.path());
    let (declared, reg) = composed();
    let wake = declared_wake::<Decide>(&declared, &pins);
    assert_eq!(wake.units, [UNIT]);
    let mut rig = rig(reg.with_wake(wake), unit_named(true, "active")).with_sweep();
    let (stream, tick) = boot(&declared);
    rig.tick(stream, tick).unwrap();
    let ended = |rig: &mut TaskRig, unit: &str| {
        let before = count(rig, OBSERVE);
        let delivery = TopicChanged {
            topic: spira_pub::units::topic(unit),
            payload: "ended".into(),
        };
        rig.deliver(TOPIC_STREAM, delivery.kind()).unwrap();
        rig.advance(120_000).unwrap();
        count(rig, OBSERVE) - before
    };
    assert_eq!(ended(&mut rig, "store-a.service"), 0);
    assert_eq!(ended(&mut rig, UNIT), 1);
}

#[test_id(tbvy2h9)]
#[test]
fn a_wake_asks_a_memory_only_observe_and_a_down_answer_mails_urgently_and_arms_no_wake_of_its_own() {
    let (declared, reg) = composed();
    let (stream, tick) = boot(&declared);
    let mut r = rig(reg, unit_named(false, "failed"));
    r.tick(stream, tick).unwrap();
    let asked: Vec<_> = r
        .requested()
        .iter()
        .map(|q| (q.name.as_str(), q.journaled))
        .collect();
    assert_eq!(asked, [(OBSERVE, false), (MAIL, true), (WATCH_PUBLISH, true)]);
    let mail: Alert = serde_json::from_str(&r.requested()[1].input).unwrap();
    assert!(mail.urgent && mail.subject.starts_with("bead store not running: "));
    r.advance(86_400_000).unwrap();
    assert_eq!(r.requested().len(), 3);
}

#[test_id(t7qz5xr)]
#[test]
fn down_journaled_by_the_earlier_release_is_not_mailed_again_and_the_unit_coming_back_mails_one_note() {
    let (declared, reg) = composed();
    let (stream, tick) = boot(&declared);
    let stored = serde_json::to_string(&Stored {
        unit: Carry::Down,
        ..Default::default()
    })
    .unwrap();
    let mut still_down = rig(reg, unit_named(false, "failed"));
    still_down.deliver(stream, EventKind::new(STATE, &stored)).unwrap();
    still_down.tick(stream, tick.clone()).unwrap();
    assert_eq!(count(&still_down, OBSERVE), 1);
    assert_eq!(count(&still_down, MAIL), 0, "nothing is mailed twice");

    let (_, reg) = composed();
    let mut back = rig(reg, unit_named(true, "active"));
    back.deliver(stream, EventKind::new(STATE, &stored)).unwrap();
    back.tick(stream, tick).unwrap();
    let [note] = &back
        .requested()
        .iter()
        .filter(|q| q.name == MAIL)
        .map(|q| serde_json::from_str::<Alert>(&q.input).unwrap())
        .collect::<Vec<_>>()[..]
    else {
        panic!("one note: {:?}", back.requested())
    };
    assert!(!note.urgent && note.subject.starts_with("bead store running: "), "{}", note.subject);
}

#[test_id(tm2fa8d)]
#[test]
fn a_state_the_earlier_release_wrote_as_the_bare_carry_is_resumed_as_down() {
    let (declared, reg) = composed();
    let (stream, tick) = boot(&declared);
    let mut rig = rig(reg, unit_named(false, "failed"));
    rig.deliver(stream, EventKind::new(STATE, "\"Down\"")).unwrap();
    rig.tick(stream, tick).unwrap();
    assert_eq!(count(&rig, MAIL), 0);
}
