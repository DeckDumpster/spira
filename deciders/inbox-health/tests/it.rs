//! The health ask through the scheduler's own call path: an `extern` row of a real manifest whose
//! unit the program reports, decided by the rows composed from the declarations.

use std::sync::Arc;

use runtime::event::{Registration, HALT_STREAM, SCHEDULER_HALTED};
use runtime::host::{Submit, VirtualDriver};
use runtime::ports::VirtualClock;
use runtime::units::UnitState;
use runtime::{Engine, EventKind, MemJournal};
use sim::doubles::Doubles;
use source_watchers::site::{Program, Site};
use testkit::TempDir;
use watcher_pure::facts::{Ask, ASK, HEALTH, SOP_RESULT};

use super::registration;

const HEALTH_TOML: &str = include_str!("../task.toml");
const SOP: &str = include_str!("../../inbox-sop/task.toml");
const NOW_MS: u64 = 100_000_000;
const AGE_S: u64 = 1_800;

fn boot() -> (&'static str, EventKind) {
    let name = task_declaration::parse(HEALTH_TOML).unwrap().name;
    let (_, stream, tick) = task_kernel::decide::boot(&name);
    (stream, tick)
}

struct World {
    _dir: TempDir,
    site: Site,
    program: Arc<Program>,
    driver: VirtualDriver,
}

fn world() -> World {
    let dir = TempDir::new("inbox-health-it");
    let site = Site::at(dir.path());
    site.manifest("pool|extern|pool\nquiet|log|@DIR@/quiet.log\n");
    let program = Program::over(&site);
    program.unit("spira-pool.service", UnitState::Inactive);
    let rows: Vec<Registration> = vec![
        registration::<deciders::inbox_health::Decide>(
            HEALTH_TOML,
            &[("SPIRA_NOTIFY_AGE", &AGE_S.to_string())],
        )
        .1,
        registration::<deciders::inbox_sop::Decide>(SOP, &[]).1,
    ];
    let clock = VirtualClock::new(NOW_MS);
    let engine = Engine::open(MemJournal::new(), Arc::new(clock.clone()), rows, 1).unwrap();
    let mut driver = VirtualDriver::new(engine, clock, Arc::new(Doubles::default()))
        .with_programs(program.clone());
    let (stream, tick) = boot();
    driver.engine_mut().start(stream, tick);
    World {
        _dir: dir,
        site,
        program,
        driver,
    }
}

fn run_to(w: &mut World, seconds_after_boot: u64) {
    w.driver
        .run_until(NOW_MS + seconds_after_boot * 1000)
        .unwrap();
}

fn asks(w: &World) -> Vec<Ask> {
    asks_from(&w.program)
}

fn asks_from(program: &Program) -> Vec<Ask> {
    program
        .sent(ASK)
        .iter()
        .map(|m| serde_json::from_str(&m.input).expect("an ask is json"))
        .collect()
}

#[test_id(t6fpmev)]
#[test]
fn an_extern_row_whose_unit_is_not_running_is_asked_about_once_after_the_notify_age() {
    let mut w = world();
    run_to(&mut w, 60);
    assert!(asks(&w).is_empty(), "first seen degraded asks nothing yet");
    run_to(&mut w, AGE_S + 60);
    let asked = asks(&w);
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0].subject, watcher_pure::text::HEALTH_SUBJECT);
    assert!(asked[0]
        .body
        .contains("pool — DEGRADED for 30m: unit is inactive — no writer"));
    run_to(&mut w, 3 * AGE_S);
    assert_eq!(asks(&w).len(), 1, "a standing condition is asked about once");
    assert!(w.program.sent(HEALTH).len() >= 3);
}

#[test_id(tkd4w9c)]
#[test]
fn a_health_ask_decided_before_a_halt_is_sent_during_it() {
    let mut w = world();
    run_to(&mut w, 60);
    let clock = w.driver.clock().clone();
    let engine = w.driver.into_engine();
    let mut hold_health = VirtualDriver::new(engine, clock.clone(), Arc::new(Doubles::default()))
        .with_programs(w.program.clone())
        .with_held([SOP_RESULT.to_string()]);
    hold_health
        .run_until(NOW_MS + AGE_S * 1000 + 60_000)
        .unwrap();
    assert!(asks_from(&w.program).is_empty());
    let engine = hold_health.into_engine();
    let mut halted = VirtualDriver::new(engine, clock, Arc::new(Doubles::default()))
        .with_programs(w.program.clone());
    halted
        .submit(Submit::new(
            "halt",
            HALT_STREAM,
            EventKind::new(SCHEDULER_HALTED, "test"),
        ))
        .unwrap();
    halted.run_until(NOW_MS + AGE_S * 1000 + 120_000).unwrap();
    assert!(halted.engine().is_halted());
    assert_eq!(asks_from(&w.program).len(), 1);
}

#[test_id(tfrrgij)]
#[test]
fn a_halted_world_clears_the_clocks_so_nothing_is_asked() {
    let mut w = world();
    w.site.halt();
    run_to(&mut w, 3 * AGE_S);
    assert!(asks(&w).is_empty(), "{:?}", asks(&w));
    assert!(w.program.sent(HEALTH).len() >= 3, "it still looked");
}

#[test_id(tzskrg5)]
#[test]
fn a_row_that_recovers_before_the_notify_age_is_never_asked_about() {
    let mut w = world();
    run_to(&mut w, 600);
    w.program.unit("spira-pool.service", UnitState::Active);
    run_to(&mut w, 3 * AGE_S);
    assert!(asks(&w).is_empty());
}
