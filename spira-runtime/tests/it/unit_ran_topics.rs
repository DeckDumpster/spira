//! A unit's end reaches the rows declaring the unit over `unit/<name>/ran`: once at start for an
//! end said while the scheduler was stopped, and once for each end while it runs.

use std::sync::Arc;

use runtime::changes::ScriptedChanges;
use runtime::ports::VirtualClock;
use runtime::sources::{Sources, UNITS_STREAM};
use runtime::units::{Exit, UnitHandle, UnitRan};
use runtime::{Engine, Executor, MemJournal, Outcome};
use spira_runtime::sources::topic::TopicSource;
use spira_runtime::tasks::{self, Task};
use spira_runtime::Settings;
use tokio::sync::mpsc;

use crate::topic_wakes::{next, Link, Scripted};

const LANDING: &str = "spira-run-sentinel_2dpass-landing.service";
const COCKPIT_ENSURE: &str = "cockpit-ensure.service";
const BOOT_AT_MS: u64 = 1_000;
/// Past a row's gap between two ticks, within an effect's deadline.
const SETTLE_MS: u64 = 61_000;

fn row(name: &str) -> &'static Task {
    tasks::all().find(|t| t.name == name).expect("a booted row")
}

fn end(unit: &str, invocation: &str) -> String {
    serde_json::json!({
        "unit": unit, "result": "success", "exit_code": "exited", "exit_status": 0,
        "ended_at": "2026-01-01T00:00:00Z", "invocation_id": invocation,
    })
    .to_string()
}

struct Running {
    engine: Engine,
    clock: VirtualClock,
    rx: mpsc::Receiver<runtime::host::Submit>,
    name: &'static str,
}

impl Running {
    /// The row `name` as it boots, with the topic source `compose` would give it.
    fn start(s: &Settings, name: &'static str, broker: &Scripted) -> Running {
        let t = row(name);
        let clock = VirtualClock::new(0);
        let changes = Arc::new(ScriptedChanges::default());
        changes.set(1);
        let regs = vec![spira_runtime::waking(t, s, (t.build)(s))];
        let mut engine = Engine::open(MemJournal::new(), Arc::new(clock.clone()), regs, 1)
            .unwrap()
            .with_sweep(3_600_000, changes);
        let (_, stream, kind) = (t.boot)();
        engine.start_at(stream, kind, BOOT_AT_MS);
        let (tx, rx) = mpsc::channel(8);
        let mut sources = Sources::default();
        sources
            .register(Box::new(TopicSource {
                filters: s.topics.clone(),
                broker: Some(Box::new(Link(broker.clone(), None))),
            }))
            .unwrap();
        sources.start(tx);
        Running {
            engine,
            clock,
            rx,
            name,
        }
    }

    /// Takes the next thing the source says.
    async fn hear(&mut self) {
        let said = next(&mut self.rx).await;
        self.engine
            .submit(&said.id, &said.stream, said.kind)
            .unwrap();
    }

    /// Runs what is due, answering each effect; returns the keys of those asked for.
    fn settle(&mut self) -> Vec<String> {
        let mut asked = vec![];
        self.engine.run_until_idle().unwrap();
        self.clock.advance(SETTLE_MS);
        self.engine.run_until_idle().unwrap();
        loop {
            let pending = self.engine.pending_effects();
            if pending.is_empty() {
                return asked;
            }
            for p in pending {
                asked.push(p.spec.key.clone());
                self.engine
                    .complete(&p.key, Outcome::Succeeded(String::new()))
                    .unwrap();
            }
            self.engine.run_until_idle().unwrap();
        }
    }

    fn runs(&self) -> u64 {
        let status = self.engine.status();
        let t = status.tasks.iter().find(|t| t.name == self.name).unwrap();
        t.runs_by_wake.values().sum()
    }
}

#[test_id(t2nejjt)]
#[tokio::test]
async fn an_end_said_while_the_scheduler_was_stopped_runs_overrides_once_at_start() {
    let s = spira_runtime::settings::fixture();
    let broker = Scripted::default();
    broker.publish(&spira_pub::units::topic(LANDING), &end(LANDING, "a1"), true);
    let mut r = Running::start(&s, "overrides", &broker);
    r.hear().await;
    r.hear().await;
    let asked = r.settle();
    assert_eq!(r.runs(), 1);
    assert_eq!(
        asked
            .iter()
            .filter(|k| k.starts_with("overrides:land:"))
            .count(),
        1,
        "the run is the land leg's: {asked:?}"
    );
}

#[test_id(t70q71a)]
#[tokio::test]
async fn one_unit_end_runs_cockpit_ensure_once_while_the_scheduler_runs() {
    let s = spira_runtime::settings::fixture();
    let broker = Scripted::default();
    let mut r = Running::start(&s, "cockpit.ensure", &broker);
    r.hear().await;
    // The boot tick, then the one the row's boot pass arms.
    r.settle();
    r.settle();
    let before = r.runs();

    // The unit manager reports the end to the scheduler, and the listener says it.
    let ran = UnitRan {
        handle: UnitHandle::named(COCKPIT_ENSURE),
        exit: Exit::Code(0),
        duration_ms: 1,
    };
    r.engine
        .submit("u/1", UNITS_STREAM, ran.event_kind())
        .unwrap();
    r.settle();
    r.settle();
    broker.publish(
        &spira_pub::units::topic(COCKPIT_ENSURE),
        &end(COCKPIT_ENSURE, "b1"),
        true,
    );
    r.hear().await;
    r.settle();
    assert_eq!(r.runs() - before, 1);
}

#[test_id(t9q69c2)]
#[tokio::test]
async fn a_landing_end_inside_overrides_gap_runs_the_land_pass_at_once() {
    let mut s = spira_runtime::settings::fixture();
    s.overrides.interval_ms = 3_600_000;
    let broker = Scripted::default();
    let mut r = Running::start(&s, "overrides", &broker);
    r.hear().await;
    r.settle();
    r.settle();

    broker.publish(&spira_pub::units::topic(LANDING), &end(LANDING, "a1"), true);
    r.hear().await;
    r.engine.run_until_idle().unwrap();
    r.clock.advance(5_000);
    r.engine.run_until_idle().unwrap();
    let asked: Vec<String> = r
        .engine
        .pending_effects()
        .into_iter()
        .map(|p| p.spec.key.clone())
        .collect();
    assert!(
        asked.iter().any(|k| k.starts_with("overrides:land:")),
        "{asked:?}"
    );
}

#[test_id(t0lrc18)]
#[tokio::test]
async fn a_reconnect_replaying_an_end_already_heard_says_it_no_second_time() {
    let s = spira_runtime::settings::fixture();
    let broker = Scripted::default();
    let topic = spira_pub::units::topic(LANDING);
    broker.publish(&topic, &end(LANDING, "a1"), true);
    let mut r = Running::start(&s, "overrides", &broker);
    r.hear().await;
    r.hear().await;
    let reconnect = |broker: &Scripted| {
        broker.drop_broker();
        broker.restore();
    };

    reconnect(&broker);
    next(&mut r.rx).await;
    next(&mut r.rx).await;
    broker.publish(
        "unit/marker.service/ran",
        &end("marker.service", "m1"),
        false,
    );
    let said = next(&mut r.rx).await;
    assert!(
        format!("{:?}", said.kind).contains("marker.service"),
        "{:?}",
        said.kind
    );

    broker.drop_broker();
    next(&mut r.rx).await;
    broker.publish(&topic, &end(LANDING, "a2"), true);
    broker.restore();
    next(&mut r.rx).await;
    let said = next(&mut r.rx).await;
    assert!(format!("{:?}", said.kind).contains("a2"), "{:?}", said.kind);
}
