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
use spira_runtime::open_engine;

use crate::look_all;

const NOW: u64 = 1_794_294_300_000;
const DAY_MS: u64 = 86_400_000;
/// The fixture's `SPIRA_RUNTIME_RECONCILER_FLOW_SECS`, `SPIRA_FLOW_GRACE_SECS` and `SPIRA_FLOW_UNOBSERVABLE_GRACE_SECS`.
const FIXTURE_SECS: u64 = 5;

struct World {
    clock: VirtualClock,
    backlog: u64,
    slides_at: Option<u64>,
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
            velocity_floor: None,
            dwell_limit: None,
            backlog: Ok(self.backlog),
            baseline: Ok(10.0),
            velocity: Ok(vec![RepoVelocity { repo: "spira".into(), landed: 1, landed_baseline: 24, waiting: 0 }]),
            stage: Ok(Stage { dwell: vec![], round_health: (0, 4, 0, 40), rework: (0, 5, 30.0), regression: vec![] }),
            slots: Ok((slots, slots)),
            sentinel: Ok(10),
            slides_at: self.slides_at.filter(|at| *at > now / 1000),
        };
        Ok(serde_json::to_string(&snap).unwrap())
    }
}

fn store_write(id: &str, key: &str) -> Submit {
    Submit::new(id, STORE_STREAM, StoreChanged { rev: 1, keys: vec![key.into()], reload: false, ..Default::default() }.kind())
}

fn drive(backlog: u64, slides_at: Option<u64>, writes: Vec<(u64, Submit)>, until: u64) -> Arc<World> {
    let clock = VirtualClock::new(NOW);
    let world = Arc::new(World { clock: clock.clone(), backlog, slides_at, asked: Mutex::new(vec![]) });
    let changes = Arc::new(ScriptedChanges::default());
    changes.set(1);
    let mut engine = open_engine(&fixture(), MemJournal::new(), Arc::new(clock.clone()), Arc::new(NullMarker), Arc::new(NullSink), vec![], std::time::Duration::from_secs(10)).unwrap().with_sweep(3_600_000, changes);
    look_all(&mut engine);
    let mut sources = Sources::default();
    sources.register(Box::new(ScriptedSource::new("store.script", Arc::new(clock.clone()), writes))).unwrap();
    let mut d = VirtualDriver::new(engine, clock, world.clone()).with_sources(sources).unwrap();
    let pool = sentinel_call::Carry { task_limit: Some(sentinel::plan::TaskLimit { name: "pool".into(), limit: 3, held: 3, holders: vec![] }), ..Default::default() };
    d.submit(Submit::new("limit", sentinel_call::STREAM, EventKind::new(sentinel_call::STATE, &serde_json::to_string(&pool).unwrap()))).unwrap();
    d.run_until(until).unwrap();
    world
}

#[test_id(tf9k2mx)]
#[test]
fn a_day_with_no_store_change_and_no_gap_looks_once() {
    let world = drive(10, None, vec![], NOW + DAY_MS);
    let looks = world.times(flow::OBSERVE);
    assert_eq!(looks.len(), 1, "only the boot look: {looks:?}");
}

#[test_id(tq3w8rn)]
#[test]
fn a_lifecycle_write_is_looked_at_within_the_minimum_gap() {
    let at = NOW + DAY_MS / 2;
    let world = drive(10, None, vec![(at, store_write("w1", "lifecycle/sp-x"))], NOW + DAY_MS);
    let looks = world.times(flow::OBSERVE);
    let after = looks.iter().find(|l| **l >= at).copied().unwrap_or_else(|| panic!("no look after the write: {looks:?}"));
    assert!(after - at <= FIXTURE_SECS * 1000, "looked {} ms after the write", after - at);
    assert_eq!(looks.len(), 2, "the boot look and the write's: {looks:?}");
}

#[test_id(tz6p1dh)]
#[test]
fn a_gap_inside_its_grace_is_mailed_at_first_seen_plus_grace_with_nothing_else_waking_the_task() {
    let world = drive(500, None, vec![], NOW + DAY_MS);
    let looks = world.times(flow::OBSERVE);
    let (first, mails) = (looks[0], world.times(flow::MAIL));
    assert_eq!(mails.len(), 1);
    assert_eq!(mails, vec![(first / 1000 + FIXTURE_SECS) * 1000], "looks {looks:?}");
    assert_eq!(looks, vec![first, mails[0]], "the second look is the deadline's, and it sends the mail");
}

#[test_id(tj7n4cs)]
#[test]
fn a_sample_leaving_its_window_is_looked_at_when_it_leaves_with_nothing_else_waking_the_task() {
    let leaves = NOW / 1000 + 7200;
    let world = drive(10, Some(leaves), vec![], NOW + DAY_MS);
    let looks = world.times(flow::OBSERVE);
    assert_eq!(looks.len(), 2, "the boot look and the slide's: {looks:?}");
    assert_eq!(looks[1], leaves * 1000);
}
