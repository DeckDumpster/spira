//! `queue-stranded-runs` through the scheduler's own call path: the row composed from its
//! declaration hears a job's forge deliveries, which arm and disarm the deadline it carries, and
//! wakes when the earliest falls due.

use std::collections::BTreeMap;

use runtime::event::{ForgeChanged, FORGE_STREAM};
use runtime::taskrig::TaskRig;
use runtime::ForgeKind;

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");
const MIN_AGE_SECS: u64 = 420;

fn rig() -> TaskRig {
    let (declared, reg) = registration::<deciders::queue_stranded_runs::Decide>(
        DECLARATION,
        &[
            ("SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS", "3600"),
            ("SPIRA_RECONCILER_INEFFECTUAL_HANDOFF", "3"),
            ("SPIRA_RECONCILER_GRACE_SECS", "600"),
            ("SPIRA_INCIDENT_PRIORITY", "3"),
            ("SPIRA_INCIDENT_LABEL", "incident"),
            ("SPIRA_SCOPE_LABEL", "spira-test"),
            ("SPIRA_STRANDED_RUNNER_MIN_AGE", &MIN_AGE_SECS.to_string()),
            ("SPIRA_RECONCILER_CANCEL_WAIT_SECS", "30"),
        ],
    );
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .double(deciders::reconciler_wire::STRANDED_READ, |_| {
            Ok(r#"{"repos":[]}"#.to_string())
        });
    rig.tick(stream, tick).expect("the boot tick runs");
    rig
}

fn job(rig: &mut TaskRig, kind: ForgeKind, number: u64) {
    let change = ForgeChanged {
        repository: "o/r".into(),
        kind,
        number: Some(number),
        made_ms: None,
    };
    rig.deliver(FORGE_STREAM, change.kind())
        .expect("the delivery runs");
    rig.advance(0).expect("the turn runs");
}

fn deadlines(rig: &TaskRig) -> BTreeMap<String, u64> {
    let tag = format!("{}.state", deciders::queue_stranded_runs::NAME);
    rig.journaled()
        .iter()
        .rev()
        .find(|e| e.kind.tag == tag)
        .map(|e| serde_json::from_str::<deciders::queue_stranded_runs::Carry>(&e.kind.body))
        .transpose()
        .expect("the carry parses")
        .map(|c| c.stranded)
        .unwrap_or_default()
}

fn reads(rig: &TaskRig) -> usize {
    rig.requested()
        .iter()
        .filter(|q| q.name == deciders::reconciler_wire::STRANDED_READ)
        .count()
}

#[test_id(t6k2d26)]
#[test]
fn the_composed_row_is_woken_by_a_jobs_queued_and_left_queue_deliveries() {
    assert_eq!(
        task_kernel::forge_of!(deciders::queue_stranded_runs::Decide),
        [ForgeKind::JobQueued, ForgeKind::JobLeftQueue]
    );
}

#[test_id(tokyuhf)]
#[test]
fn a_queued_delivery_arms_a_deadline_the_row_wakes_for_and_reads_the_forge_at() {
    let mut rig = rig();
    let queued_at = rig.now();
    job(&mut rig, ForgeKind::JobQueued, 7);
    assert_eq!(
        deadlines(&rig),
        BTreeMap::from([("o/r#7".to_string(), queued_at + MIN_AGE_SECS * 1000)])
    );
    assert_eq!(reads(&rig), 0, "the forge is not read before the deadline");
    rig.advance(MIN_AGE_SECS * 1000).expect("the clock moves");
    assert_eq!(reads(&rig), 1, "the deadline's wake reads the forge");
}

#[test_id(t6xzozu)]
#[test]
fn a_job_leaving_the_queue_disarms_its_deadline_and_the_forge_is_never_read() {
    let mut rig = rig();
    job(&mut rig, ForgeKind::JobQueued, 7);
    job(&mut rig, ForgeKind::JobLeftQueue, 7);
    assert!(deadlines(&rig).is_empty());
    rig.advance(MIN_AGE_SECS * 1000).expect("the clock moves");
    assert_eq!(reads(&rig), 0);
}
