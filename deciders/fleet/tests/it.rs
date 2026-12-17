//! `fleet` through the scheduler's own call path: the row composed from its declaration, the engine
//! fetching the claim view, the host program's count of live dwarves answered at its boundary, and
//! the builder call it asks for reaching the sentinel call's stream.

use std::sync::Arc;

use runtime::taskrig::TaskRig;

use super::{registered, registration};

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
        .map(|i| serde_json::json!({"bead_id": format!("sp-{i}"), "verdict": "claimable", "runes": ["builder"], "row": {"holds": []}}))
        .collect();
    serde_json::json!({"beads": beads}).to_string()
}

fn rig(
    live: Result<&'static str, &'static str>,
) -> (TaskRig, &'static str, runtime::event::EventKind) {
    rig_with_room(live, 5)
}

/// The fleet beside a sentinel call whose last pass left `room` to start.
fn rig_with_room(
    live: Result<&'static str, &'static str>,
    room: i64,
) -> (TaskRig, &'static str, runtime::event::EventKind) {
    rig_seeing(live, room, claims(3))
}

fn rig_seeing(
    live: Result<&'static str, &'static str>,
    room: i64,
    view: String,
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
    let (scheduler_declared, scheduler) = registered::<deciders::sentinel_call::Decide>(
        include_str!("../../sentinel-call/task.toml"),
        include_str!("../../sentinel-call/row.toml"),
        &[],
    );
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let build_disk = deciders::sentinel_call::plan::BUILD_DISK;
    let held = 5 - room;
    let mut rig = TaskRig::among(1, vec![reg, scheduler])
        .expect("the rows boot")
        .with_facts(Arc::new(Claims(view)))
        .double(deciders::sentinel_call::OBSERVE, move |_| {
            let snap = deciders::sentinel_call::Snapshot {
                roster: vec!["builder".into()],
                runes: [(
                    "builder".to_string(),
                    deciders::sentinel_call::RuneCfg {
                        elastic: true,
                        uses: vec![build_disk.into()],
                        ..Default::default()
                    },
                )]
                .into(),
                ready_by_rune: [("builder".to_string(), Some(0))].into(),
                live_by_rune: [("builder".to_string(), held as u32)].into(),
                class_limits: [(build_disk.to_string(), 5)].into(),
                urgent: Some(vec![]),
                express_ready: Some(0),
                max_live: Some(9),
                max_dwarves: Some(9),
                ..Default::default()
            };
            serde_json::to_string(&snap).map_err(|e| e.to_string())
        })
        .double("unit.live_dwarves", move |_| {
            live.map(str::to_string).map_err(str::to_string)
        });
    let (_, scheduler_stream, scheduler_tick) = task_kernel::decide::boot_on(
        &scheduler_declared.name,
        scheduler_declared.stream.as_deref(),
        scheduler_declared.tick.as_deref(),
    );
    rig.tick(scheduler_stream, scheduler_tick).expect("the scheduler ticks");
    rig.advance(0).expect("the scheduler passes");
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

#[test_id(tpq3x5m)]
#[test]
fn a_scheduler_with_no_room_over_a_full_class_is_no_gap_and_asks_for_no_call() {
    let (mut rig, stream, tick) = rig_with_room(Ok(r#"{"live":5}"#), 0);
    rig.tick(stream, tick).expect("the tick runs");
    rig.advance(0).expect("the turn runs");
    assert!(calls(&rig).is_empty());
}

#[test_id(t9dralg)]
#[test]
fn a_claimable_row_that_no_rune_takes_asks_for_no_call() {
    for (runes, asked) in [
        (r#"[]"#, &[][..]),
        (r#"["builder"]"#, &[r#"{"rune":"reconciler"}"#][..]),
    ] {
        let view = format!(
            r#"{{"beads":[{{"verdict":"claimable","runes":{runes},"row":{{"holds":[]}}}}]}}"#
        );
        let (mut rig, stream, tick) = rig_seeing(Ok(r#"{"live":0}"#), 5, view);
        rig.tick(stream, tick).expect("the tick runs");
        rig.advance(0).expect("the turn runs");
        assert_eq!(calls(&rig), asked, "runes {runes}");
    }
}
