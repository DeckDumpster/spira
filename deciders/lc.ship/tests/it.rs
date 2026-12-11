//! `lc.ship` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by the queues it declares, asking the program what they hold and to
//! drain each kind, and starting idle after a restart because its carry is never journaled.

use std::sync::Arc;

use deciders::lc_ship::{Decide, Queue, Snapshot, CADENCE_KEY, DIR_KEY, DRAIN, DRAIN_SNAPSHOT, NAME, OBSERVE};
use runtime::taskrig::TaskRig;

use super::{declared_wake, registered, rig_of, Given, Pins};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const STATE: &str = "lc.ship.state";

fn set() -> Vec<(&'static str, &'static str)> {
    vec![(CADENCE_KEY, "4"), (DIR_KEY, "")]
}

fn queued() -> String {
    serde_json::to_string(&Snapshot {
        dir: "ship-dir".into(),
        revlog: Queue { queued: 2, oldest: "r-1".into() },
        snapshot: Queue { queued: 1, oldest: "s-1".into() },
    })
    .unwrap()
}

/// The row over a program whose queues hold `snapshot` and whose drains upload what they find.
fn rig(snapshot: String) -> (TaskRig, String, runtime::event::EventKind) {
    let (declared, reg) = registered::<Decide>(DECLARATION, ROW, &set());
    let (rig, stream, tick) = rig_of(&declared, reg, Arc::new(Given::default()));
    let rig = rig
        .double(OBSERVE, move |_| Ok(snapshot.clone()))
        .double(DRAIN, |_| Ok("2 object(s) uploaded".into()))
        .double(DRAIN_SNAPSHOT, |_| Ok("1 object(s) uploaded".into()));
    (rig, stream, tick)
}

fn asked(rig: &TaskRig) -> Vec<(String, String)> {
    rig.requested().iter().map(|r| (r.name.clone(), r.input.clone())).collect()
}

fn states(rig: &TaskRig) -> usize {
    rig.journaled().iter().filter(|e| e.kind.tag == STATE).count()
}

#[test_id(twn4ndr)]
#[test]
fn the_directory_alone_declares_the_stream_the_requests_and_the_two_keys_and_no_period() {
    let (declared, _) = registered::<Decide>(DECLARATION, ROW, &set());
    assert_eq!(declared.name, NAME);
    assert_eq!(declared.stream.as_deref(), Some("task.lc.ship"));
    assert_eq!(declared.effects, [OBSERVE, DRAIN, DRAIN_SNAPSHOT]);
    assert_eq!(declared.keys, [CADENCE_KEY, DIR_KEY]);
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert!(declared.pools.is_empty(), "every request runs in the host pool");
}

#[test_id(tbzmg43)]
#[test]
fn the_row_wakes_when_an_object_is_staged_in_a_queue_of_the_default_or_the_named_directory() {
    let run = testkit::TempDir::new("lc-ship-wake");
    let (declared, _) = registered::<Decide>(DECLARATION, ROW, &set());
    let wake = declared_wake::<Decide>(&declared, &Pins::of(&[(CADENCE_KEY, "4"), (DIR_KEY, "")], run.path()));
    let queues = |dir: &std::path::Path| {
        ["revlog", "snapshot", "sum"].map(|k| dir.join("queue").join(k)).to_vec()
    };
    assert_eq!(wake.files, queues(&run.path().join("lc-ship")));
    assert_eq!(wake.min_gap_ms, 4_000);
    let far = testkit::TempDir::new("lc-ship-far");
    let far_dir = far.path().display().to_string();
    let named = declared_wake::<Decide>(&declared, &Pins::of(&[(CADENCE_KEY, "4"), (DIR_KEY, &far_dir)], run.path()));
    assert_eq!(named.files, queues(far.path()));
}

#[test_id(tox9ndm)]
#[test]
fn a_wake_asks_what_the_queues_hold_and_drains_each_kind_that_holds_objects() {
    let (mut rig, stream, tick) = rig(queued());
    rig.tick(&stream, tick).expect("the tick runs");
    assert_eq!(
        asked(&rig),
        [
            (OBSERVE.to_string(), String::new()),
            (DRAIN.to_string(), "ship-dir".to_string()),
            (DRAIN_SNAPSHOT.to_string(), "ship-dir".to_string()),
        ]
    );
    assert_eq!(states(&rig), 0, "a drain's progress is kept in memory only");
}

#[test_id(tpl0w6b)]
#[test]
fn a_restart_forgets_a_drain_in_flight_so_the_first_turn_after_it_asks_the_drain_again() {
    let (mut first, stream, tick) = rig(queued());
    first.tick(&stream, tick.clone()).expect("the tick runs");
    assert_eq!(first.requested().iter().filter(|r| r.name == DRAIN).count(), 1);
    let (_, reg) = registered::<Decide>(DECLARATION, ROW, &set());
    first.reopen(reg).expect("the runtime restarts");
    first.tick(&stream, tick).expect("the tick runs");
    assert_eq!(first.requested().iter().filter(|r| r.name == DRAIN).count(), 2);
    assert_eq!(states(&first), 0);
}

#[test_id(te7ujmn)]
#[test]
fn an_empty_queue_asks_for_nothing_beyond_the_observe() {
    let idle = serde_json::to_string(&Snapshot::default()).unwrap();
    let (mut rig, stream, tick) = rig(idle);
    rig.tick(&stream, tick).expect("the tick runs");
    assert_eq!(asked(&rig), [(OBSERVE.to_string(), String::new())]);
}
