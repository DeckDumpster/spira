//! `watch.mend` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by a change under the mender's rows or a `stop/` message, asking
//! `worker-host` for the scoped stops, the log line and the lift, reading each stop's bead
//! history and the mender's bounds as facts, and resuming the state the earlier release journaled.

use std::sync::Arc;

use deciders::watch_mend::{
    Carry, Decide, Lift, Standing, Standings, HISTORY, LIFT_STOP, LOG_APPEND, MEND_WATCH, NAME,
    OBSERVE, STATE,
};
use runtime::taskrig::TaskRig;
use runtime::EventKind;

use super::{declared_wake, registration_with_row, Pins};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const SINCE: u64 = 40;
const OVERDUE: &str =
    "MEND-WATCH OVERDUE bat#3#unit is MENDING 60s past its deadline; the sweep did not return it";

fn registered() -> (task_declaration::Declaration, runtime::event::Registration) {
    registration_with_row::<Decide>(DECLARATION, ROW, &[])
}

fn boot(declared: &task_declaration::Declaration) -> (&'static str, EventKind) {
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    (stream, tick)
}

/// The store as it answers the two declared reads: the mender's bounds and the history of the
/// bead the cursor names, which entered `done` after the stop was set.
struct Store {
    bounds: String,
    reached: bool,
}

impl runtime::facts::FactSource for Store {
    fn fetch(&self, _: &str, asks: &[decider::Ask]) -> Result<decider::Facts, String> {
        let mut facts = decider::Facts::default();
        for ask in asks {
            let decider::Ask::Read { fact, argv } = ask else {
                continue;
            };
            let text = match fact.as_str() {
                MEND_WATCH => self.bounds.clone(),
                HISTORY if argv.get(1) == Some(&decider::Arg::text("none")) => "[]".into(),
                HISTORY => {
                    assert_eq!(argv.get(1), Some(&decider::Arg::text("sp-x")), "{argv:?}");
                    let at = if self.reached { SINCE + 1 } else { SINCE - 1 };
                    serde_json::json!([{"to_state": "done", "applied": 1, "at": at}]).to_string()
                }
                other => return Err(format!("{other} is not a read of watch.mend")),
            };
            facts.reads.insert(fact.clone(), text);
        }
        Ok(facts)
    }
}

fn stops() -> String {
    serde_json::to_string(&Standings {
        stops: vec![Standing {
            repo: "spira".into(),
            bead: "sp-x".into(),
            state: "done".into(),
            since: SINCE,
            unreadable: None,
        }],
    })
    .unwrap()
}

fn rig(bounds: &str) -> TaskRig {
    TaskRig::new(1, registered().1)
        .expect("the row boots")
        .with_facts(Arc::new(Store { bounds: bounds.into(), reached: false }))
        .double(OBSERVE, |_| Ok(stops()))
        .double(LOG_APPEND, |_| Ok("logged".into()))
        .double(LIFT_STOP, |_| Ok("lifted".into()))
}

fn requests(rig: &TaskRig, name: &str) -> Vec<String> {
    rig.requested().iter().filter(|q| q.name == name).map(|q| q.input.clone()).collect()
}

#[test_id(tvd0w5j)]
#[test]
fn the_directory_alone_declares_the_three_requests_the_store_prefixes_that_wake_it_and_no_period() {
    let (declared, _) = registered();
    assert_eq!(declared.name, NAME);
    assert_eq!(declared.stream.as_deref(), Some("watch.mend"));
    assert_eq!(declared.effects, [OBSERVE, LOG_APPEND, LIFT_STOP]);
    assert_eq!(declared.wakes, ["mendings/", "mends/", "history/"]);
    assert!(declared.keys.is_empty() && declared.signal.is_empty());
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert_eq!(declared.pools.get(OBSERVE), Some(&task_declaration::Pool::Store));
    assert_eq!(declared.pools.len(), 1);
}

#[test_id(tiemmiw)]
#[test]
fn the_row_wakes_on_a_stop_message_and_at_most_every_two_minutes() {
    let (declared, _) = registered();
    let wake = declared_wake::<Decide>(&declared, &Pins::of(&[], std::path::Path::new("run")));
    assert_eq!(wake.topics, ["stop/#"]);
    assert!(wake.files.is_empty());
    assert_eq!(wake.min_gap_ms, 120_000);
}

#[test_id(tj6mmrp)]
#[test]
fn a_wake_asks_the_stops_reads_each_beads_history_and_logs_an_overdue_mending_once() {
    let (declared, _) = registered();
    let (stream, tick) = boot(&declared);
    let mut rig = rig(OVERDUE);
    rig.advance(100_000).unwrap();
    rig.tick(stream, tick.clone()).unwrap();
    rig.advance(1_000).unwrap();
    assert_eq!(requests(&rig, OBSERVE).len(), 1);
    assert_eq!(requests(&rig, LOG_APPEND), [OVERDUE]);
    assert!(requests(&rig, LIFT_STOP).is_empty(), "the bead has not reached its state");
    rig.tick(stream, tick).unwrap();
    rig.advance(1_000).unwrap();
    assert_eq!(requests(&rig, LOG_APPEND).len(), 1, "a breach that stands is logged once");
}

#[test_id(tza19gf)]
#[test]
fn a_stop_whose_bead_reached_its_state_is_asked_lifted_under_the_key_of_that_stop() {
    let (declared, _) = registered();
    let (stream, tick) = boot(&declared);
    let mut rig = TaskRig::new(1, registered().1)
        .unwrap()
        .with_facts(Arc::new(Store { bounds: String::new(), reached: true }))
        .double(OBSERVE, |_| Ok(stops()))
        .double(LOG_APPEND, |_| Ok("logged".into()))
        .double(LIFT_STOP, |_| Ok("lifted".into()));
    rig.tick(stream, tick).unwrap();
    rig.advance(1_000).unwrap();
    let lifts: Vec<Lift> =
        requests(&rig, LIFT_STOP).iter().map(|i| serde_json::from_str(i).unwrap()).collect();
    assert_eq!(lifts, [Lift { repo: "spira".into(), since: SINCE }]);
    let key = rig.requested().iter().find(|q| q.name == LIFT_STOP).unwrap().key.clone();
    assert_eq!(key, format!("watch.mend:lift:spira:{SINCE}"));
    assert_eq!(
        requests(&rig, LOG_APPEND),
        ["pause-sweep: lifted the stop on spira: its bead condition was met"]
    );
}

#[test_id(tytunz3)]
#[test]
fn the_state_the_earlier_release_journaled_is_resumed_so_a_breach_already_logged_is_not_logged_again() {
    let (declared, _) = registered();
    let (stream, tick) = boot(&declared);
    let legacy = r#"{"seeded":true,"seen":["overdue:bat#3#unit"]}"#;
    let carried: Carry = serde_json::from_str(legacy).unwrap();
    assert!(carried.seen.contains("overdue:bat#3#unit"));
    let mut rig = rig(OVERDUE);
    rig.deliver(stream, EventKind::new(STATE, legacy)).unwrap();
    rig.tick(stream, tick).unwrap();
    rig.advance(1_000).unwrap();
    assert_eq!(requests(&rig, OBSERVE).len(), 1);
    assert!(requests(&rig, LOG_APPEND).is_empty(), "{:?}", rig.requested());
}

#[test_id(tqlpulc)]
#[test]
fn an_observe_that_failed_or_was_lost_at_a_restart_logs_and_lifts_nothing() {
    let (declared, _) = registered();
    let (stream, tick) = boot(&declared);
    let mut down = TaskRig::new(1, registered().1)
        .unwrap()
        .with_facts(Arc::new(Store { bounds: OVERDUE.into(), reached: true }))
        .double(OBSERVE, |_| Err("worker-host exited".into()));
    down.tick(stream, tick.clone()).unwrap();
    assert!(requests(&down, LOG_APPEND).is_empty() && requests(&down, LIFT_STOP).is_empty());

    let mut lost = TaskRig::new(1, registered().1)
        .unwrap()
        .with_facts(Arc::new(Store { bounds: OVERDUE.into(), reached: true }))
        .hanging(OBSERVE);
    lost.tick(stream, tick).unwrap();
    lost.reopen(registered().1).unwrap();
    lost.boot_again().unwrap();
    assert!(requests(&lost, LOG_APPEND).is_empty() && requests(&lost, LIFT_STOP).is_empty());
}
