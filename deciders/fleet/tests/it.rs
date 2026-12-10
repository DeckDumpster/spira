//! `fleet` through the scheduler's own call path: the row composed from its declaration, the engine
//! fetching the claim view, the host program's count of live dwarves answered at its boundary, and
//! the builder call it asks for reaching the sentinel call's stream.

use std::sync::Arc;

use runtime::taskrig::TaskRig;

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");

struct Claims(String);

impl runtime::facts::FactSource for Claims {
    fn fetch(&self, _: &str, _: &[decider::Ask]) -> Result<decider::Facts, String> {
        Ok(decider::Facts {
            reads: [("claimable".to_string(), self.0.clone())].into(),
            ..decider::Facts::default()
        })
    }
}

fn claims(judged: usize) -> String {
    let beads: Vec<_> = (0..judged)
        .map(|i| serde_json::json!({"bead_id": format!("sp-{i}"), "verdict": "claimable", "row": {"holds": []}}))
        .collect();
    serde_json::json!({"beads": beads}).to_string()
}

fn rig(
    live: Result<&'static str, &'static str>,
) -> (TaskRig, &'static str, runtime::event::EventKind) {
    let (declared, reg) = registration::<deciders::fleet::Decide>(
        DECLARATION,
        &[
            ("SPIRA_MAX_LIVE_DWARVES", "6"),
            ("SPIRA_MAX_DWARVES", "9"),
            ("SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS", "60"),
            ("SPIRA_RECONCILER_INEFFECTUAL_HANDOFF", "3"),
            ("SPIRA_RECONCILER_GRACE_SECS", "600"),
            ("SPIRA_INCIDENT_PRIORITY", "3"),
            ("SPIRA_INCIDENT_LABEL", "incident"),
            ("SPIRA_SCOPE_LABEL", "spira-test"),
        ],
    );
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(Claims(claims(3))))
        .double("unit.live_dwarves", move |_| {
            live.map(str::to_string).map_err(str::to_string)
        });
    (rig, stream, tick)
}

fn calls(rig: &TaskRig) -> Vec<String> {
    rig.journaled()
        .into_iter()
        .filter(|e| e.stream.0 == "task.sentinel-call" && e.kind.tag == "call.wanted")
        .map(|e| e.kind.body)
        .collect()
}

#[test_id(tyg1i9w)]
#[test]
fn a_wake_with_work_waiting_and_room_under_the_ceiling_asks_the_sentinel_call_for_a_builder() {
    let (mut rig, stream, tick) = rig(Ok(r#"{"live":4}"#));
    rig.tick(stream, tick).expect("the tick runs");
    rig.advance(0).expect("the turn runs");
    assert_eq!(calls(&rig), [r#"{"rune":"reconciler"}"#]);
}

#[test_id(t1n73ve)]
#[test]
fn a_host_program_that_does_not_answer_leaves_the_fleet_alone() {
    let (mut rig, stream, tick) = rig(Err("worker-host is not running"));
    rig.tick(stream, tick).expect("the tick runs");
    rig.advance(0).expect("the turn runs");
    assert!(calls(&rig).is_empty());
    assert!(rig
        .requested()
        .iter()
        .any(|r| r.name == "unit.live_dwarves"));
}
