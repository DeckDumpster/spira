//! `watch.skew` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by a ref change or a change in the release directory, asking
//! `worker-git` for the host's snapshot and for the refresh, asking the operator once for each
//! condition, and resuming the state the earlier release journaled.

use std::path::{Path, PathBuf};

use deciders::watch_skew::{
    Carry, Decide, Mode, Question, Snapshot, Verify, ESCALATE, LOG, NAME, OBSERVE, REFRESH, STATE,
};
use runtime::taskrig::TaskRig;
use runtime::EventKind;

use super::{declared_wake, registration_with_row, Pins};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const RUNNING: &str = "1111111111111111111111111111111111111111";
const TIP: &str = "2222222222222222222222222222222222222222";
/// Pinned away from the shipped defaults.
const CONFIG: &[(&str, &str)] = &[
    ("SPIRA_RELEASES", "elsewhere/releases"),
    ("SPIRA_RELEASE_REPO", "file:///elsewhere/relrepo"),
    ("SPIRA_GH_INTAKE_REPO", "elsewhere/intake"),
    ("SPIRA_GH", "elsewhere/gh"),
    ("SPIRA_RUN", "elsewhere/run"),
    ("SPIRA_QUEUE_DIR", "elsewhere/queue"),
    ("SPIRA_HOME_REPO_SHIPS_RELEASE", "1"),
];

fn registered() -> (task_declaration::Declaration, runtime::event::Registration) {
    registration_with_row::<Decide>(DECLARATION, ROW, CONFIG)
}

fn boot(declared: &task_declaration::Declaration) -> (&'static str, EventKind) {
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    (stream, tick)
}

/// A release running the landed tip whose verify fails, which is one condition for the operator
/// in `Local` mode, and under `Release` a release trailing its base.
fn trailing(mode: Mode) -> String {
    let running = if mode == Mode::Local { TIP } else { RUNNING };
    serde_json::to_string(&Snapshot {
        repo: "r/home".into(),
        mode,
        activated: Some("rel-1".into()),
        manifest_commit: Some(running.into()),
        base: Some("local/main".into()),
        tip: Some(TIP.into()),
        verify: Verify { ok: mode != Mode::Local, out: "hash mismatch".into() },
        behind: Some(2),
        ..Snapshot::default()
    })
    .unwrap()
}

fn requests(rig: &TaskRig, name: &str) -> Vec<String> {
    rig.requested().iter().filter(|q| q.name == name).map(|q| q.input.clone()).collect()
}

fn rig(mode: Mode) -> TaskRig {
    let snapshot = trailing(mode);
    TaskRig::new(1, registered().1)
        .expect("the row boots")
        .double(OBSERVE, move |_| Ok(snapshot.clone()))
        .double(ESCALATE, |_| Ok("asked".into()))
        .double(LOG, |_| Ok("logged".into()))
        .double(REFRESH, |_| Ok("refreshed".into()))
}

#[test_id(tcc7exf)]
#[test]
fn the_directory_alone_declares_the_four_requests_their_pools_the_seven_keys_and_no_cause_in_the_store() {
    let (declared, _) = registered();
    assert_eq!(declared.name, NAME);
    assert_eq!(declared.stream.as_deref(), Some("watch.skew"));
    assert_eq!(declared.effects, [OBSERVE, ESCALATE, LOG, REFRESH]);
    assert_eq!(declared.keys.len(), 7);
    assert_eq!((declared.wakes.len(), declared.reads.len()), (0, 0));
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert!(declared.signal.is_empty());
    let pool = |name: &str| declared.pools.get(name).copied();
    assert_eq!(pool(OBSERVE), Some(task_declaration::Pool::Git));
    assert_eq!(pool(REFRESH), Some(task_declaration::Pool::Git));
    assert_eq!(pool(ESCALATE), Some(task_declaration::Pool::Store));
    assert_eq!(pool(LOG), None, "the log line runs in the host pool, the default");
}

#[test_id(tfexpo6)]
#[test]
fn the_row_wakes_on_any_ref_the_release_directory_its_tags_and_the_repository_map_and_at_most_hourly() {
    let (declared, _) = registered();
    let pins = Pins::of(CONFIG, Path::new("run"));
    let wake = declared_wake::<Decide>(&declared, &pins);
    assert_eq!(wake.topics, ["ref/#"]);
    assert_eq!(
        wake.files,
        [
            PathBuf::from("elsewhere/releases/.tags"),
            PathBuf::from("elsewhere/releases"),
            pins.repo_map.clone(),
        ]
    );
    assert_eq!(wake.min_gap_ms, 3_600_000);
}

#[test_id(t3zagpl)]
#[test]
fn a_wake_asks_the_host_snapshot_and_a_release_trailing_its_base_is_asked_to_the_operator_once() {
    let (declared, _) = registered();
    let (stream, tick) = boot(&declared);
    let mut rig = rig(Mode::Local);
    rig.tick(stream, tick.clone()).unwrap();
    assert_eq!(requests(&rig, OBSERVE).len(), 1);
    let asked: Vec<Question> =
        requests(&rig, ESCALATE).iter().map(|i| serde_json::from_str(i).unwrap()).collect();
    assert_eq!(asked.len(), 1, "{:?}", rig.requested());
    assert!(asked[0].body.contains("LOCAL-TAMPERED") && asked[0].body.contains("hash mismatch"));
    rig.advance(3_600_000).unwrap();
    rig.tick(stream, tick).unwrap();
    assert_eq!(requests(&rig, ESCALATE).len(), 1, "a condition already asked is not asked again");
}

#[test_id(tkuomil)]
#[test]
fn two_conditions_raised_in_one_pass_are_both_requested_and_neither_is_refused_as_in_flight() {
    let (declared, _) = registered();
    let (stream, tick) = boot(&declared);
    let snapshot = serde_json::to_string(&Snapshot {
        manifest_commit: Some(RUNNING.into()),
        ..serde_json::from_str(&trailing(Mode::Local)).unwrap()
    })
    .unwrap();
    let mut rig = TaskRig::new(1, registered().1)
        .expect("the row boots")
        .double(OBSERVE, move |_| Ok(snapshot.clone()))
        .double(ESCALATE, |_| Ok("asked".into()));
    rig.tick(stream, tick).unwrap();
    let refused: Vec<_> = rig
        .wide_records()
        .into_iter()
        .filter(|r| r.get("unit") == Some(&"effect.refused".into()))
        .collect();
    assert!(refused.is_empty(), "{refused:?}");
    assert_eq!(requests(&rig, ESCALATE).len(), 2, "{:?}", rig.requested());
}

#[test_id(ti3v72b)]
#[test]
fn the_state_the_earlier_release_journaled_is_resumed_so_a_condition_already_asked_is_not_asked_again() {
    let (declared, _) = registered();
    let (stream, tick) = boot(&declared);
    let mut first = rig(Mode::Local);
    first.tick(stream, tick.clone()).unwrap();
    let journaled = first
        .journaled()
        .iter()
        .rev()
        .find(|e| e.stream.0 == stream && e.kind.tag == STATE)
        .map(|e| e.kind.body.clone())
        .expect("the turn journals its carry");
    let carried: Carry = serde_json::from_str(&journaled).unwrap();
    assert_eq!(carried.escalated.len(), 1);

    let mut resumed = rig(Mode::Local);
    resumed.deliver(stream, EventKind::new(STATE, &journaled)).unwrap();
    resumed.tick(stream, tick.clone()).unwrap();
    assert_eq!(requests(&resumed, OBSERVE).len(), 1);
    assert!(requests(&resumed, ESCALATE).is_empty(), "{:?}", resumed.requested());

    let mut fresh = rig(Mode::Local);
    fresh.tick(stream, tick).unwrap();
    assert_eq!(requests(&fresh, ESCALATE).len(), 1);
}

#[test_id(txr0s8a)]
#[test]
fn a_release_trailing_its_base_is_asked_refreshed_keyed_by_the_tip_and_a_snapshot_that_failed_or_was_lost_asks_nothing() {
    let (declared, _) = registered();
    let (stream, tick) = boot(&declared);
    let mut rig = rig(Mode::Release);
    rig.tick(stream, tick.clone()).unwrap();
    let refresh: Vec<_> = rig.requested().iter().filter(|q| q.name == REFRESH).collect();
    assert_eq!(refresh.len(), 1, "{:?}", rig.requested());
    assert_eq!(refresh[0].key, format!("watch.skew:refresh:r/home:{TIP}"));
    assert_eq!(refresh[0].input, "r/home");

    let mut down = TaskRig::new(1, registered().1)
        .unwrap()
        .double(OBSERVE, |_| Err("worker-git exited".into()));
    down.tick(stream, tick.clone()).unwrap();
    assert!(requests(&down, ESCALATE).is_empty() && requests(&down, REFRESH).is_empty());

    let mut lost = TaskRig::new(1, registered().1).unwrap().hanging(OBSERVE);
    lost.tick(stream, tick).unwrap();
    lost.reopen(registered().1).unwrap();
    lost.boot_again().unwrap();
    assert!(requests(&lost, ESCALATE).is_empty() && requests(&lost, REFRESH).is_empty());
}
