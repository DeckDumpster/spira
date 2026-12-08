//! The duties the reconciler's rows perform, each seeded with a gap in a world of its own on the
//! simulator's virtual clock: one wake takes one bounded step through the owner's verb, the next
//! pass judges it effective, and the pass after finds nothing to do.

use std::sync::{Arc, Mutex};

use reconciler::rows::duties::{duty_row, hold_lift_row, Duty, ElapsedWait};
use reconciler::{Check, Remedy};
use reconciler_engine::core::RawStatus;
use reconciler_engine::table::{
    Engine, EngineConfig, Judgement, MemIncidents, MemRecords, Parts, PassReport, RegisterError,
    Wake,
};
use runtime::ports::VirtualClock;
use sim::Sim;

const SECOND: u64 = 1000;
const BACKSTOP: u64 = 300 * SECOND;
const JUDGE_AFTER: u64 = 120 * SECOND;
const FLOOR: i64 = 10;

fn engine(clock: &VirtualClock) -> Engine {
    let cfg = EngineConfig {
        backstop_ms: BACKSTOP,
        step_budget: 3,
        handoff: 3,
        grace_ms: 600 * SECOND,
    };
    Engine::new(
        cfg,
        Arc::new(clock.clone()),
        Box::new(MemRecords::default()),
        Box::new(MemIncidents::default()),
    )
}

/// What the owner of a duty has open, and every verb it was asked to run.
#[derive(Default)]
struct World {
    open: Mutex<Vec<String>>,
    acted: Mutex<Vec<String>>,
}

impl World {
    fn seeded(open: &[&str]) -> Arc<World> {
        Arc::new(World {
            open: Mutex::new(open.iter().map(|s| s.to_string()).collect()),
            acted: Mutex::default(),
        })
    }

    fn acted(&self) -> Vec<String> {
        self.acted.lock().unwrap().clone()
    }

    fn gap(key: &str, desired: &str, observed: &str, remedy: Remedy) -> Check {
        Check {
            key: key.into(),
            raw: RawStatus::Gap {
                desired: desired.into(),
                observed: observed.into(),
                since_hint: None,
            },
            remedy,
        }
    }

    fn verb(args: &[&str]) -> Remedy {
        Remedy::Command {
            program: "owner-verb".into(),
            args: args.iter().map(|a| a.to_string()).collect(),
        }
    }

    /// The checks the owner's own reader returns for `duty`, as its observer shapes them.
    fn checks(&self, duty: Duty) -> Vec<Check> {
        let open = self.open.lock().unwrap().clone();
        match duty {
            Duty::LcOrphans if open.is_empty() => vec![Check {
                key: "lc-orphan-in-delivery".into(),
                raw: RawStatus::Satisfied,
                remedy: Remedy::Escalate,
            }],
            Duty::LcOrphans => vec![Self::gap(
                "lc-orphan-in-delivery",
                "no item in delivery without an open batch",
                &open.join(" "),
                Self::verb(&["requeue-orphans", "--apply", "--only", &open[0]]),
            )],
            Duty::Disk => open
                .iter()
                .filter_map(|e| e.split_once('='))
                .filter(|(_, free)| free.parse::<i64>().is_ok_and(|f| f < FLOOR))
                .map(|(path, free)| {
                    Self::gap(
                        &format!("disk:{path}"),
                        &format!(">= {FLOOR}% free"),
                        &format!("{free}% free"),
                        Remedy::Sequence(vec![("prune".into(), vec![path.into()])]),
                    )
                })
                .collect(),
            _ => open
                .iter()
                .map(|id| Self::gap(id, "as declared", "not so", Self::verb(&[id])))
                .collect(),
        }
    }

    /// The owner's verb: what it closes is what the check named, and a prune reclaims four points.
    fn run(&self, check: &Check) {
        let mut open = self.open.lock().unwrap();
        match &check.remedy {
            Remedy::Command { args, .. } => {
                let id = args.last().unwrap().clone();
                self.acted.lock().unwrap().push(id.clone());
                open.retain(|o| *o != id);
            }
            Remedy::Sequence(steps) => {
                let path = steps[0].1[0].clone();
                self.acted.lock().unwrap().push(path.clone());
                for entry in open
                    .iter_mut()
                    .filter(|e| e.starts_with(&format!("{path}=")))
                {
                    let free: i64 = entry.split_once('=').unwrap().1.parse().unwrap();
                    *entry = format!("{path}={}", free + 4);
                }
            }
            other => unreachable!("{other:?}"),
        }
    }
}

struct Timeline {
    first: PassReport,
    second: PassReport,
    third: PassReport,
    acted_after_first: Vec<String>,
    recorded_after_third: bool,
}

/// Wakes `wake` at the first backstop, then passes at the judgement and a judgement later.
fn drive(duty: Duty, units: &[String], world: &Arc<World>, wake: Wake) -> Timeline {
    let clock = VirtualClock::new(0);
    let mut engine = engine(&clock);
    let (looks, acts) = (world.clone(), world.clone());
    let parts = duty_row(
        duty,
        units,
        move || Ok(looks.checks(duty)),
        move |check| acts.run(check),
        JUDGE_AFTER,
    );
    engine.register_parts(parts).unwrap();
    let engine = Arc::new(Mutex::new(engine));
    let out: Arc<Mutex<Vec<PassReport>>> = Arc::default();
    let after_first = Arc::new(Mutex::new(Vec::new()));
    let mut sim = Sim::new(31);
    for (n, (name, at)) in [
        ("first", BACKSTOP),
        ("second", BACKSTOP + JUDGE_AFTER),
        ("third", BACKSTOP + 2 * JUDGE_AFTER),
    ]
    .into_iter()
    .enumerate()
    {
        let (engine, clock, out, world, after_first, wake) = (
            engine.clone(),
            clock.clone(),
            out.clone(),
            world.clone(),
            after_first.clone(),
            wake.clone(),
        );
        sim.add_scenario(
            name,
            Box::new(move |s| {
                clock.advance_to(s.now);
                out.lock()
                    .unwrap()
                    .push(engine.lock().unwrap().wake(if n == 0 {
                        &wake
                    } else {
                        &Wake::Backstop
                    }));
                if n == 0 {
                    *after_first.lock().unwrap() = world.acted();
                }
            }),
        );
        sim.schedule_step(at, name);
    }
    sim.run();
    let mut passes = out.lock().unwrap().clone().into_iter();
    let (first, second, third) = (
        passes.next().unwrap(),
        passes.next().unwrap(),
        passes.next().unwrap(),
    );
    let acted_after_first = after_first.lock().unwrap().clone();
    let recorded_after_third = engine.lock().unwrap().record_of(duty.name()).is_some();
    Timeline {
        first,
        second,
        third,
        acted_after_first,
        recorded_after_third,
    }
}

fn assert_one_judged_step_closes_the_gap(duty: Duty, t: &Timeline, seeded: f64, one_verb: &[&str]) {
    let name = duty.name().to_string();
    assert_eq!(
        t.first.gaps,
        [(name.clone(), seeded)],
        "the gap is {seeded} {}",
        duty.gap_unit()
    );
    assert_eq!(t.first.stepped, std::slice::from_ref(&name));
    assert_eq!(
        t.acted_after_first,
        one_verb,
        "one {} and no more",
        duty.verb()
    );
    assert_eq!(t.second.judged, [(name.clone(), Judgement::Effective)]);
    assert_eq!(t.third.satisfied, [name], "{:?}", t.third);
    assert!(!t.recorded_after_third, "a closed gap keeps no record");
}

#[test_id(tkoj41u)]
#[test]
fn a_declared_unit_that_is_not_running_is_started_one_unit_a_step_and_the_step_is_judged_effective()
{
    let world = World::seeded(&["spira-a.service", "spira-b.service"]);
    let t = drive(
        Duty::Units,
        &["spira-a.service".into(), "spira-b.service".into()],
        &world,
        Wake::Unit("spira-b.service".into()),
    );
    assert_one_judged_step_closes_the_gap(Duty::Units, &t, 2.0, &["spira-a.service"]);
    assert_eq!(world.acted(), ["spira-a.service", "spira-b.service"]);
}

#[test_id(t7mqwsw)]
#[test]
fn an_item_in_delivery_with_no_open_batch_is_requeued_one_item_a_step_and_the_step_is_judged_effective(
) {
    let world = World::seeded(&["sp-a", "sp-b"]);
    let t = drive(
        Duty::LcOrphans,
        &[],
        &world,
        Wake::Store("batches/b-1".into()),
    );
    assert_one_judged_step_closes_the_gap(Duty::LcOrphans, &t, 2.0, &["sp-a"]);
}

#[test_id(trpqk6z)]
#[test]
fn a_green_batch_whose_head_is_on_the_land_ref_is_landed_one_batch_a_step_and_the_step_is_judged_effective(
) {
    let world = World::seeded(&["b-1", "b-2"]);
    let t = drive(
        Duty::BatchLanded,
        &[],
        &world,
        Wake::Store("batches/b-2".into()),
    );
    assert_one_judged_step_closes_the_gap(Duty::BatchLanded, &t, 2.0, &["b-1"]);
}

#[test_id(tim25mg)]
#[test]
fn a_certified_branch_that_no_longer_merges_is_ejected_one_branch_a_step_and_the_step_is_judged_effective(
) {
    let world = World::seeded(&["sp-a", "sp-b"]);
    let t = drive(
        Duty::QueueMergeable,
        &[],
        &world,
        Wake::Store("batches/b-3".into()),
    );
    assert_one_judged_step_closes_the_gap(Duty::QueueMergeable, &t, 2.0, &["sp-a"]);
}

#[test_id(tyn9q1c)]
#[test]
fn a_ci_job_stranded_with_no_runner_is_rerun_one_job_a_step_and_the_step_is_judged_effective() {
    let world = World::seeded(&["acme/alpha:77", "acme/alpha:78"]);
    let t = drive(
        Duty::StrandedRuns,
        &[],
        &world,
        Wake::Forge("job_queued".into()),
    );
    assert_one_judged_step_closes_the_gap(Duty::StrandedRuns, &t, 2.0, &["acme/alpha:77"]);
}

#[test_id(tsmhi1w)]
#[test]
fn a_ready_row_that_names_no_item_is_dropped_one_row_a_step_and_the_step_is_judged_effective() {
    let world = World::seeded(&["sp-gone-1", "sp-gone-2"]);
    let t = drive(
        Duty::JunkRow,
        &[],
        &world,
        Wake::Store("lifecycle/sp-gone-1".into()),
    );
    assert_one_judged_step_closes_the_gap(Duty::JunkRow, &t, 2.0, &["sp-gone-1"]);
}

#[test_id(ti4qtnr)]
#[test]
fn a_watched_path_under_its_free_space_floor_is_pruned_one_step_per_path_and_the_step_is_judged_effective(
) {
    let world = World::seeded(&["data=4", "scratch=7", "home=60"]);
    let t = drive(Duty::Disk, &[], &world, Wake::Backstop);
    assert_eq!(
        t.first.gaps,
        [("disk".to_string(), 9.0)],
        "six and three percentage points under the floor"
    );
    assert_eq!(t.first.stepped, ["disk"]);
    assert_eq!(
        t.acted_after_first,
        ["data", "scratch"],
        "one prune step for each path under its floor and none for the path above it"
    );
    assert_eq!(
        t.second.judged,
        [("disk".to_string(), Judgement::Effective)]
    );
    assert_eq!(t.third.satisfied, ["disk"]);
    assert!(!t.recorded_after_third);
}

#[test_id(tt30bse)]
#[test]
fn a_hold_whose_wait_has_elapsed_is_lifted_one_hold_a_step_and_the_step_is_judged_effective() {
    let waits = Arc::new(Mutex::new(vec![
        ElapsedWait {
            bead: "sp-a".into(),
            until: 100,
        },
        ElapsedWait {
            bead: "sp-b".into(),
            until: 200,
        },
    ]));
    let lifted: Arc<Mutex<Vec<String>>> = Arc::default();
    let clock = VirtualClock::new(0);
    let mut engine = engine(&clock);
    let (looks, lifts, seen) = (waits.clone(), waits.clone(), lifted.clone());
    engine
        .register_parts(hold_lift_row(
            move || Ok(looks.lock().unwrap().clone()),
            move |wait| {
                seen.lock().unwrap().push(wait.bead.clone());
                lifts.lock().unwrap().retain(|w| w.bead != wait.bead);
            },
            JUDGE_AFTER,
        ))
        .unwrap();
    clock.advance_to(BACKSTOP);
    let first = engine.wake(&Wake::Store("lifecycle/sp-a".into()));
    assert_eq!(first.gaps, [("hold-lift".to_string(), 2.0)]);
    assert_eq!(first.stepped, ["hold-lift"]);
    assert_eq!(*lifted.lock().unwrap(), ["sp-a"], "one hold, the older");
    clock.advance_to(BACKSTOP + JUDGE_AFTER);
    let second = engine.wake(&Wake::Backstop);
    assert_eq!(
        second.judged,
        [("hold-lift".to_string(), Judgement::Effective)]
    );
    clock.advance_to(BACKSTOP + 2 * JUDGE_AFTER);
    assert_eq!(engine.wake(&Wake::Backstop).satisfied, ["hold-lift"]);
    assert_eq!(*lifted.lock().unwrap(), ["sp-a", "sp-b"]);
}

#[test_id(t64n5j5)]
#[test]
fn a_gap_a_reader_cannot_see_reads_unknown_and_takes_no_step() {
    for duty in Duty::ALL {
        let clock = VirtualClock::new(0);
        let mut engine = engine(&clock);
        let stepped: Arc<Mutex<u32>> = Arc::default();
        let counted = stepped.clone();
        let unreadable = Check {
            key: "k".into(),
            raw: RawStatus::Unobservable {
                reason: "the listing did not answer".into(),
            },
            remedy: Remedy::Escalate,
        };
        engine
            .register_parts(duty_row(
                duty,
                &["u.service".into()],
                move || Ok(vec![unreadable.clone()]),
                move |_| *counted.lock().unwrap() += 1,
                JUDGE_AFTER,
            ))
            .unwrap();
        clock.advance_to(BACKSTOP);
        let report = engine.wake(&Wake::Backstop);
        assert_eq!(
            (report.unknown, report.stepped),
            (vec![duty.name().to_string()], Vec::<String>::new()),
            "{}",
            duty.name()
        );
        assert_eq!(*stepped.lock().unwrap(), 0);
    }
}

#[test_id(tj6n9gt)]
#[test]
fn a_unit_that_went_down_while_the_runtime_was_stopped_is_started_by_the_first_backstop_pass_with_no_marks_file(
) {
    let world = World::seeded(&["spira-sentinel.service"]);
    let clock = VirtualClock::new(3_600 * SECOND);
    let mut engine = engine(&clock);
    let (looks, acts) = (world.clone(), world.clone());
    engine
        .register_parts(duty_row(
            Duty::Units,
            &["spira-sentinel.service".into()],
            move || Ok(looks.checks(Duty::Units)),
            move |c| acts.run(c),
            JUDGE_AFTER,
        ))
        .unwrap();
    assert!(engine.tick().is_none(), "a start runs no pass");
    assert!(world.acted().is_empty());
    clock.advance_to(3_600 * SECOND + BACKSTOP);
    let first = engine.tick().expect("one backstop period after the start");
    assert_eq!(first.stepped, ["units"]);
    assert_eq!(world.acted(), ["spira-sentinel.service"]);
}

#[test_id(tdsxmxz)]
#[test]
fn a_unit_event_reaches_only_the_units_row_and_a_forge_event_only_the_stranded_row() {
    let clock = VirtualClock::new(0);
    let mut engine = engine(&clock);
    let world = World::seeded(&[]);
    for duty in Duty::ALL {
        let (looks, acts) = (world.clone(), world.clone());
        engine
            .register_parts(duty_row(
                duty,
                &["spira-sentinel.service".into()],
                move || Ok(looks.checks(duty)),
                move |c| acts.run(c),
                JUDGE_AFTER,
            ))
            .unwrap();
    }
    assert_eq!(
        engine
            .wake(&Wake::Unit("spira-sentinel.service".into()))
            .ran,
        ["units"]
    );
    assert_eq!(
        engine.wake(&Wake::Forge("job_queued".into())).ran,
        ["queue-stranded-runs"]
    );
    assert_eq!(
        engine.wake(&Wake::Unit("not-declared.service".into())).ran,
        Vec::<String>::new()
    );
    assert_eq!(
        engine.wake(&Wake::Backstop).ran.len(),
        Duty::ALL.len(),
        "the backstop runs every row, the disk's included"
    );
}

#[test_id(ttnqebo)]
#[test]
fn no_two_rows_act_on_one_resource_so_the_fleet_and_the_disk_each_have_one_actuator() {
    let clock = VirtualClock::new(0);
    let mut engine = engine(&clock);
    let world = World::seeded(&[]);
    let looks = world.clone();
    engine
        .register_parts(duty_row(
            Duty::Disk,
            &[],
            move || Ok(looks.checks(Duty::Disk)),
            |_| {},
            JUDGE_AFTER,
        ))
        .unwrap();
    let second = |name: &str, resource: &str| {
        Parts::named(name)
            .desired(|| Some(serde_json::json!(0)))
            .observe(|| reconciler_engine::table::Observation::Known(serde_json::json!(0)))
            .gap(|_, o| o.as_f64().unwrap_or(f64::NAN))
            .step(resource, |_| unreachable!())
            .judge(|_, _| Judgement::Effective)
            .reads(reconciler_engine::table::Reads::backstop_only())
    };
    let refused = engine
        .register_parts(second("host-goodput", Duty::Disk.resource()))
        .unwrap_err();
    assert_eq!(
        refused,
        RegisterError::SameResource {
            resource: "disk".into(),
            rows: ["disk".into(), "host-goodput".into()]
        }
    );
}
