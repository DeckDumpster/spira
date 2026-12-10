//! `sweep.target` registered from its own declaration alone and driven through the engine.

use deciders::sweep_target as st;
use runtime::taskrig::TaskRig;

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");
const CONFIG: &[(&str, &str)] = &[
    ("SPIRA_REAP_DISK_FLOOR_GIB", "50"),
    ("SPIRA_REAP_IDLE_SECS", "21600"),
    ("SPIRA_RUN", "/run/x"),
    ("SPIRA_HAND_TARGET_ROOTS", "/hand"),
    ("SPIRA_HAND_TARGET_IDLE_SECS", "3600"),
];

fn snapshot() -> String {
    serde_json::json!({
        "free_bytes": 1u64 << 30,
        "floor_bytes": 50u64 << 30,
        "idle_secs_min": 21_600,
        "candidates": [{"id": "sp-a", "target": "wt/sp-a/target", "idle_secs": 90_000,
            "busy": false, "bytes": 1u64 << 30}],
        "foreign_stale": [{"path": "fc/r/runs/1", "age_secs": 4_000, "busy": false, "bytes": 1}],
        "hand_stale": [],
        "next_stale_in_secs": 60
    })
    .to_string()
}

fn rig() -> (TaskRig, &'static str, runtime::event::EventKind) {
    let (_, reg) = registration::<st::Decide>(DECLARATION, CONFIG);
    let (_, stream, tick) = task_kernel::decide::boot(st::NAME);
    let rig = TaskRig::new(1, reg)
        .expect("the row boots from its declaration")
        .double(st::OBSERVE, |_| Ok(snapshot()))
        .double(st::REMOVE_TARGET, |_| Ok("1".into()))
        .double(st::REMOVE_FOREIGN_RUN, |_| Ok("1".into()));
    (rig, stream, tick)
}

#[test_id(t37ifxs)]
#[test]
fn a_woken_sweep_observes_then_removes_the_stale_run_and_the_idle_target_by_their_keys() {
    let (mut rig, stream, tick) = rig();
    rig.tick(stream, tick).expect("the wake runs");
    rig.advance(0).expect("the turns that follow run");
    let asked: Vec<(String, String)> = rig
        .requested()
        .iter()
        .map(|q| (q.name.clone(), q.key.clone()))
        .collect();
    assert_eq!(
        asked.first().map(|(n, _)| n.as_str()),
        Some(st::OBSERVE),
        "{asked:?}"
    );
    assert!(
        asked.contains(&(st::REMOVE_FOREIGN_RUN.into(), "fc/r/runs/1".into())),
        "{asked:?}"
    );
    assert!(
        asked.contains(&(st::REMOVE_TARGET.into(), "wt/sp-a/target".into())),
        "{asked:?}"
    );
}
