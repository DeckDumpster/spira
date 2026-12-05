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
use runtime::unit_catch_up::CatchUp;
use runtime::units::{RanOutput, UnitCompletions, UnitRan, Wake};

use crate::tasks::g::unit_ran::NAME;

/// How often the source drains a backend that has no wake to wait on, and retries a failed drain.
pub const DRAIN_EVERY: Duration = Duration::from_millis(500);

/// The source over `completions`: the instance the host's `unit.*` effects run on, so a
/// transient unit's captured output and every signal its connection subscribed to are drained
/// by the one reader. This is the form `main.rs` registers.
pub fn over(completions: Arc<dyn UnitCompletions>, clock: Arc<dyn Clock>) -> UnitRanSource {
    UnitRanSource::polled(NAME, Arc::new(Counted(completions)), clock, DRAIN_EVERY).routed(stream_of)
}

/// [`over`], delivering at start what changed while no scheduler ran (`catch_up`).
pub fn over_catching_up(completions: Arc<dyn UnitCompletions>, clock: Arc<dyn Clock>, catch_up: CatchUp) -> UnitRanSource {
    over(completions, clock).catching_up(catch_up)
}

/// Tells the cockpit probes that read unit states that a unit ended.
struct Counted(Arc<dyn UnitCompletions>);

impl UnitCompletions for Counted {
    fn wake(&self) -> runtime::Result<Option<Wake>> {
        self.0.wake()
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

/// [`scripted`], delivering at start what changed while no source ran (`catch_up`).
pub fn scripted_catching_up(units: Arc<runtime::units::ScriptedUnits>, clock: Arc<dyn Clock>, catch_up: CatchUp) -> UnitRanSource {
    scripted(units, clock).catching_up(catch_up)
}

/// The stream of the booted task named `task` (`tasks::all()`), where its `unit.ran` lands so
/// the commands its handler answers with land on its own stream too.
pub fn stream_of(task: &str) -> Option<String> {
    crate::tasks::all().find(|t| t.name == task).map(|t| t.stream().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::ports::VirtualClock;
    use runtime::sources::Source;
    use tokio::sync::mpsc;
    use runtime::units::{Exit, ScriptedUnits, UnitHandle, Units, UnitSpec, UNIT_RAN};

    #[test_id(thywrc2)]
    #[tokio::test]
    async fn an_end_drained_through_the_source_reaches_the_cockpits_unit_readers_and_its_ensure() {
        let clock = Arc::new(VirtualClock::new(0));
        let units = Arc::new(ScriptedUnits::new(clock.clone()));
        units.script("planted.ends", 1_000, Exit::Code(0));
        units.start(&UnitSpec { task: "planted.ends".into(), key: "r1".into(), argv: vec!["true".into()], env: vec![], cwd: None }).unwrap();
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
        let task = crate::tasks::all().find(|t| t.name != "heartbeat").expect("a booted task");
        assert_eq!(stream_of(task.name).as_deref(), Some(task.stream()));
        assert_eq!(stream_of("planted.no_such_task"), None);
        let clock = Arc::new(VirtualClock::new(0));
        let units = Arc::new(ScriptedUnits::new(clock.clone()));
        units.script("planted.no_such_task", 1_000, Exit::Code(0));
        units.start(&UnitSpec { task: "planted.no_such_task".into(), key: "r1".into(), argv: vec!["true".into()], env: vec![], cwd: None }).unwrap();
        clock.advance(2_000);
        let (tx, mut rx) = mpsc::channel(4);
        let source = over(units.clone(), clock.clone());
        let h = tokio::spawn(Box::new(source).run(tx));
        let got = rx.recv().await.expect("the run's end");
        drop(rx);
        h.await.unwrap();
        assert_eq!((got.stream.as_str(), got.kind.tag.as_str()), (runtime::sources::UNITS_STREAM, UNIT_RAN));
        let ran = UnitRan::from_event_kind(&got.kind).unwrap();
        assert_eq!(ran.handle, UnitHandle::of("planted.no_such_task", "r1").unwrap());
        assert_eq!(ran.key_for("planted.no_such_task").as_deref(), Some("r1"));
    }

    struct Counting(&'static str, Arc<std::sync::atomic::AtomicU64>);

    impl runtime::Handler for Counting {
        fn interests(&self) -> &[&'static str] {
            std::slice::from_ref(&self.0)
        }
        fn handle(&self, _: &runtime::event::Ctx, _: &runtime::event::Projection, _: &runtime::Event) -> Vec<runtime::Command> {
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
        units.start(&UnitSpec { task: "x.service".into(), key: "r1".into(), argv: vec!["true".into()], env: vec![], cwd: None }).unwrap();
        let (hit, other) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let ran = UnitHandle::of("x.service", "r1").unwrap().name;
        let wake = |u: &str| runtime::Wake { units: vec![u.into()], ..Default::default() };
        let regs = vec![runtime::Registration::new("hit", Counting("hit", hit.clone())).with_wake(wake(&ran)), runtime::Registration::new("other", Counting("other", other.clone())).with_wake(wake("y.service"))];
        let changes = Arc::new(runtime::changes::ScriptedChanges::default());
        changes.set(1);
        let mut engine = runtime::Engine::open(runtime::MemJournal::new(), clock.clone(), regs, 1).unwrap().with_sweep(60_000, changes);
        for name in ["hit", "other"] {
            engine.start(name, runtime::EventKind::new(name, ""));
        }
        engine.run_until_idle().unwrap();
        assert_eq!((hit.load(Ordering::SeqCst), other.load(Ordering::SeqCst)), (1, 1));
        clock.advance(2_000);
        let (tx, mut rx) = mpsc::channel(4);
        let h = tokio::spawn(Box::new(scripted(units, clock)).run(tx));
        let sub = rx.recv().await.expect("the run's end");
        drop(rx);
        h.await.unwrap();
        engine.submit(&sub.id, &sub.stream, sub.kind).unwrap();
        engine.run_until_idle().unwrap();
        assert_eq!((hit.load(Ordering::SeqCst), other.load(Ordering::SeqCst)), (2, 1));
    }

    #[test_id(tkw3s7z)]
    #[tokio::test]
    async fn a_unit_ran_the_source_drains_wakes_the_three_cockpit_tiers() {
        use runtime::Executor;
        let settings = crate::fixture::fixture();
        let tiers: Vec<&crate::tasks::Task> = crate::tasks::g::TASKS.iter().filter(|t| t.name.starts_with("cockpit-tier-")).collect();
        assert_eq!(tiers.len(), 3);
        let clock = Arc::new(VirtualClock::new(0));
        let units = Arc::new(ScriptedUnits::new(clock.clone()));
        units.script("planted.ends", 1_000, Exit::Code(0));
        units.start(&UnitSpec { task: "planted.ends".into(), key: "r1".into(), argv: vec!["true".into()], env: vec![], cwd: None }).unwrap();
        let regs = tiers.iter().map(|t| crate::waking(t, &settings, (t.build)(&settings))).collect();
        let changes = Arc::new(runtime::changes::ScriptedChanges::default());
        changes.set(1);
        let mut engine = runtime::Engine::open(runtime::MemJournal::new(), clock.clone(), regs, 1).unwrap().with_sweep(60_000, changes);
        for t in &tiers {
            let (_, stream, kind) = (t.boot)();
            engine.start(stream, kind);
        }
        let answer = |engine: &mut runtime::Engine| {
            for p in engine.pending_effects() {
                engine.complete(&p.key, runtime::Outcome::Succeeded(String::new())).unwrap();
            }
            engine.run_until_idle().unwrap();
        };
        engine.run_until_idle().unwrap();
        answer(&mut engine);
        clock.advance(600_000);
        engine.run_until_idle().unwrap();
        answer(&mut engine);
        let observes = |engine: &runtime::Engine| engine.status().tasks.iter().map(|t| (t.name.clone(), t.runs_by_wake.values().sum::<u64>())).collect::<std::collections::BTreeMap<_, _>>();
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
            assert_eq!(after[t.name] - before[t.name], 1, "{}: one run for the end", t.name);
        }
    }

    mod catch_up {
        use super::*;
        use runtime::host::Submit;
        use runtime::unit_catch_up::{CatchUp, MemMemory};
        use runtime::units::{UnitFacts, UnitState};

        struct World {
            clock: Arc<VirtualClock>,
            units: Arc<ScriptedUnits>,
            memory: Arc<MemMemory>,
            declared: Vec<String>,
        }

        impl World {
            fn new(declared: &[&str]) -> Self {
                let clock = Arc::new(VirtualClock::new(0));
                World { units: Arc::new(ScriptedUnits::new(clock.clone())), clock, memory: Arc::new(MemMemory::default()), declared: declared.iter().map(|d| d.to_string()).collect() }
            }

            /// A new source over what the last one left, as a scheduler restart builds it.
            fn source(&self) -> runtime::sources::UnitRanSource {
                self.units.restart_reader();
                scripted_catching_up(self.units.clone(), self.clock.clone(), CatchUp::new(self.units.clone(), self.declared.clone(), self.memory.clone()))
            }

            fn put(&self, name: &str, state: UnitState) {
                self.units.install(name, UnitFacts { state, main_pid: None, exit: None, since_ms: Some(self.clock.now_ms()) });
            }
        }

        fn due(source: &mut runtime::sources::UnitRanSource, now: u64) -> Vec<(String, UnitRan)> {
            source.scripted().unwrap().take_due(now).into_iter().map(|s| (s.stream, UnitRan::from_event_kind(&s.kind).unwrap())).collect()
        }

        fn start(units: &ScriptedUnits, key: &str) {
            units.start(&UnitSpec { task: "planted.ends".into(), key: key.into(), argv: vec!["true".into()], env: vec![], cwd: None }).unwrap();
        }

        #[test_id(tsvgys9)]
        #[test]
        fn a_run_that_ended_while_the_source_was_stopped_is_delivered_once_with_its_result() {
            let w = World::new(&[]);
            w.units.script("planted.ends", 1_000, Exit::Code(7));
            let mut first = w.source();
            assert!(due(&mut first, 0).is_empty());
            start(&w.units, "r1");
            w.clock.advance(100);
            assert!(due(&mut first, 100).is_empty());
            drop(first);
            w.clock.advance(5_000);
            let mut second = w.source();
            let got = due(&mut second, 5_100);
            let ran = UnitHandle::of("planted.ends", "r1").unwrap();
            assert_eq!(got.len(), 1, "{got:?}");
            assert_eq!((got[0].0.as_str(), &got[0].1.handle, got[0].1.exit), (runtime::sources::UNITS_STREAM, &ran, Exit::Code(7)));
            assert!(due(&mut second, 5_200).is_empty());
            assert!(due(&mut w.source(), 5_300).is_empty());
        }

        #[test_id(t9qrcde)]
        #[test]
        fn a_run_followed_before_the_stop_is_followed_once_after_it() {
            let w = World::new(&[]);
            w.units.script("planted.ends", 10_000, Exit::Code(0));
            let mut first = w.source();
            due(&mut first, 0);
            start(&w.units, "r1");
            due(&mut first, 0);
            drop(first);
            let mut second = w.source();
            assert!(due(&mut second, 0).is_empty());
            w.clock.advance(11_000);
            assert_eq!(due(&mut second, 11_000).len(), 1);
            assert!(due(&mut second, 11_001).is_empty());
        }

        #[test_id(tjuktk7)]
        #[test]
        fn a_declared_unit_that_went_down_failed_or_started_while_stopped_is_delivered_once() {
            let w = World::new(&["a.service", "b.service", "c.service"]);
            w.put("a.service", UnitState::Active);
            w.put("b.service", UnitState::Active);
            w.put("c.service", UnitState::Inactive);
            let mut first = w.source();
            assert_eq!(due(&mut first, 0).len(), 3, "a unit never delivered is a change");
            drop(first);
            w.clock.advance(1_000);
            w.put("a.service", UnitState::Inactive);
            w.put("b.service", UnitState::Failed);
            w.put("c.service", UnitState::Active);
            let mut second = w.source();
            let got: Vec<(String, Exit)> = due(&mut second, 1_000).into_iter().map(|(_, r)| (r.handle.name, r.exit)).collect();
            assert_eq!(got, [("a.service".to_string(), Exit::Code(0)), ("b.service".to_string(), Exit::Unknown), ("c.service".to_string(), Exit::Code(0))]);
            assert!(due(&mut second, 1_001).is_empty());
            assert!(due(&mut w.source(), 1_002).is_empty(), "delivered once, not at every start");
        }

        #[test_id(tz2ve53)]
        #[test]
        fn with_no_unit_changed_the_start_delivers_nothing_and_no_task_runs() {
            use runtime::Executor;
            use std::sync::atomic::{AtomicU64, Ordering};
            let w = World::new(&["x.service"]);
            w.put("x.service", UnitState::Active);
            let hit = Arc::new(AtomicU64::new(0));
            let wake = runtime::Wake { units: vec!["x.service".into()], ..Default::default() };
            let regs = vec![runtime::Registration::new("hit", Counting("hit", hit.clone())).with_wake(wake)];
            let changes = Arc::new(runtime::changes::ScriptedChanges::default());
            changes.set(1);
            let mut engine = runtime::Engine::open(runtime::MemJournal::new(), w.clock.clone(), regs, 1).unwrap().with_sweep(60_000, changes);
            engine.start("hit", runtime::EventKind::new("hit", ""));
            engine.run_until_idle().unwrap();
            let base = hit.load(Ordering::SeqCst);
            let turn = |source: &mut runtime::sources::UnitRanSource, engine: &mut runtime::Engine| {
                for Submit { id, stream, kind, .. } in source.scripted().unwrap().take_due(0) {
                    engine.submit(&id, &stream, kind).unwrap();
                }
                engine.run_until_idle().unwrap();
                hit.load(Ordering::SeqCst)
            };
            assert_eq!(turn(&mut w.source(), &mut engine), base + 1, "the first start delivers the unit");
            assert_eq!(turn(&mut w.source(), &mut engine), base + 1, "an unchanged unit wakes no task at the next start");
            w.clock.advance(5);
            w.put("x.service", UnitState::Inactive);
            assert_eq!(turn(&mut w.source(), &mut engine), base + 2, "a changed unit wakes its task once");
        }
    }
}
