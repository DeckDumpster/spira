//! `reconciler-flow` looks when the store it judges from changes or a deadline it armed falls due,
//! through the real engine and host on virtual time.

use std::sync::{Arc, Mutex};

use runtime::changes::ScriptedChanges;
use runtime::event::{EventKind, StoreChanged, STORE_STREAM};
use runtime::host::{EffectRunner, Submit, VirtualDriver};
use runtime::ports::{Clock, VirtualClock};
use runtime::sources::{ScriptedSource, Sources};
use runtime::{EffectSpec, MemJournal, NullMarker, NullSink};
use spira_runtime::open_engine;
use spira_runtime::settings::fixture;
use spira_runtime::tasks::a::sentinel_call;
use spira_runtime::watchers::reconciler_flow::{
    self as flow, FlowSnapshot, RepoVelocity, Slots, Stage,
};

const NOW: u64 = 1_794_294_300_000;
const DAY_MS: u64 = 86_400_000;
/// The fixture's `SPIRA_FLOW_GRACE_SECS` and `SPIRA_FLOW_UNOBSERVABLE_GRACE_SECS`.
const FIXTURE_SECS: u64 = 5;

struct World {
    clock: VirtualClock,
    backlog: u64,
    /// From this instant unheld work waits and nothing lands: a gap only time creates.
    gap_from: u64,
    /// Every reading has something else about to age out of its window.
    always_aging: bool,
    /// The observe, counted from one, that fails.
    failing_observe: usize,
    asked: Mutex<Vec<(u64, String)>>,
}

impl World {
    fn times(&self, effect: &str) -> Vec<u64> {
        self.asked
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, n)| n == effect)
            .map(|(at, _)| *at)
            .collect()
    }
}

impl EffectRunner for World {
    fn run(&self, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let now = self.clock.now_ms();
        self.asked.lock().unwrap().push((now, spec.name.clone()));
        if spec.name != flow::OBSERVE {
            return Ok(String::new());
        }
        if self.times(flow::OBSERVE).len() == self.failing_observe {
            return Err("the world did not answer".into());
        }
        let slots = Slots {
            live: 3,
            ceiling: 3,
            ready: 0,
            capacity_paused: false,
        };
        let snap = FlowSnapshot {
            now: now / 1000,
            halted: false,
            export: Ok(()),
            velocity_floor: (now >= self.gap_from).then_some(5.0),
            dwell_limit: None,
            backlog: Ok(self.backlog),
            baseline: Ok(10.0),
            velocity: Ok(vec![RepoVelocity {
                repo: "spira".into(),
                landed: 1,
                landed_baseline: 24,
                waiting: if now >= self.gap_from { 3 } else { 0 },
            }]),
            stage: Ok(Stage {
                dwell: vec![],
                round_health: (0, 4, 0, 40),
                rework: (0, 5, 30.0),
                regression: vec![],
            }),
            slots: Ok((slots, slots)),
            sentinel: Ok(10),
            next_change: if self.always_aging {
                Some(now / 1000 + 1)
            } else {
                (now < self.gap_from && self.gap_from != u64::MAX).then_some(self.gap_from / 1000)
            },
        };
        Ok(serde_json::to_string(&snap).unwrap())
    }
}

fn store_write(id: &str, key: &str) -> Submit {
    Submit::new(
        id,
        STORE_STREAM,
        StoreChanged {
            rev: 1,
            keys: vec![key.into()],
            reload: false,
            ..Default::default()
        }
        .kind(),
    )
}

fn drive(backlog: u64, writes: Vec<(u64, Submit)>, until: u64) -> Arc<World> {
    drive_world(
        World {
            backlog,
            ..World::quiet()
        },
        writes,
        until,
    )
}

impl World {
    fn quiet() -> World {
        World {
            clock: VirtualClock::new(NOW),
            backlog: 10,
            gap_from: u64::MAX,
            always_aging: false,
            failing_observe: 0,
            asked: Mutex::new(vec![]),
        }
    }
}

fn drive_world(world: World, writes: Vec<(u64, Submit)>, until: u64) -> Arc<World> {
    let clock = world.clock.clone();
    let world = Arc::new(world);
    let changes = Arc::new(ScriptedChanges::default());
    changes.set(1);
    let mut engine = open_engine(
        &fixture(),
        MemJournal::new(),
        Arc::new(clock.clone()),
        Arc::new(NullMarker),
        Arc::new(NullSink),
        vec![],
        std::time::Duration::from_secs(10),
    )
    .unwrap()
    .with_sweep(3_600_000, changes);
    spira_runtime::fixture::start_causes(&mut engine, &fixture(), 1);
    let mut sources = Sources::default();
    sources
        .register(Box::new(ScriptedSource::new(
            "store.script",
            Arc::new(clock.clone()),
            writes,
        )))
        .unwrap();
    let mut d = VirtualDriver::new(engine, clock, world.clone())
        .with_sources(sources)
        .unwrap();
    let pool = sentinel_call::Carry {
        task_limit: Some(sentinel::plan::TaskLimit {
            name: "pool".into(),
            limit: 3,
            held: 3,
            holders: vec![],
        }),
        ..Default::default()
    };
    d.submit(Submit::new(
        "limit",
        sentinel_call::STREAM,
        EventKind::new(sentinel_call::STATE, &serde_json::to_string(&pool).unwrap()),
    ))
    .unwrap();
    d.run_until(until).unwrap();
    world
}

fn backstop_ms() -> u64 {
    fixture().reconciler_backstop_secs * 1000
}

#[test_id(tt0essp)]
#[test]
fn a_day_with_no_store_change_and_nothing_aging_looks_only_at_boot() {
    let looks = drive(10, vec![], NOW + DAY_MS).times(flow::OBSERVE);
    assert_eq!(looks.len(), 1, "{looks:?}");
}

#[test_id(t0hitjo)]
#[test]
fn a_lifecycle_write_is_looked_at_within_the_minimum_gap_and_arms_no_period() {
    let at = NOW + backstop_ms() / 2;
    let looks = drive(
        10,
        vec![(at, store_write("w1", "lifecycle/sp-x"))],
        NOW + DAY_MS,
    )
    .times(flow::OBSERVE);
    assert_eq!(looks.len(), 2, "the boot look and the write's: {looks:?}");
    assert!(
        looks[1] >= at && looks[1] - looks[0] == backstop_ms(),
        "{looks:?}"
    );
}

#[test_id(trlkkbm)]
#[test]
fn a_reading_that_ages_on_and_on_is_looked_at_no_oftener_than_the_look_gap() {
    let world = drive_world(
        World {
            always_aging: true,
            ..World::quiet()
        },
        vec![],
        NOW + 4 * backstop_ms(),
    );
    let looks = world.times(flow::OBSERVE);
    assert!(looks.len() >= 4, "{looks:?}");
    assert!(
        looks.windows(2).all(|w| w[1] - w[0] == backstop_ms()),
        "{looks:?}"
    );
}

#[test_id(tz6p1dh)]
#[test]
fn a_gap_inside_its_grace_is_mailed_at_first_seen_plus_grace_with_nothing_else_waking_the_task() {
    let world = drive(500, vec![], NOW + backstop_ms() - 1);
    let looks = world.times(flow::OBSERVE);
    let (first, mails) = (looks[0], world.times(flow::MAIL));
    assert_eq!(mails.len(), 1);
    assert_eq!(
        mails,
        vec![(first / 1000 + FIXTURE_SECS) * 1000],
        "looks {looks:?}"
    );
    assert_eq!(
        looks,
        vec![first, mails[0]],
        "the second look is the deadline's, and it sends the mail"
    );
}

#[test_id(t50ta7m)]
#[test]
fn a_gap_only_time_creates_is_mailed_within_one_backstop_and_the_grace_of_first_reading_as_a_gap() {
    let gap_from = NOW + 2 * backstop_ms() + 1_000;
    let world = drive_world(
        World {
            gap_from,
            ..World::quiet()
        },
        vec![],
        NOW + 4 * backstop_ms(),
    );
    let mails = world.times(flow::MAIL);
    assert_eq!(
        mails.len(),
        1,
        "{mails:?} from {:?}",
        world.times(flow::OBSERVE)
    );
    assert!(
        mails[0] > gap_from && mails[0] - gap_from <= backstop_ms() + FIXTURE_SECS * 1000,
        "mailed at {} for a gap from {gap_from}",
        mails[0]
    );
}

#[test_id(toroe7e)]
#[test]
fn a_gap_far_ahead_is_looked_at_when_it_forms_and_mailed_one_grace_later_with_no_look_between() {
    let gap_from = NOW + 20 * backstop_ms() + 1_000;
    let world = drive_world(
        World {
            gap_from,
            ..World::quiet()
        },
        vec![],
        gap_from + 4 * backstop_ms(),
    );
    let looks = world.times(flow::OBSERVE);
    let mailed = gap_from + FIXTURE_SECS * 1000;
    assert_eq!(world.times(flow::MAIL), vec![mailed], "looks {looks:?}");
    assert_eq!(looks[1..], [gap_from, mailed], "{looks:?}");
}

#[test_id(tpafpbx)]
#[test]
fn a_look_lost_while_a_gap_waits_out_its_grace_is_taken_again_and_the_gap_mailed_once() {
    let world = drive_world(
        World {
            backlog: 500,
            failing_observe: 2,
            ..World::quiet()
        },
        vec![],
        NOW + DAY_MS,
    );
    let looks = world.times(flow::OBSERVE);
    assert_eq!(looks.len(), 3, "{looks:?}");
    assert_eq!(looks[2] - looks[1], backstop_ms(), "{looks:?}");
    assert_eq!(world.times(flow::MAIL), vec![looks[2]], "{looks:?}");
}

#[test_id(tft82za)]
#[test]
fn a_lost_look_at_the_instant_a_reading_ages_is_taken_again_before_any_gap_is_known() {
    let gap_from = NOW + 20 * backstop_ms() + 1_000;
    let world = drive_world(
        World {
            gap_from,
            failing_observe: 2,
            ..World::quiet()
        },
        vec![],
        gap_from + 4 * backstop_ms(),
    );
    let looks = world.times(flow::OBSERVE);
    let retried = gap_from + backstop_ms();
    let mailed = retried + FIXTURE_SECS * 1000;
    assert_eq!(world.times(flow::MAIL), vec![mailed], "looks {looks:?}");
    assert_eq!(looks[1..], [gap_from, retried, mailed], "{looks:?}");
}
