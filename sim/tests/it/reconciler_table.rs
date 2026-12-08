//! The reconciler's row table on the simulator's virtual clock: what wakes a row, what a restart
//! keeps, and what an idle hour costs. Rows observe an in-memory world.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use reconciler_engine::table::{
    Awaiting, Engine, EngineConfig, Judgement, MemIncidents, MemRecords, Observation, Parts, Reads,
    Stepped, Wake,
};
use runtime::ports::VirtualClock;
use serde_json::json;
use sim::Sim;

const MINUTE: u64 = 60_000;
const BACKSTOP: u64 = 5 * MINUTE;

struct Rig {
    gaps: Arc<Mutex<[f64; 3]>>,
    steps: Arc<Mutex<Vec<(String, f64)>>>,
    observes: Arc<AtomicU64>,
    clock: VirtualClock,
    records: MemRecords,
    incidents: MemIncidents,
}

impl Rig {
    fn new(gaps: [f64; 3]) -> Rig {
        Rig {
            gaps: Arc::new(Mutex::new(gaps)),
            steps: Arc::default(),
            observes: Arc::default(),
            clock: VirtualClock::new(0),
            records: MemRecords::default(),
            incidents: MemIncidents::default(),
        }
    }

    fn engine(&self) -> Engine {
        let cfg = EngineConfig {
            backstop_ms: BACKSTOP,
            step_budget: 3,
            handoff: 3,
            grace_ms: 10 * MINUTE,
        };
        let mut engine = Engine::new(
            cfg,
            Arc::new(self.clock.clone()),
            Box::new(self.records.clone()),
            Box::new(self.incidents.clone()),
        );
        for (i, name) in ["alpha", "beta", "gamma"].into_iter().enumerate() {
            let (gaps, observes, steps) =
                (self.gaps.clone(), self.observes.clone(), self.steps.clone());
            let row = name.to_string();
            let parts = Parts::named(name)
                .desired(|| Some(json!(0)))
                .observe(move || {
                    observes.fetch_add(1, Ordering::SeqCst);
                    Observation::Known(json!(gaps.lock().unwrap()[i]))
                })
                .gap(|_, observed| observed.as_f64().unwrap_or(f64::NAN))
                .step(&format!("unit-{name}"), move |gap| {
                    steps.lock().unwrap().push((row.clone(), gap));
                    Stepped {
                        label: "restart".into(),
                        expected_gap: 0.0,
                        horizon_ms: 2 * MINUTE,
                    }
                })
                .judge(|a: &Awaiting, now| {
                    if now <= a.expected_gap {
                        Judgement::Effective
                    } else {
                        Judgement::Ineffectual
                    }
                })
                .reads(Reads {
                    prefixes: vec![format!("{name}/")],
                    ..Reads::default()
                });
            engine.register_parts(parts).unwrap();
        }
        engine
    }

    fn engine_factory(&self) -> impl Fn() -> Engine {
        let (clock, records, incidents) = (
            self.clock.clone(),
            self.records.clone(),
            self.incidents.clone(),
        );
        let (gaps, observes, steps) =
            (self.gaps.clone(), self.observes.clone(), self.steps.clone());
        move || {
            Rig {
                gaps: gaps.clone(),
                steps: steps.clone(),
                observes: observes.clone(),
                clock: clock.clone(),
                records: records.clone(),
                incidents: incidents.clone(),
            }
            .engine()
        }
    }

    fn taken(&self) -> Vec<(String, f64)> {
        std::mem::take(&mut *self.steps.lock().unwrap())
    }
}

#[test_id(tr6sa3m)]
#[test]
fn a_store_change_runs_only_its_row_and_a_backstop_tick_runs_every_row_to_the_same_step() {
    let mut sim = Sim::new(11);
    let seeded = [
        sim.rng.range(1, 50) as f64,
        sim.rng.range(1, 50) as f64,
        sim.rng.range(1, 50) as f64,
    ];
    let (woken, ticked) = (Rig::new(seeded), Rig::new(seeded));
    let (mut by_event, mut by_timer) = (woken.engine(), ticked.engine());
    let ran = Arc::new(Mutex::new((Vec::new(), Vec::new())));
    let (clock_a, clock_b, out) = (woken.clock.clone(), ticked.clock.clone(), ran.clone());
    sim.add_scenario(
        "store-change",
        Box::new(move |s| {
            clock_a.advance_to(s.now);
            out.lock().unwrap().0 = by_event.wake(&Wake::Store("beta/key".into())).ran;
        }),
    );
    let out = ran.clone();
    sim.add_scenario(
        "backstop",
        Box::new(move |s| {
            clock_b.advance_to(s.now);
            out.lock().unwrap().1 = by_timer.tick().expect("the backstop period has passed").ran;
        }),
    );
    sim.schedule_step(BACKSTOP, "store-change");
    sim.schedule_step(BACKSTOP, "backstop");
    sim.run();
    let (by_store, by_backstop) = ran.lock().unwrap().clone();
    assert_eq!(by_store, ["beta"]);
    assert_eq!(by_backstop, ["alpha", "beta", "gamma"]);
    let beta_from_event = woken.taken();
    let beta_from_timer: Vec<_> = ticked
        .taken()
        .into_iter()
        .filter(|(r, _)| r == "beta")
        .collect();
    assert_eq!(beta_from_event, [("beta".to_string(), seeded[1])]);
    assert_eq!(beta_from_event, beta_from_timer);
}

#[test_id(tm2k9xe)]
#[test]
fn a_step_then_a_restart_then_a_pass_before_the_judges_time_takes_no_second_step() {
    let rig = Rig::new([7.0, 0.0, 0.0]);
    let mut sim = Sim::new(5);
    let engine = Arc::new(Mutex::new(rig.engine()));
    let (first, clock) = (engine.clone(), rig.clock.clone());
    sim.add_scenario(
        "step",
        Box::new(move |s| {
            clock.advance_to(s.now);
            first.lock().unwrap().wake(&Wake::Backstop);
        }),
    );
    let (rebuilt, clock, again) = (engine.clone(), rig.clock.clone(), rig.engine_factory());
    sim.add_scenario(
        "restart-and-pass",
        Box::new(move |s| {
            clock.advance_to(s.now);
            *rebuilt.lock().unwrap() = again();
            rebuilt.lock().unwrap().wake(&Wake::Backstop);
        }),
    );
    sim.schedule_step(MINUTE, "step");
    sim.schedule_step(2 * MINUTE, "restart-and-pass");
    sim.run();
    assert_eq!(rig.taken(), [("alpha".to_string(), 7.0)]);
}

#[test_id(tf4w8nz)]
#[test]
fn an_idle_hour_with_registered_rows_observes_only_on_the_backstop_and_writes_no_bytes() {
    let rig = Rig::new([0.0; 3]);
    let mut engine = rig.engine();
    let mut sim = Sim::new(3);
    let (clock, passes) = (rig.clock.clone(), Arc::new(AtomicU64::new(0)));
    let counted = passes.clone();
    sim.add_scenario(
        "tick",
        Box::new(move |s| {
            clock.advance_to(s.now);
            if let Some(report) = engine.tick() {
                assert_eq!(report.satisfied.len(), 3);
                counted.fetch_add(1, Ordering::SeqCst);
            }
            assert!(engine.next_due_ms() > s.now);
            s.schedule_step(engine.next_due_ms(), "tick");
        }),
    );
    sim.schedule_step(0, "tick");
    sim.run_until(3_600_000);
    assert_eq!(
        passes.load(Ordering::SeqCst),
        12,
        "one backstop pass every five minutes"
    );
    assert_eq!(rig.observes.load(Ordering::SeqCst), 36);
    assert_eq!(rig.records.writes(), 0);
}

/// A row whose step never shrinks its gap, driven on its own wake-ups through the simulator.
fn stuck_engine(rig: &Rig, declares_step: bool) -> Engine {
    let cfg = EngineConfig {
        backstop_ms: BACKSTOP,
        step_budget: 3,
        handoff: 3,
        grace_ms: 10 * MINUTE,
    };
    let mut engine = Engine::new(
        cfg,
        Arc::new(rig.clock.clone()),
        Box::new(rig.records.clone()),
        Box::new(rig.incidents.clone()),
    );
    let (gaps, steps) = (rig.gaps.clone(), rig.steps.clone());
    let parts = Parts::named("stuck")
        .desired(|| Some(json!(0)))
        .observe(move || Observation::Known(json!(gaps.lock().unwrap()[0])))
        .gap(|_, observed| observed.as_f64().unwrap_or(f64::NAN))
        .judge(|a: &Awaiting, now| {
            if now <= a.expected_gap {
                Judgement::Effective
            } else {
                Judgement::Ineffectual
            }
        })
        .reads(Reads {
            prefixes: vec!["stuck/".into()],
            ..Reads::default()
        });
    let parts = if declares_step {
        parts.step("unit-stuck", move |gap| {
            steps.lock().unwrap().push(("stuck".into(), gap));
            Stepped {
                label: "restart".into(),
                expected_gap: 0.0,
                horizon_ms: MINUTE,
            }
        })
    } else {
        parts.no_step("unit-stuck")
    };
    engine.register_parts(parts).unwrap();
    engine
}

fn run_engine(rig: &Rig, engine: Engine, until: u64, changes: &[(u64, f64)]) -> Sim {
    let mut sim = Sim::new(9);
    let (engine, clock) = (Arc::new(Mutex::new(engine)), rig.clock.clone());
    let (due, gaps) = (clock.clone(), rig.gaps.clone());
    sim.add_scenario(
        "wake",
        Box::new(move |s| {
            due.advance_to(s.now);
            let mut e = engine.lock().unwrap();
            if s.now >= e.next_due_ms() {
                e.wake(&Wake::Backstop);
            }
            s.schedule_step(e.next_due_ms().max(s.now + 1), "wake");
        }),
    );
    for (n, (at, gap)) in changes.iter().copied().enumerate() {
        let (gaps, name) = (gaps.clone(), format!("set-{n}"));
        sim.add_scenario(&name, Box::new(move |_| gaps.lock().unwrap()[0] = gap));
        sim.schedule_step(at, &name);
    }
    sim.schedule_step(0, "wake");
    sim.run_until(until);
    sim
}

#[test_id(toyekxf)]
#[test]
fn a_step_that_never_shrinks_its_gap_is_taken_three_times_with_doubling_backoff_then_one_incident_names_each(
) {
    let rig = Rig::new([5.0, 0.0, 0.0]);
    run_engine(&rig, stuck_engine(&rig, true), 3 * 3_600_000, &[]);
    let taken = rig.taken();
    assert_eq!(taken.len(), 3, "{taken:?}");
    let raised = rig.incidents.raised();
    assert_eq!(raised.len(), 1);
    assert_eq!(raised[0].reference, "reconciler:stuck");
    for n in 1..=3 {
        assert!(
            raised[0].body.contains(&format!("  {n}. ")),
            "step {n} missing:\n{}",
            raised[0].body
        );
    }
    assert_eq!(
        raised[0].body.matches("measured 5, ineffectual").count(),
        3,
        "{}",
        raised[0].body
    );
    let at: Vec<u64> = raised[0]
        .body
        .lines()
        .filter(|l| l.contains("restart"))
        .map(|l| {
            l.split("ms")
                .next()
                .unwrap()
                .rsplit(' ')
                .next()
                .unwrap()
                .parse()
                .unwrap()
        })
        .collect();
    assert_eq!(at.len(), 3);
    assert!(at[2] - at[1] > at[1] - at[0], "the backoff doubles: {at:?}");
}

#[test_id(tefe73c)]
#[test]
fn a_handed_off_gap_standing_ten_more_backstops_files_nothing_more_and_a_reopened_gap_is_the_same_reference(
) {
    let rig = Rig::new([5.0, 0.0, 0.0]);
    let hour = 3_600_000;
    let mut sim = run_engine(
        &rig,
        stuck_engine(&rig, true),
        hour,
        &[(2 * hour, 0.0), (2 * hour + 2 * BACKSTOP, 5.0)],
    );
    assert_eq!((rig.taken().len(), rig.incidents.raised().len()), (3, 1));
    sim.run_until(hour + 10 * BACKSTOP);
    assert_eq!(
        (rig.taken().len(), rig.incidents.raised().len()),
        (0, 1),
        "ten more backstop periods change nothing"
    );
    sim.run_until(5 * hour);
    assert_eq!(rig.taken().len(), 3, "the reopened gap is stepped afresh");
    let refs: Vec<_> = rig
        .incidents
        .raised()
        .into_iter()
        .map(|r| r.reference)
        .collect();
    assert_eq!(refs, ["reconciler:stuck", "reconciler:stuck"]);
}

#[test_id(tm3fnan)]
#[test]
fn a_row_with_no_declared_step_whose_gap_stands_past_grace_files_one_incident_and_takes_no_step() {
    let rig = Rig::new([5.0, 0.0, 0.0]);
    run_engine(&rig, stuck_engine(&rig, false), 2 * 3_600_000, &[]);
    assert!(rig.taken().is_empty());
    assert_eq!(rig.incidents.raised().len(), 1);
}
