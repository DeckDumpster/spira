//! `flow.watch` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by the causes it declares, asking `worker-host` to read the flow and
//! record the verdicts, and resuming the state the earlier release journaled.

use std::collections::BTreeMap;
use std::path::Path;

use decider::Decider;
use deciders::flow_watch::{
    Carry, Decide, FlowSnapshot, MAIL, NAME, OBSERVE, STATE, STATUS, WORLD_STATE_TOPIC,
};
use runtime::taskrig::TaskRig;

use super::registration_with_row;

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
/// Pinned away from the shipped defaults.
const LOOK_GAP_S: u64 = 47;
const CONFIG: &[(&str, &str)] = &[
    ("SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS", "47"),
    ("SPIRA_FLOW_WINDOW_HOURS", "0.25"),
    ("SPIRA_FLOW_BASELINE_HOURS", "12"),
    ("SPIRA_FLOW_GRACE_SECS", "0"),
    ("SPIRA_FLOW_UNOBSERVABLE_GRACE_SECS", "1000000"),
    ("SPIRA_FLOW_REWORK_WINDOW_HOURS", "3"),
    ("SPIRA_RECONCILER_SHADOW_KINDS", ""),
];

fn registered() -> (task_declaration::Declaration, runtime::event::Registration) {
    registration_with_row::<Decide>(DECLARATION, ROW, CONFIG)
}

fn boot() -> (&'static str, runtime::EventKind) {
    let declared = registered().0;
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    (stream, tick)
}

/// A world whose reopens outrun its landings over a full baseline of history, read at `now`.
fn overrun(now: u64) -> String {
    let mut snap = FlowSnapshot::halted(now);
    snap.halted = false;
    snap.export = Ok(());
    snap.stage = Ok(deciders::flow_watch::Stage {
        dwell: vec![],
        round_health: (0, 0, 0, 0),
        rework: (3, 0, 24.0),
        regression: vec![],
    });
    serde_json::to_string(&snap).unwrap()
}

fn asked(rig: &TaskRig, name: &str) -> usize {
    rig.requested().iter().filter(|q| q.name == name).count()
}

#[test_id(ttzoyqg)]
#[test]
fn the_directory_alone_declares_the_three_requests_the_causes_the_seven_keys_and_a_backstop() {
    let (declared, _) = registered();
    assert_eq!(declared.name, NAME);
    assert_eq!(declared.effects, [OBSERVE, STATUS, MAIL]);
    assert_eq!(declared.wakes, ["lifecycle/", "planning/"]);
    assert_eq!(declared.reads, ["readiness/", "locks/lifecycle/"]);
    assert_eq!(declared.keys.len(), 7);
    assert_eq!(
        declared.period.map(|p| p.duty),
        Some(task_declaration::Duty::Backstop),
        "the flow monitor keeps the slow backstop"
    );
    assert!(declared.pools.values().all(|p| format!("{p:?}") == "Store"));
    assert_eq!(declared.pools.len(), 3, "each request runs in the store pool");
}

struct Pins {
    config: BTreeMap<String, String>,
    run: std::path::PathBuf,
}

impl task_kernel::Settings for Pins {
    fn task_config(&self) -> &BTreeMap<String, String> {
        &self.config
    }
    fn run_dir(&self) -> &Path {
        &self.run
    }
    fn queue_dir(&self) -> &Path {
        Path::new("")
    }
    fn repo_map(&self) -> &Path {
        Path::new("")
    }
    fn wiki(&self) -> &Path {
        Path::new("")
    }
    fn observing(&self, _: &str) -> bool {
        false
    }
}

#[test_id(ta7sr8o)]
#[test]
fn the_row_wakes_on_the_bead_stage_checkpoint_the_slots_samples_and_the_worlds_halt() {
    let pins = Pins {
        config: CONFIG.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        run: "run".into(),
    };
    let watched = task_kernel::decide::watched::<Decide, _>(&pins);
    assert_eq!(
        watched,
        [
            Path::new("run/tsd/.bead-stage-checkpoint-lifecycle.json"),
            Path::new("run/tsd/slots.jsonl")
        ]
    );
    assert_eq!(Decide::TOPICS, [WORLD_STATE_TOPIC]);
}

fn rig(observe: Result<String, String>) -> TaskRig {
    TaskRig::new(1, registered().1)
        .expect("the row boots")
        .double(OBSERVE, move |_| observe.clone())
        .double(STATUS, |_| Ok(String::new()))
        .double(MAIL, |_| Ok(String::new()))
}

#[test_id(tniaql3)]
#[test]
fn a_gap_is_mailed_once_and_the_carry_it_journaled_is_resumed_across_a_restart() {
    let (stream, tick) = boot();
    let mut rig = rig(Ok(overrun(1_000)));
    rig.tick(stream, tick).unwrap();
    assert_eq!((asked(&rig, OBSERVE), asked(&rig, MAIL), asked(&rig, STATUS)), (1, 1, 1));
    let journaled: Vec<Carry> = rig
        .journaled()
        .iter()
        .filter(|e| e.stream.0 == stream && e.kind.tag == STATE)
        .map(|e| serde_json::from_str(&e.kind.body).unwrap())
        .collect();
    assert_eq!(
        journaled.last().and_then(|c| c.alerted.get("flow:rework")),
        Some(&1_000)
    );
    rig.reopen(registered().1).unwrap();
    rig.boot_again().unwrap();
    assert_eq!(asked(&rig, OBSERVE), 2, "the restart looks again");
    assert_eq!(asked(&rig, MAIL), 1, "the alerted streak came back with the carry");
}

#[test_id(tv8gkwj)]
#[test]
fn a_look_that_failed_or_was_lost_at_a_restart_is_made_again_a_gap_later_and_mails_nothing() {
    let (stream, tick) = boot();
    let mut failed = rig(Err("worker-host exited".into()));
    failed.tick(stream, tick.clone()).unwrap();
    failed.advance(LOOK_GAP_S * 1000).unwrap();
    assert_eq!(asked(&failed, OBSERVE), 2, "{:?}", failed.requested());
    assert_eq!(asked(&failed, MAIL), 0);

    let mut lost = TaskRig::new(1, registered().1).unwrap().hanging(OBSERVE);
    lost.tick(stream, tick).unwrap();
    lost.reopen(registered().1).unwrap();
    lost.boot_again().unwrap();
    assert_eq!(asked(&lost, MAIL), 0);
}
