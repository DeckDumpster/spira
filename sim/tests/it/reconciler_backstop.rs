//! A dropped event of each class leaves the state it would have corrected wrong for at most one
//! backstop period: the backstop pass finds the gap and the report counts it as found by the timer.
//! With the event delivered the correction is the event's and the timer finds nothing.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use reconciler::rows::duties::{duty_row, Duty};
use reconciler::{Check, Remedy};
use reconciler_engine::core::RawStatus;
use reconciler_engine::table::{
    Engine, EngineConfig, Judgement, MemIncidents, MemRecords, Observation, Parts, Reads, Stepped,
    Wake,
};
use runtime::ports::VirtualClock;
use serde_json::json;
use sim::Sim;

const SECOND: u64 = 1000;
const BACKSTOP: u64 = 300 * SECOND;
const JUDGE_AFTER: u64 = 120 * SECOND;
const EVENT_AT: u64 = 10 * SECOND;
const UNIT: &str = "spira-sentinel.service";
const WATCHED_FILE: &str = "release/current";

#[derive(Clone, Copy, Debug)]
enum Class {
    StoreChange,
    FileChange,
    UnitEnd,
    ForgeDelivery,
}

impl Class {
    fn row(self) -> &'static str {
        match self {
            Class::StoreChange => "lc-orphans",
            Class::FileChange => "release-checkout",
            Class::UnitEnd => "units",
            Class::ForgeDelivery => "queue-stranded-runs",
        }
    }

    fn event(self) -> Wake {
        match self {
            Class::StoreChange => Wake::Store("batches/b-1".into()),
            Class::FileChange => Wake::File(WATCHED_FILE.into()),
            Class::UnitEnd => Wake::Unit(UNIT.into()),
            Class::ForgeDelivery => Wake::Forge("job_queued".into()),
        }
    }

    /// The row that reads this class's event over a world with one gap, and the verb that closes it.
    fn parts(self, gap: &Arc<AtomicBool>, steps: &Arc<Mutex<u32>>) -> Parts {
        let (looks, acts) = (gap.clone(), (gap.clone(), steps.clone()));
        let duty = match self {
            Class::StoreChange => Duty::LcOrphans,
            Class::UnitEnd => Duty::Units,
            Class::ForgeDelivery => Duty::StrandedRuns,
            Class::FileChange => {
                return Parts::named(self.row())
                    .desired(|| Some(json!(0)))
                    .observe(move || {
                        Observation::Known(json!(u8::from(looks.load(Ordering::SeqCst))))
                    })
                    .gap(|_, observed| observed.as_f64().unwrap_or(f64::NAN))
                    .step("release-checkout", move |_| {
                        acts.0.store(false, Ordering::SeqCst);
                        *acts.1.lock().unwrap() += 1;
                        Stepped {
                            label: "checkout".into(),
                            expected_gap: 0.0,
                            horizon_ms: JUDGE_AFTER,
                        }
                    })
                    .judge(|_, gap| {
                        if gap == 0.0 {
                            Judgement::Effective
                        } else {
                            Judgement::Ineffectual
                        }
                    })
                    .reads(Reads {
                        files: vec![WATCHED_FILE.into()],
                        backstop: true,
                        ..Reads::default()
                    });
            }
        };
        let key = duty.name();
        duty_row(
            duty,
            &[UNIT.to_string()],
            move || {
                Ok(vec![if looks.load(Ordering::SeqCst) {
                    Check {
                        key: key.into(),
                        raw: RawStatus::Gap {
                            desired: "closed".into(),
                            observed: "open".into(),
                            since_hint: None,
                        },
                        remedy: Remedy::Command {
                            program: "owner-verb".into(),
                            args: vec![key.into()],
                        },
                    }
                } else {
                    Check {
                        key: key.into(),
                        raw: RawStatus::Satisfied,
                        remedy: Remedy::Escalate,
                    }
                }])
            },
            move |_| {
                acts.0.store(false, Ordering::SeqCst);
                *acts.1.lock().unwrap() += 1;
            },
            JUDGE_AFTER,
        )
    }
}

struct Outcome {
    wrong_at: Vec<(u64, bool)>,
    found_by_timer: usize,
    steps: u32,
}

/// The gap is seeded before the first event can arrive; passes run at the event time, the first
/// backstop and a judgement later, and the second backstop.
fn run(class: Class, delivered: bool) -> Outcome {
    let clock = VirtualClock::new(0);
    let cfg = EngineConfig {
        backstop_ms: BACKSTOP,
        step_budget: 3,
        handoff: 3,
        grace_ms: 600 * SECOND,
    };
    let mut engine = Engine::new(
        cfg,
        Arc::new(clock.clone()),
        Box::new(MemRecords::default()),
        Box::new(MemIncidents::default()),
    );
    let (gap, steps) = (Arc::new(AtomicBool::new(true)), Arc::new(Mutex::new(0u32)));
    engine.register_parts(class.parts(&gap, &steps)).unwrap();
    let engine = Arc::new(Mutex::new(engine));
    let found = Arc::new(Mutex::new(0usize));
    let wrong_at: Arc<Mutex<Vec<(u64, bool)>>> = Arc::default();
    let mut sim = Sim::new(41);
    let mut pass = |name: &'static str, at: u64, event: Option<Wake>| {
        let (engine, clock, found, gap, wrong_at) = (
            engine.clone(),
            clock.clone(),
            found.clone(),
            gap.clone(),
            wrong_at.clone(),
        );
        sim.add_scenario(
            name,
            Box::new(move |s| {
                clock.advance_to(s.now);
                let report = match &event {
                    Some(wake) => engine.lock().unwrap().wake(wake),
                    None => engine.lock().unwrap().tick().unwrap_or_default(),
                };
                *found.lock().unwrap() += report.found_by_timer.len();
                wrong_at
                    .lock()
                    .unwrap()
                    .push((s.now, gap.load(Ordering::SeqCst)));
            }),
        );
        sim.schedule_step(at, name);
    };
    if delivered {
        pass("event", EVENT_AT, Some(class.event()));
    }
    pass("quiet", BACKSTOP / 2, Some(Wake::Due));
    pass("first-backstop", BACKSTOP, None);
    pass("judgement", BACKSTOP + JUDGE_AFTER, Some(Wake::Due));
    pass("second-backstop", 2 * BACKSTOP, None);
    sim.run();
    let outcome = Outcome {
        wrong_at: wrong_at.lock().unwrap().clone(),
        found_by_timer: *found.lock().unwrap(),
        steps: *steps.lock().unwrap(),
    };
    outcome
}

fn assert_found_by_the_timer(class: Class) {
    let got = run(class, false);
    let before = got
        .wrong_at
        .iter()
        .find(|(at, _)| *at == BACKSTOP / 2)
        .unwrap();
    assert!(
        before.1,
        "{class:?}: nothing but the timer corrects it: {:?}",
        got.wrong_at
    );
    let at_first_backstop = got.wrong_at.iter().find(|(at, _)| *at == BACKSTOP).unwrap();
    assert!(
        !at_first_backstop.1,
        "{class:?}: still wrong one backstop period on: {:?}",
        got.wrong_at
    );
    assert_eq!(got.found_by_timer, 1, "{class:?}");
    assert_eq!(got.steps, 1, "{class:?}");
}

#[test_id(t3d1lk9)]
#[test]
fn a_dropped_store_change_is_corrected_within_one_backstop_period_and_counted_as_found_by_the_timer(
) {
    assert_found_by_the_timer(Class::StoreChange);
}

#[test_id(twsmutp)]
#[test]
fn a_dropped_file_change_is_corrected_within_one_backstop_period_and_counted_as_found_by_the_timer()
{
    assert_found_by_the_timer(Class::FileChange);
}

#[test_id(t1trq9v)]
#[test]
fn a_dropped_unit_end_is_corrected_within_one_backstop_period_and_counted_as_found_by_the_timer() {
    assert_found_by_the_timer(Class::UnitEnd);
}

#[test_id(tjxrwbs)]
#[test]
fn a_dropped_forge_delivery_is_corrected_within_one_backstop_period_and_counted_as_found_by_the_timer(
) {
    assert_found_by_the_timer(Class::ForgeDelivery);
}

#[test_id(twen3bx)]
#[test]
fn a_delivered_event_of_each_class_corrects_on_the_event_and_the_timer_finds_nothing() {
    for class in [
        Class::StoreChange,
        Class::FileChange,
        Class::UnitEnd,
        Class::ForgeDelivery,
    ] {
        let got = run(class, true);
        let at_event = got.wrong_at.iter().find(|(at, _)| *at == EVENT_AT).unwrap();
        assert!(
            !at_event.1,
            "{class:?}: the event's own pass closes the gap"
        );
        assert_eq!(got.found_by_timer, 0, "{class:?}");
        assert_eq!(got.steps, 1, "{class:?}");
    }
}
