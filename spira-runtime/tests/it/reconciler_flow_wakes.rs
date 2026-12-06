//! `reconciler-flow` looks when the store it judges from changes or a deadline it armed falls due,
//! through the real engine and host on virtual time.

use std::sync::{Arc, Mutex};

use runtime::changes::ScriptedChanges;
use runtime::event::{EventKind, StoreChanged, STORE_STREAM};
use runtime::host::{EffectRunner, Submit, VirtualDriver};
use runtime::ports::{Clock, VirtualClock};
use runtime::sources::{ScriptedSource, Sources};
use runtime::{EffectSpec, MemJournal, NullMarker, NullSink};
use spira_runtime::settings::fixture;
use spira_runtime::tasks::a::sentinel_call;
use spira_runtime::watchers::reconciler_flow::{self as flow, FlowSnapshot, RepoVelocity, Slots, Stage};
use spira_runtime::{open_engine, start_tasks};


const NOW: u64 = 1_794_294_300_000;
const DAY_MS: u64 = 86_400_000;
/// The fixture's `SPIRA_RUNTIME_RECONCILER_FLOW_SECS`, `SPIRA_FLOW_GRACE_SECS` and `SPIRA_FLOW_UNOBSERVABLE_GRACE_SECS`.
const FIXTURE_SECS: u64 = 5;

struct World {
    clock: VirtualClock,
    backlog: u64,
    /// From this instant unheld work waits and nothing lands: a gap only time creates.
    gap_from: u64,
    asked: Mutex<Vec<(u64, String)>>,
}

impl World {
    fn times(&self, effect: &str) -> Vec<u64> {
        self.asked.lock().unwrap().iter().filter(|(_, n)| n == effect).map(|(at, _)| *at).collect()
    }
}

impl EffectRunner for World {
    fn run(&self, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let now = self.clock.now_ms();
        self.asked.lock().unwrap().push((now, spec.name.clone()));
        if spec.name != flow::OBSERVE {
            return Ok(String::new());
        }
        let slots = Slots { live: 3, ceiling: 3, ready: 0, capacity_paused: false };
        let snap = FlowSnapshot {
            now: now / 1000,
            halted: false,
            export: Ok(()),
            velocity_floor: (now >= self.gap_from).then_some(5.0),
            dwell_limit: None,
            backlog: Ok(self.backlog),
            baseline: Ok(10.0),
            velocity: Ok(vec![RepoVelocity { repo: "spira".into(), landed: 1, landed_baseline: 24, waiting: if now >= self.gap_from { 3 } else { 0 } }]),
            stage: Ok(Stage { dwell: vec![], round_health: (0, 4, 0, 40), rework: (0, 5, 30.0), regression: vec![] }),
            slots: Ok((slots, slots)),
            sentinel: Ok(10),
        };
        Ok(serde_json::to_string(&snap).unwrap())
    }
}

fn store_write(id: &str, key: &str) -> Submit {
    Submit::new(id, STORE_STREAM, StoreChanged { rev: 1, keys: vec![key.into()], reload: false, ..Default::default() }.kind())
}

fn drive(backlog: u64, writes: Vec<(u64, Submit)>, until: u64) -> Arc<World> {
    drive_gapping_from(backlog, u64::MAX, writes, until)
}

fn drive_gapping_from(backlog: u64, gap_from: u64, writes: Vec<(u64, Submit)>, until: u64) -> Arc<World> {
    let clock = VirtualClock::new(NOW);
    let world = Arc::new(World { clock: clock.clone(), backlog, gap_from, asked: Mutex::new(vec![]) });
    let changes = Arc::new(ScriptedChanges::default());
    changes.set(1);
    let mut engine = open_engine(&fixture(), MemJournal::new(), Arc::new(clock.clone()), Arc::new(NullMarker), Arc::new(NullSink), vec![], std::time::Duration::from_secs(10)).unwrap().with_sweep(3_600_000, changes);
    start_tasks(&mut engine);
    let mut sources = Sources::default();
    sources.register(Box::new(ScriptedSource::new("store.script", Arc::new(clock.clone()), writes))).unwrap();
    let mut d = VirtualDriver::new(engine, clock, world.clone()).with_sources(sources).unwrap();
    let pool = sentinel_call::Carry { task_limit: Some(sentinel::plan::TaskLimit { name: "pool".into(), limit: 3, held: 3, holders: vec![] }), ..Default::default() };
    d.submit(Submit::new("limit", sentinel_call::STREAM, EventKind::new(sentinel_call::STATE, &serde_json::to_string(&pool).unwrap()))).unwrap();
    d.run_until(until).unwrap();
    world
}

fn backstop_ms() -> u64 {
    fixture().reconciler_backstop_secs * 1000
}

#[test_id(tf9k2mx)]
#[test]
fn a_day_with_no_store_change_and_no_gap_looks_once_per_backstop() {
    let world = drive(10, vec![], NOW + DAY_MS - 1);
    let looks = world.times(flow::OBSERVE);
    assert_eq!(looks.len() as u64, DAY_MS.div_ceil(backstop_ms()), "the boot look and one per backstop: {looks:?}");
    assert!(looks.windows(2).all(|w| w[1] - w[0] == backstop_ms()), "{looks:?}");
}

#[test_id(tq3w8rn)]
#[test]
fn a_lifecycle_write_is_looked_at_within_the_minimum_gap_and_restarts_the_backstop() {
    let at = NOW + backstop_ms() / 2;
    let world = drive(10, vec![(at, store_write("w1", "lifecycle/sp-x"))], NOW + backstop_ms());
    let looks = world.times(flow::OBSERVE);
    let after = looks.iter().find(|l| **l >= at).copied().unwrap_or_else(|| panic!("no look after the write: {looks:?}"));
    assert!(after - at <= FIXTURE_SECS * 1000, "looked {} ms after the write", after - at);
    assert_eq!(looks.len(), 2, "the boot look and the write's, and no backstop look at the boot's period: {looks:?}");
    let world = drive(10, vec![(at, store_write("w1", "lifecycle/sp-x"))], after + backstop_ms());
    assert_eq!(world.times(flow::OBSERVE).last(), Some(&(after + backstop_ms())));
}

#[test_id(tz6p1dh)]
#[test]
fn a_gap_inside_its_grace_is_mailed_at_first_seen_plus_grace_with_nothing_else_waking_the_task() {
    let world = drive(500, vec![], NOW + backstop_ms() - 1);
    let looks = world.times(flow::OBSERVE);
    let (first, mails) = (looks[0], world.times(flow::MAIL));
    assert_eq!(mails.len(), 1);
    assert_eq!(mails, vec![(first / 1000 + FIXTURE_SECS) * 1000], "looks {looks:?}");
    assert_eq!(looks, vec![first, mails[0]], "the second look is the deadline's, and it sends the mail");
}

#[test_id(t50ta7m)]
#[test]
fn a_gap_only_time_creates_is_mailed_within_one_backstop_and_the_grace_of_first_reading_as_a_gap() {
    let gap_from = NOW + 2 * backstop_ms() + 1_000;
    let world = drive_gapping_from(10, gap_from, vec![], NOW + 4 * backstop_ms());
    let mails = world.times(flow::MAIL);
    assert_eq!(mails.len(), 1, "{mails:?} from {:?}", world.times(flow::OBSERVE));
    assert!(mails[0] > gap_from && mails[0] - gap_from <= backstop_ms() + FIXTURE_SECS * 1000, "mailed at {} for a gap from {gap_from}", mails[0]);
}
