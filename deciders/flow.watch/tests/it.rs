//! `flow.watch` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by the causes it declares, asking `worker-host` to read the flow and
//! judging nothing.

use std::collections::BTreeMap;
use std::path::Path;

use decider::Decider;
use deciders::flow_watch::{Decide, NAME, OBSERVE, WORLD_STATE_TOPIC};
use runtime::taskrig::TaskRig;

use super::registration_with_row;

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
/// Pinned away from the shipped defaults.
const LOOK_GAP_S: u64 = 47;
const CONFIG: &[(&str, &str)] = &[
    ("SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS", "47"),
    ("SPIRA_FLOW_BASELINE_HOURS", "12"),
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

fn asked(rig: &TaskRig, name: &str) -> usize {
    rig.requested().iter().filter(|q| q.name == name).count()
}

#[test_id(ttzoyqg)]
#[test]
fn the_directory_alone_declares_the_one_request_the_causes_the_two_keys_and_a_backstop() {
    let (declared, _) = registered();
    assert_eq!(declared.name, NAME);
    assert_eq!(declared.effects, [OBSERVE]);
    assert_eq!(declared.wakes, ["lifecycle/", "planning/"]);
    assert_eq!(declared.reads, ["readiness/", "locks/lifecycle/"]);
    assert_eq!(declared.keys.len(), 2);
    assert_eq!(
        declared.period.map(|p| p.duty),
        Some(task_declaration::Duty::Backstop),
        "the flow monitor keeps the slow backstop"
    );
    assert!(declared.pools.values().all(|p| format!("{p:?}") == "Store"));
    assert_eq!(declared.pools.len(), 1, "the request runs in the store pool");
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

#[test_id(tv8gkwj)]
#[test]
fn a_look_that_failed_or_was_lost_at_a_restart_is_made_again_a_gap_later_and_mails_nothing() {
    let (stream, tick) = boot();
    let mut failed = TaskRig::new(1, registered().1)
        .expect("the row boots")
        .double(OBSERVE, |_| Err("worker-host exited".into()));
    failed.tick(stream, tick.clone()).unwrap();
    failed.advance(LOOK_GAP_S * 1000).unwrap();
    assert_eq!(asked(&failed, OBSERVE), 2, "{:?}", failed.requested());
    assert_eq!(asked(&failed, OBSERVE), failed.requested().len());

    let mut lost = TaskRig::new(1, registered().1).unwrap().hanging(OBSERVE);
    lost.tick(stream, tick).unwrap();
    lost.reopen(registered().1).unwrap();
    lost.boot_again().unwrap();
    assert_eq!(asked(&lost, OBSERVE), lost.requested().len());
}

/// A backlog at twice its baseline, read at `now`. It carries every reading a judging pass took,
/// so a pass that still judged one would answer it.
fn doubled_backlog(now: u64) -> String {
    serde_json::json!({
        "now": now, "halted": false, "export": {"Ok": null},
        "velocity_floor": null, "dwell_limit": null,
        "backlog": {"Ok": 40}, "baseline": {"Ok": 20.0},
        "velocity": {"Ok": []},
        "stage": {"Ok": {"dwell": [], "round_health": [0, 0, 0, 0], "rework": [0, 0, 0.0], "regression": []}},
        "slots": {"Err": "no rows yet"},
        "next_change": now + 3_600,
    })
    .to_string()
}

#[test_id(t2hhldd)]
#[test]
fn a_backlog_held_at_twice_its_baseline_is_read_again_and_nothing_is_requested_but_the_read() {
    let (stream, tick) = boot();
    let looks = std::sync::atomic::AtomicU64::new(0);
    let mut rig = TaskRig::new(1, registered().1)
        .unwrap()
        .double(OBSERVE, move |_| {
            let look = looks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(doubled_backlog(1_000 + look * 3_600))
        });
    rig.tick(stream, tick).unwrap();
    rig.advance(4_600_000).unwrap();
    assert!(asked(&rig, OBSERVE) >= 2, "{:?}", rig.requested());
    let others: Vec<_> = rig
        .requested()
        .iter()
        .filter(|q| q.name != OBSERVE)
        .collect();
    assert!(others.is_empty(), "{others:?}");
}
