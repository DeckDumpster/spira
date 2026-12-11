//! `sentinel-call` through the scheduler's own call path: the task composed from its decider's
//! directory alone, woken by the causes it declares, the claim view handed to it as the fact it
//! declares, and its requests for the program that runs them.

use std::sync::Arc;

use deciders::sentinel_call as sc;
use runtime::event::EventKind;
use runtime::journal::{Journal, StateRow, Turn};
use runtime::taskrig::TaskRig;
use task_kernel::shape;

use super::{names, registered, rig_of, Given};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");

fn claim_view(ready: usize) -> String {
    let beads: Vec<_> = (0..ready)
        .map(|i| serde_json::json!({"row": {"id": format!("sp-{i}"), "state": "READY"}}))
        .collect();
    serde_json::json!({"rev": 7, "beads": beads}).to_string()
}

fn world(asked: &sc::ObserveIn) -> Result<String, String> {
    let mut snap = sc::Snapshot {
        roster: vec!["builder".into()],
        runes: [("builder".to_string(), sc::RuneCfg::default())].into(),
        urgent: Some(vec![]),
        express_ready: Some(0),
        max_live: Some(4),
        max_dwarves: Some(4),
        ..sc::Snapshot::default()
    };
    if asked.recheck.is_none() {
        let view: serde_json::Value = serde_json::from_str(
            asked
                .claimable
                .as_deref()
                .ok_or("no claim view was handed over")?,
        )
        .map_err(|e| e.to_string())?;
        let ready = view["beads"].as_array().map_or(0, |b| b.len());
        snap.ready_by_rune = [("builder".to_string(), Some(ready as u32))].into();
    }
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

fn composed(given: Arc<Given>) -> (TaskRig, String, EventKind, task_declaration::Declaration) {
    let (declared, reg) = registered::<sc::Decide>(DECLARATION, ROW, &[]);
    let (rig, stream, tick) = rig_of(&declared, reg, given);
    let rig = rig
        .double(sc::OBSERVE, |input| {
            world(&serde_json::from_str(input).map_err(|e| e.to_string())?)
        })
        .double(sc::UNIT_START, |_| Ok("started".into()))
        .double(sc::METRIC, |_| Ok("pushed".into()));
    (rig, stream, tick, declared)
}

fn observes(rig: &TaskRig) -> Vec<sc::ObserveIn> {
    rig.requested()
        .iter()
        .filter(|r| r.name == sc::OBSERVE)
        .map(|r| serde_json::from_str(&r.input).expect("an observe input is json"))
        .collect()
}

#[test_id(tj1q8vz)]
#[test]
fn the_task_registers_from_its_directory_alone_and_its_tick_asks_for_the_observe_and_the_start_it_decides(
) {
    let given = Arc::new(Given::of(&[(sc::CLAIMABLE, &claim_view(1))]));
    let (mut rig, stream, tick, declared) = composed(given);
    assert_eq!(declared.name, sc::NAME);
    assert_eq!(declared.stream.as_deref(), Some(sc::STREAM));
    rig.tick(&stream, tick).expect("the tick runs");
    let asked: Vec<String> = names(&rig);
    assert_eq!(
        asked,
        [sc::OBSERVE, sc::OBSERVE, sc::UNIT_START, sc::METRIC],
        "the pass's observe, its re-check, the start and its count"
    );
    let starts: Vec<sc::Start> = rig
        .requested()
        .iter()
        .filter(|r| r.name == sc::UNIT_START)
        .map(|r| serde_json::from_str(&r.input).expect("a start input is json"))
        .collect();
    assert_eq!(
        starts.iter().map(|s| s.rune.as_str()).collect::<Vec<_>>(),
        ["builder"]
    );
}

#[test_id(tc6fj8b)]
#[test]
fn a_call_wanted_heard_from_another_tasks_stream_is_observed_and_its_answers_reach_the_start() {
    let given = Arc::new(Given::of(&[(sc::CLAIMABLE, &claim_view(1))]));
    let (mut rig, _, _, declared) = composed(given);
    assert_eq!(declared.name, sc::NAME);
    rig.deliver("task.call-wanted", EventKind::new(sc::CALL_WANTED, ""))
        .expect("the call.wanted lands");
    assert_eq!(
        names(&rig),
        [sc::OBSERVE, sc::OBSERVE, sc::UNIT_START, sc::METRIC],
        "{:?}",
        rig.requested()
    );
}

#[test_id(t4nv2ke)]
#[test]
fn the_claim_rows_are_a_declared_fact_the_observe_is_handed_and_no_request_of_the_task_is_a_control_store_call(
) {
    let view = claim_view(2);
    let given = Arc::new(Given::of(&[(sc::CLAIMABLE, &view)]));
    let (mut rig, stream, tick, declared) = composed(given.clone());
    assert!(declared.effects.iter().all(|e| e != decider::STORE_CALL));
    rig.tick(&stream, tick).expect("the tick runs");
    let asked = given.asked.lock().unwrap().clone();
    assert!(
        asked
            .iter()
            .any(|a| matches!(a, decider::Ask::Read { fact, .. } if fact == sc::CLAIMABLE)),
        "the claim view is declared: {asked:?}"
    );
    let first = &observes(&rig)[0];
    assert_eq!(first.claimable.as_deref(), Some(view.as_str()));
    assert!(
        names(&rig).iter().all(|n| n != decider::STORE_CALL),
        "{:?}",
        names(&rig)
    );
}

#[test_id(tm9sw5r)]
#[test]
fn the_stream_state_and_call_wanted_tags_are_the_ones_the_shape_routes_and_watchers_read() {
    assert_eq!(sc::STREAM, shape::SENTINEL_CALL_STREAM);
    assert_eq!(sc::STATE, shape::SENTINEL_CALL_STATE);
    assert_eq!(sc::CALL_WANTED, shape::CALL_WANTED);
    assert_eq!(
        runtime_host_stream(ROW),
        sc::STREAM,
        "the row the directory holds journals where the watchers look"
    );
}

fn runtime_host_stream(row: &str) -> String {
    let mut declared = task_declaration::parse(DECLARATION).expect("the declaration parses");
    task_declaration::parse_row(&mut declared, row).expect("the row parses");
    declared.stream.expect("the row names a stream")
}

#[test_id(tp7dq3x)]
#[test]
fn a_paused_account_is_noted_only_in_memory_and_looked_at_again_when_the_pause_ends() {
    const PAUSE_MS: u64 = 600_000;
    let (declared, reg) = registered::<sc::Decide>(DECLARATION, ROW, &[]);
    let (rig, stream, tick) = rig_of(&declared, reg, Arc::new(Given::default()));
    let ends_s = (rig.now() + PAUSE_MS) / 1000;
    let mut rig = rig.with_sweep().double(sc::OBSERVE, move |_| {
        let snap = sc::Snapshot {
            capacity: sc::Capacity::Paused,
            capacity_ends_s: Some(ends_s as i64),
            roster: vec!["builder".into()],
            ready_by_rune: [("builder".to_string(), Some(1))].into(),
            urgent: Some(vec![]),
            express_ready: Some(0),
            ..sc::Snapshot::default()
        };
        serde_json::to_string(&snap).map_err(|e| e.to_string())
    });
    rig.tick(&stream, tick).expect("the tick runs");
    assert_eq!(observes(&rig).len(), 1);
    assert!(
        rig.journaled().iter().all(|e| e.kind.tag != sc::REFUSED),
        "the refusal is journaled"
    );
    rig.advance(PAUSE_MS - 30_000).expect("the clock runs");
    assert_eq!(
        observes(&rig).len(),
        1,
        "looked again before the pause ended"
    );
    rig.advance(60_000).expect("the clock runs");
    assert_eq!(
        observes(&rig).len(),
        2,
        "not looked at again when the pause ended"
    );
    assert!(rig.requested().iter().all(|q| q.name != sc::UNIT_START));
}

#[test_id(tk2ra8w)]
#[test]
fn the_first_turn_after_a_restart_acts_on_the_reading_and_the_started_unit_the_earlier_release_journaled(
) {
    let (declared, reg) = registered::<sc::Decide>(DECLARATION, ROW, &[]);
    let (mut rig, stream, tick) = rig_of(&declared, reg, Arc::new(Given::default()));
    let reading = sc::Reading {
        ready_by_rune: [("builder".to_string(), Some(3))].into(),
        urgent: Some(vec![]),
        express_ready: Some(0),
        ..sc::Reading::default()
    };
    let unit = unit_model::UnitHandle::of(sc::NAME, "builder-7-1")
        .expect("a unit name")
        .name;
    let row = |skey: String, value: serde_json::Value| StateRow {
        task: declared.name.clone(),
        skey,
        value: value.to_string(),
        at: 0,
    };
    rig.journal
        .commit(&Turn {
            state: vec![
                row("state".into(), serde_json::json!("idle")),
                row("reading".into(), serde_json::to_value(&reading).unwrap()),
                row(
                    runtime::rows::entry_key("in_flight", &unit),
                    serde_json::json!({"key": unit, "value": "builder"}),
                ),
            ],
            tasks: [declared.name.clone()].into(),
            ..Turn::default()
        })
        .expect("the carry is stored");
    let (_, reg) = registered::<sc::Decide>(DECLARATION, ROW, &[]);
    rig.reopen(reg).expect("the runtime restarts");
    let mut rig = rig.double(sc::OBSERVE, |_| {
        Err("the world is not read in this test".into())
    });
    rig.tick(&stream, tick).expect("the tick runs");
    let first = &observes(&rig)[0];
    assert_eq!(
        first.reading.as_ref(),
        Some(&reading),
        "the reading the earlier release journaled is the one the observe reuses"
    );
    assert!(
        rig.requested().iter().all(|r| r.name != sc::UNIT_START),
        "nothing is started twice: {:?}",
        names(&rig)
    );
}
