//! The real `unit.ran` source (`tasks::g::unit_ran`): every run the unit manager reports ended is
//! submitted once, through `runtime::sources::UnitRanSource`, on the stream of the task its unit
//! name names ([`stream_of`]), or on `units` for a unit no booted task owns. On Linux the
//! manager is the systemd user manager over D-Bus; elsewhere it is the child-process backend,
//! which only knows the runs it started, so it must be the same instance the `unit.*` effects
//! run on. Replaces `unit-run watch` (`spira-unit-run-dbus-prod.service`).

use std::sync::Arc;
use std::time::Duration;

use runtime::ports::Clock;
use runtime::sources::UnitRanSource;
use runtime::units::{RanOutput, UnitCompletions, UnitRan, Wake};

use crate::tasks::g::unit_ran::NAME;

/// How often the source drains a backend that has no wake to wait on, and retries a failed drain.
pub const DRAIN_EVERY: Duration = Duration::from_millis(500);

/// The source over `completions`: the instance the host's `unit.*` effects run on, so a
/// transient unit's captured output and every signal its connection subscribed to are drained
/// by the one reader. This is the form `main.rs` registers.
pub fn over(completions: Arc<dyn UnitCompletions>, clock: Arc<dyn Clock>) -> UnitRanSource {
    UnitRanSource::polled(NAME, Arc::new(Counted(completions)), clock, DRAIN_EVERY)
        .routed(stream_of)
}

/// Tells the cockpit probes that read unit states that a unit ended.
struct Counted(Arc<dyn UnitCompletions>);

impl UnitCompletions for Counted {
    fn wake(&self) -> runtime::Result<Option<Wake>> {
        self.0.wake()
    }

    fn settled(&self) -> bool {
        self.0.settled()
    }

    fn ran(&self) -> runtime::Result<Vec<UnitRan>> {
        self.0.ran()
    }

    fn follow(&self, names: &[String]) -> runtime::Result<()> {
        self.0.follow(names)
    }

    fn following(&self) -> runtime::Result<Vec<String>> {
        self.0.following()
    }

    fn ended(&self) -> runtime::Result<Vec<(UnitRan, RanOutput)>> {
        let ended = self.0.ended()?;
        if !ended.is_empty() {
            cockpit_collect::probes::inputs::units_moved();
        }
        Ok(ended)
    }
}

/// The same source over the simulator's units, for a virtual-time driver: routed alike.
pub fn scripted(units: Arc<runtime::units::ScriptedUnits>, clock: Arc<dyn Clock>) -> UnitRanSource {
    UnitRanSource::scripted(NAME, units, clock).routed(stream_of)
}

/// The stream of the booted task named `task` (`tasks::all()`), where its `unit.ran` lands so
/// the commands its handler answers with land on its own stream too.
pub fn stream_of(task: &str) -> Option<String> {
    crate::tasks::all()
        .find(|t| t.name == task)
        .map(|t| t.stream().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::ports::VirtualClock;
    use runtime::sources::Source;
    use runtime::units::{Exit, ScriptedUnits, UnitHandle, UnitSpec, Units, UNIT_RAN};
    use tokio::sync::mpsc;

    #[test_id(thywrc2)]
    #[tokio::test]
    async fn an_end_drained_through_the_source_reaches_the_cockpits_unit_readers_and_its_ensure() {
        let clock = Arc::new(VirtualClock::new(0));
        let units = Arc::new(ScriptedUnits::new(clock.clone()));
        units.script("planted.ends", 1_000, Exit::Code(0));
        units
            .start(&UnitSpec {
                task: "planted.ends".into(),
                key: "r1".into(),
                argv: vec!["true".into()],
                env: vec![],
                cwd: None,
            })
            .unwrap();
        clock.advance(2_000);
        let before = cockpit_collect::probes::inputs::units_count();
        let (tx, mut rx) = mpsc::channel(4);
        let h = tokio::spawn(Box::new(over(units, clock)).run(tx));
        rx.recv().await.expect("the run's end");
        drop(rx);
        h.await.unwrap();
        assert!(cockpit_collect::probes::inputs::units_count() > before);
    }

    #[test_id(tnnols7)]
    #[tokio::test]
    async fn a_run_the_manager_ends_is_submitted_once_on_its_tasks_stream_or_on_units() {
        let task = crate::tasks::all()
            .find(|t| t.name != "heartbeat")
            .expect("a booted task");
        assert_eq!(stream_of(task.name).as_deref(), Some(task.stream()));
        assert_eq!(stream_of("planted.no_such_task"), None);
        let clock = Arc::new(VirtualClock::new(0));
        let units = Arc::new(ScriptedUnits::new(clock.clone()));
        units.script("planted.no_such_task", 1_000, Exit::Code(0));
        units
            .start(&UnitSpec {
                task: "planted.no_such_task".into(),
                key: "r1".into(),
                argv: vec!["true".into()],
                env: vec![],
                cwd: None,
            })
            .unwrap();
        clock.advance(2_000);
        let (tx, mut rx) = mpsc::channel(4);
        let source = over(units.clone(), clock.clone());
        let h = tokio::spawn(Box::new(source).run(tx));
        let got = rx.recv().await.expect("the run's end");
        drop(rx);
        h.await.unwrap();
        assert_eq!(
            (got.stream.as_str(), got.kind.tag.as_str()),
            (runtime::sources::UNITS_STREAM, UNIT_RAN)
        );
        let ran = UnitRan::from_event_kind(&got.kind).unwrap();
        assert_eq!(
            ran.handle,
            UnitHandle::of("planted.no_such_task", "r1").unwrap()
        );
        assert_eq!(ran.key_for("planted.no_such_task").as_deref(), Some("r1"));
    }

    /// A manager with nothing in what it wakes the source for.
    #[derive(Default)]
    struct Settled {
        asked: Arc<tokio::sync::Notify>,
        drains: std::sync::atomic::AtomicU64,
        wake: Arc<tokio::sync::Notify>,
        wire: std::sync::OnceLock<(
            std::os::unix::net::UnixStream,
            std::os::unix::net::UnixStream,
        )>,
    }

    impl UnitCompletions for Settled {
        fn wake(&self) -> runtime::Result<Option<Wake>> {
            let (end, _) = self
                .wire
                .get_or_init(|| std::os::unix::net::UnixStream::pair().unwrap());
            Ok(Some(Wake {
                fd: end.try_clone().unwrap().into(),
                pending: self.wake.clone(),
            }))
        }
        fn settled(&self) -> bool {
            self.asked.notify_one();
            true
        }
        fn ran(&self) -> runtime::Result<Vec<UnitRan>> {
            self.drains
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.asked.notify_one();
            Ok(vec![])
        }
    }

    #[test_id(tp39ljk)]
    #[tokio::test]
    async fn the_registered_source_submits_no_pool_job_for_a_wake_its_manager_settles() {
        let units = Arc::new(Settled::default());
        let (tx, rx) = mpsc::channel(4);
        let h = tokio::spawn(Box::new(over(units.clone(), Arc::new(VirtualClock::new(0)))).run(tx));
        units.asked.notified().await;
        for _ in 0..5 {
            units.wake.notify_one();
            units.asked.notified().await;
        }
        assert_eq!(
            units.drains.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the first drain alone"
        );
        assert_eq!(runtime::offload::pool_jobs(NAME), 1);
        h.abort();
        drop(rx);
    }

    struct Counting(&'static str, Arc<std::sync::atomic::AtomicU64>);

    impl runtime::Handler for Counting {
        fn interests(&self) -> &[&'static str] {
            std::slice::from_ref(&self.0)
        }
        fn handle(
            &self,
            _: &runtime::event::Ctx,
            _: &runtime::event::Projection,
            _: &runtime::Event,
        ) -> Vec<runtime::Command> {
            self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            vec![]
        }
    }

    #[test_id(tipks56)]
    #[tokio::test]
    async fn a_unit_ran_for_a_declared_unit_wakes_the_row_declaring_it_and_no_other() {
        use runtime::Executor;
        use std::sync::atomic::{AtomicU64, Ordering};
        let clock = Arc::new(VirtualClock::new(0));
        let units = Arc::new(ScriptedUnits::new(clock.clone()));
        units.script("x.service", 1_000, Exit::Code(0));
        units
            .start(&UnitSpec {
                task: "x.service".into(),
                key: "r1".into(),
                argv: vec!["true".into()],
                env: vec![],
                cwd: None,
            })
            .unwrap();
        let (hit, other) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let ran = UnitHandle::of("x.service", "r1").unwrap().name;
        let wake = |u: &str| runtime::Wake {
            units: vec![u.into()],
            ..Default::default()
        };
        let regs = vec![
            runtime::Registration::new("hit", Counting("hit", hit.clone())).with_wake(wake(&ran)),
            runtime::Registration::new("other", Counting("other", other.clone()))
                .with_wake(wake("y.service")),
        ];
        let changes = Arc::new(runtime::changes::ScriptedChanges::default());
        changes.set(1);
        let mut engine = runtime::Engine::open(runtime::MemJournal::new(), clock.clone(), regs, 1)
            .unwrap()
            .with_sweep(60_000, changes);
        for name in ["hit", "other"] {
            engine.start(name, runtime::EventKind::new(name, ""));
        }
        engine.run_until_idle().unwrap();
        assert_eq!(
            (hit.load(Ordering::SeqCst), other.load(Ordering::SeqCst)),
            (1, 1)
        );
        clock.advance(2_000);
        let (tx, mut rx) = mpsc::channel(4);
        let h = tokio::spawn(Box::new(scripted(units, clock)).run(tx));
        let sub = rx.recv().await.expect("the run's end");
        drop(rx);
        h.await.unwrap();
        engine.submit(&sub.id, &sub.stream, sub.kind).unwrap();
        engine.run_until_idle().unwrap();
        assert_eq!(
            (hit.load(Ordering::SeqCst), other.load(Ordering::SeqCst)),
            (2, 1)
        );
    }

    #[test_id(tkw3s7z)]
    #[tokio::test]
    async fn a_unit_ran_the_source_drains_wakes_the_three_cockpit_tiers() {
        use runtime::Executor;
        let settings = crate::fixture::fixture();
        let tiers: Vec<&crate::tasks::Task> = crate::tasks::g::TASKS
            .iter()
            .filter(|t| t.name.starts_with("cockpit-tier-"))
            .collect();
        assert_eq!(tiers.len(), 3);
        let clock = Arc::new(VirtualClock::new(0));
        let units = Arc::new(ScriptedUnits::new(clock.clone()));
        units.script("planted.ends", 1_000, Exit::Code(0));
        units
            .start(&UnitSpec {
                task: "planted.ends".into(),
                key: "r1".into(),
                argv: vec!["true".into()],
                env: vec![],
                cwd: None,
            })
            .unwrap();
        let regs = tiers
            .iter()
            .map(|t| crate::waking(t, &settings, (t.build)(&settings)))
            .collect();
        let changes = Arc::new(runtime::changes::ScriptedChanges::default());
        changes.set(1);
        let mut engine = runtime::Engine::open(runtime::MemJournal::new(), clock.clone(), regs, 1)
            .unwrap()
            .with_sweep(60_000, changes);
        for t in &tiers {
            let (_, stream, kind) = (t.boot)();
            engine.start(stream, kind);
        }
        let answer = |engine: &mut runtime::Engine| {
            for p in engine.pending_effects() {
                engine
                    .complete(&p.key, runtime::Outcome::Succeeded(String::new()))
                    .unwrap();
            }
            engine.run_until_idle().unwrap();
        };
        engine.run_until_idle().unwrap();
        answer(&mut engine);
        clock.advance(600_000);
        engine.run_until_idle().unwrap();
        answer(&mut engine);
        let observes = |engine: &runtime::Engine| {
            engine
                .status()
                .tasks
                .iter()
                .map(|t| (t.name.clone(), t.runs_by_wake.values().sum::<u64>()))
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let before = observes(&engine);
        let (tx, mut rx) = mpsc::channel(4);
        let h = tokio::spawn(Box::new(over(units, clock.clone())).run(tx));
        let sub = rx.recv().await.expect("the run's end");
        drop(rx);
        h.await.unwrap();
        engine.submit(&sub.id, &sub.stream, sub.kind).unwrap();
        clock.advance(600_000);
        engine.run_until_idle().unwrap();
        let after = observes(&engine);
        for t in &tiers {
            assert_eq!(
                after[t.name] - before[t.name],
                1,
                "{}: one run for the end",
                t.name
            );
        }
    }
}
