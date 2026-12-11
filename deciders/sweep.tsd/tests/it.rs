//! `sweep.tsd` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by the directory it declares, asking the program for the families and to
//! prune the one past its retention, and resuming the carry the earlier release journaled.

use std::sync::Arc;

use deciders::sweep_tsd::{
    Decide, Family, Prune, Snapshot, CALENDAR_KEY, KEEP_DAYS_KEY, NAME, OBSERVE, PRUNE,
};
use runtime::event::EventKind;
use runtime::taskrig::{self, TaskRig};

use super::{declared_wake, registered, rig_of, Given, Pins};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const STATE: &str = "sweep.tsd.state";

fn set() -> Vec<(&'static str, &'static str)> {
    vec![(CALENDAR_KEY, "*-*-* 04:20:00"), (KEEP_DAYS_KEY, "3")]
}

fn snapshot() -> String {
    serde_json::to_string(&Snapshot {
        families: vec![Family {
            family: "zz-old".into(),
            bytes: 1,
            oldest_ts: Some(10 * taskrig::DAY_MS),
        }],
        default_days: 3,
        overrides: Default::default(),
    })
    .unwrap()
}

fn rig() -> (TaskRig, String, EventKind) {
    let (declared, reg) = registered::<Decide>(DECLARATION, ROW, &set());
    let (rig, stream, tick) = rig_of(&declared, reg, Arc::new(Given::default()));
    let rig = rig
        .double(OBSERVE, |_| Ok(snapshot()))
        .double(PRUNE, |_| Ok("zz-old: kept 1, dropped 2".into()));
    (rig, stream, tick)
}

fn asked(rig: &TaskRig) -> Vec<String> {
    rig.requested().iter().map(|r| r.name.clone()).collect()
}

#[test_id(tcguxy8)]
#[test]
fn the_directory_alone_declares_the_stream_the_two_requests_the_keys_and_no_period() {
    let (declared, _) = registered::<Decide>(DECLARATION, ROW, &set());
    assert_eq!(declared.name, NAME);
    assert_eq!(declared.stream.as_deref(), Some("task.sweep.tsd"));
    assert_eq!(declared.effects, [OBSERVE, PRUNE]);
    assert_eq!(declared.keys.len(), 4);
    assert_eq!(
        declared.period, None,
        "a task runs on a cause, not on a period"
    );
    assert!(
        declared.pools.is_empty(),
        "every request runs in the host pool"
    );
    assert!(
        declared.signal.is_empty(),
        "nothing here runs through a halt"
    );
}

#[test_id(t03ni9m)]
#[test]
fn the_row_wakes_when_the_tsd_directory_changes() {
    let run = testkit::TempDir::new("sweep-tsd-wake");
    let (declared, _) = registered::<Decide>(DECLARATION, ROW, &set());
    let wake = declared_wake::<Decide>(&declared, &Pins::of(&set(), run.path()));
    assert_eq!(wake.files, [run.path().join("tsd")]);
    assert!(wake.reads.is_empty());
}

#[test_id(t3htp8s)]
#[test]
fn a_wake_asks_the_observe_and_then_the_prune_of_the_family_past_its_retention() {
    let (mut rig, stream, tick) = rig();
    rig.advance(100 * taskrig::DAY_MS)
        .expect("a hundred days pass");
    rig.tick(&stream, tick).expect("the tick runs");
    assert_eq!(asked(&rig), [OBSERVE, PRUNE]);
    let prune: Prune = serde_json::from_str(&rig.requested()[1].input).unwrap();
    assert_eq!((prune.family.as_str(), prune.keep_days), ("zz-old", 3));
}

#[test_id(t64xgzd)]
#[test]
fn the_carry_the_earlier_release_journaled_is_resumed_so_a_prune_in_flight_blocks_a_second() {
    let (mut rig, stream, tick) = rig();
    let journaled = serde_json::json!({
        "phase": "pruning",
        "last_fired": 7,
        "in_flight": ["zz-other"],
    });
    rig.deliver(&stream, EventKind::new(STATE, &journaled.to_string()))
        .expect("the carry is journaled");
    rig.advance(100 * taskrig::DAY_MS)
        .expect("a hundred days pass");
    rig.tick(&stream, tick).expect("the tick runs");
    assert_eq!(
        asked(&rig),
        [OBSERVE],
        "one prune in flight stops a later pass"
    );
}
