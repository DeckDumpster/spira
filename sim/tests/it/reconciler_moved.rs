//! The checks that were the structural pass's six invariants, now rows: each seeds its gap in a
//! world on the virtual clock. A row whose owner has a verb closes the gap in one judged step;
//! a row with none declared files one incident once the gap has stood past grace.

use std::sync::{Arc, Mutex};

use reconciler::rows::duties::{duty_row, Duty};
use reconciler::{Check, Remedy};
use reconciler_engine::core::RawStatus;
use reconciler_engine::table::{Engine, EngineConfig, MemIncidents, MemRecords, Wake};
use runtime::ports::VirtualClock;

const SECOND: u64 = 1000;
const BACKSTOP: u64 = 300 * SECOND;
const JUDGE_AFTER: u64 = 120 * SECOND;
const GRACE: u64 = 600 * SECOND;

const MOVED: [Duty; 6] = [
    Duty::Cockpit,
    Duty::Release,
    Duty::UntaggedImages,
    Duty::QueueLockAge,
    Duty::EpicEdges,
    Duty::MainHealth,
];

struct Rig {
    clock: VirtualClock,
    engine: Engine,
    incidents: MemIncidents,
    open: Arc<Mutex<u32>>,
    verbs: Arc<Mutex<u32>>,
}

fn rig(duty: Duty, gaps: u32) -> Rig {
    let clock = VirtualClock::new(0);
    let incidents = MemIncidents::default();
    let cfg = EngineConfig {
        backstop_ms: BACKSTOP,
        step_budget: 3,
        handoff: 3,
        grace_ms: GRACE,
    };
    let mut engine = Engine::new(
        cfg,
        Arc::new(clock.clone()),
        Box::new(MemRecords::default()),
        Box::new(incidents.clone()),
    );
    let open = Arc::new(Mutex::new(gaps));
    let verbs: Arc<Mutex<u32>> = Arc::default();
    let (looks, acts, counted) = (open.clone(), open.clone(), verbs.clone());
    let remedy = if duty.declares_step() {
        Remedy::Command {
            program: "owner-verb".into(),
            args: vec![],
        }
    } else {
        Remedy::Escalate
    };
    let observe = move || {
        let n = *looks.lock().unwrap();
        Ok((0..n)
            .map(|i| Check {
                key: format!("{}:{i}", duty.name()),
                raw: RawStatus::Gap {
                    desired: "as declared".into(),
                    observed: "not so".into(),
                    since_hint: None,
                },
                remedy: remedy.clone(),
            })
            .collect())
    };
    let run = move |_: &Check| {
        *counted.lock().unwrap() += 1;
        let mut open = acts.lock().unwrap();
        *open = open.saturating_sub(1);
    };
    engine
        .register_parts(duty_row(duty, &[], observe, run, JUDGE_AFTER))
        .unwrap();
    Rig {
        clock,
        engine,
        incidents,
        open,
        verbs,
    }
}

#[test_id(tptab7i)]
#[test]
fn a_moved_check_whose_owner_has_a_verb_closes_its_seeded_gap_in_one_judged_step() {
    for duty in MOVED.into_iter().filter(|d| d.declares_step()) {
        let mut rig = rig(duty, 1);
        rig.clock.advance_to(BACKSTOP);
        let first = rig.engine.wake(&Wake::Backstop);
        assert_eq!(first.stepped, [duty.name()], "{}", duty.name());
        assert_eq!(*rig.verbs.lock().unwrap(), 1, "{}: one step", duty.name());
        rig.clock.advance_to(BACKSTOP + JUDGE_AFTER);
        let second = rig.engine.wake(&Wake::Backstop);
        assert_eq!(second.satisfied, [duty.name()], "{}", duty.name());
        assert!(
            rig.incidents.raised().is_empty(),
            "{}: nothing handed on",
            duty.name()
        );
        assert_eq!(*rig.open.lock().unwrap(), 0);
    }
}

#[test_id(twpr3fz)]
#[test]
fn a_moved_check_with_no_step_declared_files_one_incident_after_grace_and_takes_no_step() {
    for duty in MOVED.into_iter().filter(|d| !d.declares_step()) {
        let mut rig = rig(duty, 1);
        rig.clock.advance_to(BACKSTOP);
        let early = rig.engine.wake(&Wake::Backstop);
        assert!(
            early.stepped.is_empty() && early.handed_off.is_empty(),
            "{}: grace not yet past",
            duty.name()
        );
        for n in 1..=4 {
            rig.clock.advance_to(BACKSTOP * (n + 1));
            rig.engine.wake(&Wake::Backstop);
        }
        let raised = rig.incidents.raised();
        assert_eq!(
            raised.len(),
            1,
            "{}: one incident however long the gap stands",
            duty.name()
        );
        assert!(
            raised[0].reference.contains(duty.name()),
            "{}",
            raised[0].reference
        );
        assert_eq!(*rig.verbs.lock().unwrap(), 0, "{}: no step", duty.name());
    }
}

#[test_id(t5fhn9d)]
#[test]
fn every_moved_check_is_a_row_the_engine_registers_beside_the_others_without_sharing_a_resource() {
    let clock = VirtualClock::new(0);
    let cfg = EngineConfig {
        backstop_ms: BACKSTOP,
        step_budget: 3,
        handoff: 3,
        grace_ms: GRACE,
    };
    let mut engine = Engine::new(
        cfg,
        Arc::new(clock),
        Box::new(MemRecords::default()),
        Box::new(MemIncidents::default()),
    );
    for duty in Duty::ALL {
        engine
            .register_parts(duty_row(
                duty,
                &["u.service".into()],
                || Ok(vec![]),
                |_| {},
                JUDGE_AFTER,
            ))
            .unwrap_or_else(|e| panic!("{}: {e}", duty.name()));
    }
    assert_eq!(engine.row_names().len(), Duty::ALL.len());
}
