//! The real `unit.ran` source (`task_kernel::unit_ran`): every run the unit manager reports ended is
//! submitted once, through `runtime::sources::UnitRanSource`, on the stream of the task its unit
//! name names (the composition's [`StreamOf`]), or on `units` for a unit no booted task owns. On Linux the
//! manager is the systemd user manager over D-Bus; elsewhere it is the child-process backend,
//! which only knows the runs it started, so it must be the same instance the `unit.*` effects
//! run on. A row that declares a unit is not woken from here but by the end `unit-run` publishes
//! on `unit/<name>/ran`, which is said whether or not the scheduler is running.

use std::sync::Arc;

use runtime::ports::Clock;
use runtime::sources::UnitRanSource;
use runtime::units::{Drained, UnitCompletions, UnitRan, Wake};

/// The source over `completions`: the instance the host's `unit.*` effects run on, so a
/// transient unit's captured output and every signal its connection subscribed to are drained
/// by the one reader. This is the form `main.rs` registers. Refused for a backend with no wake.
pub fn over(
    name: &'static str,
    completions: Arc<dyn UnitCompletions>,
    clock: Arc<dyn Clock>,
    stream_of: StreamOf,
) -> runtime::Result<UnitRanSource> {
    let source = UnitRanSource::polled(name, Arc::new(Counted(completions)), clock)?;
    Ok(source.routed(move |task| stream_of(task)))
}

/// The stream of the booted task named `task`, where its `unit.ran` lands so the commands its
/// handler answers with land on its own stream too.
pub type StreamOf = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Tells the cockpit probes that read unit states that a unit ended.
struct Counted(Arc<dyn UnitCompletions>);

impl UnitCompletions for Counted {
    fn kind(&self) -> &'static str {
        self.0.kind()
    }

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

    fn ended(&self) -> Drained {
        told(self.0.ended())
    }

    fn held(&self) -> Drained {
        told(self.0.held())
    }
}

fn told(drained: Drained) -> Drained {
    let ends = match &drained {
        Ok(ends) => ends,
        Err(failed) => &failed.ends,
    };
    if !ends.is_empty() {
        held_inputs::units_moved();
    }
    drained
}

/// The same source over the simulator's units, for a virtual-time driver: routed alike.
pub fn scripted(
    name: &'static str,
    units: Arc<runtime::units::ScriptedUnits>,
    clock: Arc<dyn Clock>,
    stream_of: StreamOf,
) -> UnitRanSource {
    UnitRanSource::scripted(name, units, clock).routed(move |task| stream_of(task))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use runtime::ports::VirtualClock;
    use runtime::sources::Source;
    use runtime::units::{
        DrainFailed, Exit, NextEnd, RanOutput, ScriptedUnits, UnitSpec, Units as _,
    };

    use super::*;

    /// A backend whose drain fails holding one end, with another still in its connection.
    struct Failing {
        ends: Vec<UnitRan>,
        drains: AtomicU64,
    }

    fn with_output(r: &UnitRan) -> (UnitRan, RanOutput) {
        (r.clone(), RanOutput::default())
    }

    impl UnitCompletions for Failing {
        fn kind(&self) -> &'static str {
            "systemd"
        }

        fn wake(&self) -> runtime::Result<Option<Wake>> {
            let never: NextEnd = Box::new(|| Box::pin(std::future::pending()));
            Ok(Some(Wake::Owed(never)))
        }

        fn ran(&self) -> runtime::Result<Vec<UnitRan>> {
            Ok(Vec::new())
        }

        fn ended(&self) -> Drained {
            self.drains.fetch_add(1, Ordering::SeqCst);
            Err(DrainFailed {
                ends: vec![with_output(&self.ends[0])],
                error: runtime::RuntimeError::new("Subscribe: refused"),
            })
        }

        fn held(&self) -> Drained {
            Ok(vec![with_output(&self.ends[1])])
        }
    }

    fn two_ends() -> Vec<UnitRan> {
        let units = ScriptedUnits::new(Arc::new(VirtualClock::new(0)));
        for task in ["first", "second"] {
            units.script(task, 1_000, Exit::Code(0));
            let spec = UnitSpec {
                task: task.into(),
                key: "k".into(),
                argv: vec!["x".into()],
                env: vec![],
                cwd: None,
            };
            let h = units.start(&spec).unwrap();
            units.stop(&h).unwrap();
        }
        units.ran().unwrap()
    }

    #[test_id(trszbcw)]
    #[tokio::test]
    async fn a_failed_drain_through_the_hosts_wiring_submits_held_ends_without_draining_again() {
        let ends = two_ends();
        let backend = Arc::new(Failing {
            ends: ends.clone(),
            drains: AtomicU64::new(0),
        });
        let source = over(
            "unit.ran",
            backend.clone(),
            Arc::new(VirtualClock::new(0)),
            Arc::new(|_| None),
        )
        .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        Box::new(source).run(tx).await;
        for end in &ends {
            let s = rx.try_recv().expect("an end");
            assert_eq!(
                UnitRan::from_event_kind(&s.kind).unwrap().handle,
                end.handle
            );
        }
        let last = rx.try_recv().expect("the fault");
        assert_eq!(
            last.fault.as_deref(),
            Some("source unit.ran: Subscribe: refused")
        );
        assert_eq!(backend.drains.load(Ordering::SeqCst), 1);
    }
}
