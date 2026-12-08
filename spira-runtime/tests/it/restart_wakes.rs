//! After a boot built the way `main.rs` builds it (`open_engine` over every registration, then
//! the start's causes), batcher.local and gate.worker observe at boot and again at each restart; neither keeps a period.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use runtime::host::{EffectRunner, VirtualDriver};
use runtime::journal::{Boot, Journal, Poison, Turn};
use runtime::ports::{Clock, VirtualClock};
use runtime::{
    Command, Ctx, EffectSpec, Event, EventKindTag, FaultyJournal, Handler, MemJournal, NullMarker,
    NullSink, Projection, Registration, StreamKey,
};
use spira_runtime::open_engine;
use spira_runtime::settings::fixture;
use spira_runtime::tasks::a::batcher_local::{
    OBSERVE as BATCHER_OBSERVE, STREAM as BATCHER_STREAM, TICK as BATCHER_TICK,
};
use spira_runtime::tasks::a::gate_worker::OBSERVE as GATE_OBSERVE;

#[derive(Default)]
struct Seen(Mutex<Vec<String>>);

struct Recording(Arc<Seen>);

impl EffectRunner for Recording {
    fn run(&self, _: &str, spec: &EffectSpec) -> Result<String, String> {
        self.0 .0.lock().unwrap().push(spec.name.clone());
        Ok("{}".into())
    }
}

/// Panics once on the batcher's own tick: another handler failing on the stream.
struct PanicsOnce {
    tags: Vec<EventKindTag>,
    spent: AtomicBool,
}

impl Handler for PanicsOnce {
    fn interests(&self) -> &[EventKindTag] {
        &self.tags
    }
    fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 == BATCHER_STREAM && !self.spent.swap(true, Ordering::SeqCst) {
            panic!("planted handler failure on {}", ev.stream.0);
        }
        vec![]
    }
}

/// A store whose poison rows the operator can clear.
struct Lifting {
    inner: Arc<dyn Journal>,
    lifted: AtomicBool,
}

impl Journal for Lifting {
    fn record(&self, ev: &Event) {
        self.inner.record(ev)
    }
    fn boot(&self) -> runtime::Result<Boot> {
        self.inner.boot()
    }
    fn commit(&self, turn: &Turn) -> runtime::Result<()> {
        self.inner.commit(turn)
    }
    fn poison(&self, p: &Poison) -> runtime::Result<()> {
        self.inner.poison(p)
    }
    fn poisoned(&self, stream: &StreamKey) -> runtime::Result<Option<Poison>> {
        Ok(self
            .inner
            .poisoned(stream)?
            .filter(|_| !self.lifted.load(Ordering::SeqCst)))
    }
    fn poisoned_all(&self) -> runtime::Result<Vec<Poison>> {
        Ok(if self.lifted.load(Ordering::SeqCst) {
            vec![]
        } else {
            self.inner.poisoned_all()?
        })
    }
}

fn boot(
    journal: Arc<dyn Journal>,
    clock: &VirtualClock,
    seen: &Arc<Seen>,
    extra: Vec<Registration>,
) -> VirtualDriver {
    let c: Arc<dyn Clock> = Arc::new(clock.clone());
    let engine = open_engine(
        &fixture(),
        journal,
        c,
        Arc::new(NullMarker),
        Arc::new(NullSink),
        extra,
        std::time::Duration::from_secs(10),
    )
    .unwrap();
    let mut engine = under_a_sweep(engine);
    spira_runtime::fixture::start_causes(&mut engine, &fixture(), 1);
    VirtualDriver::new(engine, clock.clone(), Arc::new(Recording(seen.clone())))
}

fn observes(seen: &Seen, name: &str) -> usize {
    seen.0.lock().unwrap().iter().filter(|n| *n == name).count()
}

/// Virtual steps that carry the planted fault past one full cadence.
const FAULT_STEP_MS: u64 = 5_000;
const FAULT_STEPS: u64 = 40;

fn run_for(d: &mut VirtualDriver, clock: &VirtualClock, ms: u64) {
    d.run_until(clock.now_ms() + ms).unwrap();
}

/// Past the first run of every task the start causes reach.
fn settle_boot(d: &mut VirtualDriver, clock: &VirtualClock) {
    run_for(d, clock, 60_000);
}

#[test_id(tyehz5m)]
#[test]
fn batcher_and_gate_worker_observe_at_boot_and_then_wait_for_what_they_read_after_a_boot_of_all_tasks(
) {
    let (j, clock): (Arc<dyn Journal>, _) = (MemJournal::new(), VirtualClock::new(1_000));
    let seen = Arc::new(Seen::default());
    let mut d = boot(j, &clock, &seen, vec![]);
    settle_boot(&mut d, &clock);
    let before = (
        observes(&seen, BATCHER_OBSERVE),
        observes(&seen, GATE_OBSERVE),
    );
    assert!(
        before.0 >= 1 && before.1 >= 1,
        "each observes at boot: {before:?}"
    );
    run_for(&mut d, &clock, 3_600_000);
    assert_eq!(
        (
            observes(&seen, BATCHER_OBSERVE),
            observes(&seen, GATE_OBSERVE)
        ),
        before,
        "an idle hour wakes neither"
    );
}

#[test_id(tluq2yl)]
#[test]
fn a_restart_onto_the_same_journal_observes_again_even_after_a_long_downtime() {
    let (j, clock): (Arc<dyn Journal>, _) = (MemJournal::new(), VirtualClock::new(1_000));
    let seen = Arc::new(Seen::default());
    let mut first = boot(j.clone(), &clock, &seen, vec![]);
    settle_boot(&mut first, &clock);
    drop(first);
    let before = (
        observes(&seen, BATCHER_OBSERVE),
        observes(&seen, GATE_OBSERVE),
    );

    clock.advance_to(clock.now_ms() + 5 * 3_600_000);
    let mut second = boot(j, &clock, &seen, vec![]);
    settle_boot(&mut second, &clock);
    assert!(
        observes(&seen, BATCHER_OBSERVE) > before.0,
        "batcher.local observes at the first boot after the gap"
    );
    assert!(
        observes(&seen, GATE_OBSERVE) > before.1,
        "gate.worker observes at the first boot after the gap"
    );
}

/// A handler fails on the batcher's stream while the store refuses the poison row: the stream is
/// skipped in memory with no row, and the boot tick is consumed. A restart observes it again.
#[test_id(t2ajb7h)]
#[test]
fn a_tick_swallowed_by_a_stream_quarantine_that_could_not_be_stored_is_observed_again_at_restart() {
    let (faulty, clock) = (
        FaultyJournal::new(MemJournal::new()),
        VirtualClock::new(1_000),
    );
    let seen = Arc::new(Seen::default());
    let extra = Registration::new(
        "planted",
        PanicsOnce {
            tags: vec![BATCHER_TICK],
            spent: AtomicBool::new(false),
        },
    );
    let mut d = boot(faulty.clone(), &clock, &seen, vec![extra]);
    faulty.fail_next("poison");
    let mut errors = 0;
    for _ in 0..FAULT_STEPS {
        errors += usize::from(d.run_until(clock.now_ms() + FAULT_STEP_MS).is_err());
    }
    assert_eq!(
        errors, 1,
        "the planted fault surfaces as exactly one run error"
    );
    assert!(
        observes(&seen, GATE_OBSERVE) >= 1,
        "gate.worker is untouched by the batcher's fault"
    );
    drop(d);
    let before = observes(&seen, BATCHER_OBSERVE);
    let mut again = boot(faulty, &clock, &seen, vec![]);
    settle_boot(&mut again, &clock);
    assert!(
        observes(&seen, BATCHER_OBSERVE) > before,
        "batcher.local observes after the restart"
    );
}

/// The stream is quarantined with a row; the boot tick that falls on it is not heard, and a
/// restart after the operator clears the row observes.
#[test_id(tozxqli)]
#[test]
fn a_quarantined_batcher_stream_is_observed_at_the_restart_after_its_row_is_cleared() {
    let (store, clock) = (
        Arc::new(Lifting {
            inner: MemJournal::new(),
            lifted: AtomicBool::new(false),
        }),
        VirtualClock::new(1_000),
    );
    let seen = Arc::new(Seen::default());
    let extra = Registration::new(
        "planted",
        PanicsOnce {
            tags: vec![BATCHER_TICK],
            spent: AtomicBool::new(false),
        },
    );
    let mut d = boot(store.clone(), &clock, &seen, vec![extra]);
    run_for(&mut d, &clock, 60_000);
    assert!(
        store
            .inner
            .poisoned(&StreamKey(BATCHER_STREAM.into()))
            .unwrap()
            .is_some(),
        "the quarantine left its row in the store"
    );
    assert!(
        observes(&seen, GATE_OBSERVE) >= 1,
        "gate.worker observes beside the quarantined stream"
    );
    drop(d);
    let before = observes(&seen, BATCHER_OBSERVE);
    store.lifted.store(true, Ordering::SeqCst);
    let mut again = boot(store, &clock, &seen, vec![]);
    settle_boot(&mut again, &clock);
    assert!(
        observes(&seen, BATCHER_OBSERVE) > before,
        "batcher.local observes once the row is cleared"
    );
}

/// A restart onto a stream whose poison row stands: the boot tick lands on it and is parked;
/// once the row is cleared the next restart observes.
#[test_id(twlsdn7)]
#[test]
fn a_restart_onto_a_standing_poison_row_does_not_observe_and_the_next_one_after_it_is_cleared_does()
{
    let (store, clock) = (
        Arc::new(Lifting {
            inner: MemJournal::new(),
            lifted: AtomicBool::new(false),
        }),
        VirtualClock::new(1_000),
    );
    store
        .inner
        .poison(&Poison {
            stream: StreamKey(BATCHER_STREAM.into()),
            event: runtime::EventId("earlier".into()),
            handler: "planted".into(),
            message: "left by the run before the restart".into(),
        })
        .unwrap();
    let seen = Arc::new(Seen::default());
    let mut d = boot(store.clone(), &clock, &seen, vec![]);
    for _ in 0..3 {
        run_for(&mut d, &clock, 60_000);
    }
    assert_eq!(
        observes(&seen, BATCHER_OBSERVE),
        0,
        "a stream under a standing row is not observed"
    );
    drop(d);
    store.lifted.store(true, Ordering::SeqCst);
    let mut again = boot(store, &clock, &seen, vec![]);
    settle_boot(&mut again, &clock);
    assert!(
        observes(&seen, BATCHER_OBSERVE) >= 1,
        "batcher.local observes once the row is cleared"
    );
}

fn under_a_sweep(engine: runtime::Engine) -> runtime::Engine {
    let changes = std::sync::Arc::new(runtime::changes::ScriptedChanges::default());
    changes.set(1);
    engine.with_sweep(3_600_000, changes)
}
