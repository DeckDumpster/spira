//! `gate.worker` registered from its own declaration alone and driven through the engine, over
//! a journal holding the rows the previous runtime wrote.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use deciders::gate_worker as gw;
use runtime::journal::{Journal, StateRow, Turn};
use runtime::event::{TopicChanged, TOPIC_STREAM};
use runtime::taskrig::TaskRig;

use super::{declared_wake, registration, Pins};

const DECLARATION: &str = include_str!("../task.toml");
const CONFIG: &[(&str, &str)] = &[
        ("SPIRA_GATE_TIMEOUT", "600"),
    ("SPIRA_GATE_LOCK_WAIT", ""),
    ("SPIRA_RUN", "run/x"),
    ("SPIRA_BUILD_CPU_WEIGHT", ""),
    ("SPIRA_GATE_IO_SOME_AVG10_MAX", "20"),
    ("SPIRA_GATE_CPU_SOME_AVG10_MAX", "80"),
    ("SPIRA_GATE_MEM_AVAILABLE_MIN_MIB", "1024"),
    ("SPIRA_ROUND_VM_STATE_DIR", "round-vm"),
];

fn job() -> gw::Job {
    gw::Job {
        repo: "r".into(),
        branch: "b".into(),
        tip: "t1".into(),
        bead: "sp-x".into(),
        priority: 1,
        ..gw::Job::default()
    }
}

type Shared = Arc<Mutex<gw::Snapshot>>;

fn rig(snapshot: &Shared) -> (TaskRig, &'static str, runtime::event::EventKind) {
    let (_, reg) = registration::<gw::Decide>(DECLARATION, CONFIG);
    let (_, stream, tick) = task_kernel::decide::boot(gw::NAME);
    let seen = snapshot.clone();
    let rig = TaskRig::new(1, reg)
        .expect("the row boots from its declaration")
        .double(gw::OBSERVE, move |_| {
            Ok(serde_json::to_string(&*seen.lock().unwrap()).unwrap())
        })
        .double(gw::CLAIM, |_| Ok(String::new()))
        .double(gw::TIP, |_| Ok("t1".into()))
        .double(gw::COMPLETE, |_| Ok(String::new()))
        .double(gw::RETAIN_OUTPUT, |_| Ok(String::new()))
        .double(gw::DISCARD, |_| Ok(String::new()))
        .double(gw::RECOVER, |_| Ok(String::new()))
        .double(gw::WITHDRAW, |_| Ok(String::new()))
        .double(gw::UNIT_START, |_| Ok(String::new()));
    (rig, stream, tick)
}

fn count(rig: &TaskRig, name: &str) -> usize {
    rig.requested().iter().filter(|q| q.name == name).count()
}

fn woken(rig: &mut TaskRig, stream: &str, tick: &runtime::event::EventKind) {
    rig.tick(stream, tick.clone()).expect("the wake runs");
    rig.advance(0).expect("the turns that follow run");
}

/// The rows the previous runtime journaled for one slot gating a started leg.
fn gating_rows() -> Vec<StateRow> {
    let slot = r#"{"state":"gating","job":{"repo":"r","branch":"b","tip":"t1","bead":"sp-x","fix":false,"priority":1,"enqueued_ms":0},"started_ms":10,"leg_started":true}"#;
    [("slot/0000", slot), ("width", "2")]
        .into_iter()
        .map(|(skey, value)| StateRow {
            task: gw::NAME.into(),
            skey: skey.into(),
            value: value.into(),
            at: 0,
        })
        .collect()
}

fn ended(rc: i32) -> gw::Snapshot {
    gw::Snapshot {
        legs: BTreeMap::from([(
            0,
            gw::Leg {
                running: false,
                rc: Some(rc),
                verdict: Some("PASS".into()),
                reason: None,
            },
        )]),
        run_dir: "run/x".into(),
        ..gw::Snapshot::default()
    }
}

#[test_id(tezr0s8)]
#[test]
fn a_woken_worker_claims_the_queued_job_and_asks_its_branch_tip() {
    let snapshot: Shared = Arc::new(Mutex::new(gw::Snapshot {
        inbox: vec![job()],
        run_dir: "run/x".into(),
        ..gw::Snapshot::default()
    }));
    let (mut rig, stream, tick) = rig(&snapshot);
    woken(&mut rig, stream, &tick);
    let claim = rig
        .requested()
        .iter()
        .find(|q| q.name == gw::CLAIM)
        .expect("the job is claimed")
        .clone();
    assert_eq!(claim.key, job().key());
    assert_eq!(count(&rig, gw::TIP), 1);
    assert_eq!(
        count(&rig, gw::UNIT_START),
        1,
        "a matching tip starts the gate leg"
    );
}

#[test_id(t04qpm1)]
#[test]
fn a_gate_journaled_as_running_by_the_previous_runtime_is_taken_up_again_and_completed_once() {
    let snapshot: Shared = Arc::new(Mutex::new(ended(0)));
    let (mut rig, stream, tick) = rig(&snapshot);
    rig.journal
        .commit(&Turn {
            state: gating_rows(),
            tasks: [gw::NAME.to_string()].into(),
            ..Turn::default()
        })
        .expect("the rows are stored");
    let (_, reg) = registration::<gw::Decide>(DECLARATION, CONFIG);
    rig.reopen(reg).expect("the runtime restarts");
    woken(&mut rig, stream, &tick);
    woken(&mut rig, stream, &tick);
    let done: Vec<_> = rig
        .requested()
        .iter()
        .filter(|q| q.name == gw::COMPLETE)
        .map(|q| q.key.clone())
        .collect();
    assert_eq!(done, [format!("done/{}", job().key())]);
    assert_eq!(
        count(&rig, gw::CLAIM),
        0,
        "the held job is not claimed again"
    );
}

#[test_id(ttpdod3)]
#[test]
fn a_leg_still_running_at_the_restart_is_left_alone_and_filed_when_it_ends() {
    let snapshot: Shared = Arc::new(Mutex::new(gw::Snapshot {
        legs: BTreeMap::from([(
            0,
            gw::Leg {
                running: true,
                ..gw::Leg::default()
            },
        )]),
        run_dir: "run/x".into(),
        ..gw::Snapshot::default()
    }));
    let (mut rig, stream, tick) = rig(&snapshot);
    rig.journal
        .commit(&Turn {
            state: gating_rows(),
            tasks: [gw::NAME.to_string()].into(),
            ..Turn::default()
        })
        .expect("the rows are stored");
    let (_, reg) = registration::<gw::Decide>(DECLARATION, CONFIG);
    rig.reopen(reg).expect("the runtime restarts");
    woken(&mut rig, stream, &tick);
    assert_eq!(count(&rig, gw::COMPLETE), 0);
    *snapshot.lock().unwrap() = ended(1);
    woken(&mut rig, stream, &tick);
    assert_eq!(count(&rig, gw::COMPLETE), 1);
    assert_eq!(count(&rig, gw::RETAIN_OUTPUT), 0, "a pass keeps no output");
}

/// One slot as the previous runtime journaled it in `state`, with the job of `healthy` and no
/// base environment (a slot of that release has none).
fn rows_of(state: &str) -> Vec<StateRow> {
    let slot = format!(
        r#"{{"state":"{state}","job":{{"repo":"r","branch":"b","tip":"t1","bead":"sp-x","fix":false,"priority":1,"enqueued_ms":0}},"started_ms":10}}"#
    );
    [("slot/0000", slot), ("width", "2".to_string())]
        .into_iter()
        .map(|(skey, value)| StateRow {
            task: gw::NAME.into(),
            skey: skey.into(),
            value,
            at: 0,
        })
        .collect()
}

#[test_id(tbd729h)]
#[test]
fn a_slot_journaled_waiting_on_an_answer_is_recovered_once_it_has_waited_too_long_after_the_restart(
) {
    for state in ["claimed", "filing", "dropped"] {
        let snapshot: Shared = Arc::new(Mutex::new(gw::Snapshot {
            run_dir: "run/x".into(),
            ..gw::Snapshot::default()
        }));
        let (mut rig, stream, tick) = rig(&snapshot);
        rig.journal
            .commit(&Turn {
                state: rows_of(state),
                tasks: [gw::NAME.to_string()].into(),
                ..Turn::default()
            })
            .expect("the rows are stored");
        let (_, reg) = registration::<gw::Decide>(DECLARATION, CONFIG);
        rig.reopen(reg).expect("the runtime restarts");
        woken(&mut rig, stream, &tick);
        assert_eq!(count(&rig, gw::RECOVER), 0, "{state}: not yet");
        rig.advance(gw::STUCK_MS + 1_000).expect("time passes");
        woken(&mut rig, stream, &tick);
        let recovered: Vec<_> = rig
            .requested()
            .iter()
            .filter(|q| q.name == gw::RECOVER)
            .map(|q| q.key.clone())
            .collect();
        assert_eq!(recovered, ["0"], "{state}");
        assert_eq!(count(&rig, gw::COMPLETE), 0, "{state}");
    }
}

#[test_id(tamejeq)]
#[test]
fn a_bead_state_message_sending_an_item_back_withdraws_its_gate_and_one_that_does_not_asks_nothing() {
    let run = testkit::TempDir::new("gate-worker-withdraw");
    let (declared, reg) = registration::<gw::Decide>(DECLARATION, CONFIG);
    let wake = declared_wake::<gw::Decide>(&declared, &Pins::of(CONFIG, run.path()));
    let snapshot: Shared = Arc::new(Mutex::new(gw::Snapshot::default()));
    let seen = snapshot.clone();
    let (_, stream, tick) = task_kernel::decide::boot(gw::NAME);
    let mut rig = TaskRig::new(1, reg.with_wake(wake))
        .expect("the row boots from its declaration")
        .double(gw::OBSERVE, move |_| {
            Ok(serde_json::to_string(&*seen.lock().unwrap()).unwrap())
        })
        .double(gw::WITHDRAW, |_| Ok(String::new()))
        .with_sweep();
    rig.tick(stream, tick).unwrap();
    let said = |rig: &mut TaskRig, bead: &str, from: &str, to: &str| {
        let payload = serde_json::json!({"state": to, "from": from}).to_string();
        let delivery = TopicChanged {
            topic: format!("bead/{bead}/state"),
            payload,
        };
        rig.deliver(TOPIC_STREAM, delivery.kind()).unwrap();
        rig.advance(gw::CADENCE_MS).unwrap();
    };
    said(&mut rig, "sp-a", "WORKING", "SUBMITTED");
    assert_eq!(count(&rig, gw::WITHDRAW), 0);
    said(&mut rig, "sp-a", "SUBMITTED", "REWORK");
    let withdrawn: Vec<_> = rig
        .requested()
        .iter()
        .filter(|q| q.name == gw::WITHDRAW)
        .map(|q| q.key.clone())
        .collect();
    assert_eq!(withdrawn, ["sp-a"]);
}
