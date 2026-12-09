//! The real `unit.ran` source (`tasks_cockpit::unit_ran`): every run the unit manager reports ended is
//! submitted once, through `runtime::sources::UnitRanSource`, on the stream of the task its unit
//! name names ([`stream_of`]), or on `units` for a unit no booted task owns. On Linux the
//! manager is the systemd user manager over D-Bus; elsewhere it is the child-process backend,
//! which only knows the runs it started, so it must be the same instance the `unit.*` effects
//! run on. A row that declares a unit is not woken from here but by the end `unit-run` publishes
//! on `unit/<name>/ran`, which is said whether or not the scheduler is running.

use std::sync::Arc;
use std::time::Duration;

use runtime::ports::Clock;
use runtime::sources::UnitRanSource;
use runtime::units::{RanOutput, UnitCompletions, UnitRan, Wake};

use tasks_cockpit::unit_ran::NAME;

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

/// The stream of the booted task named `task` (`groups::all()`), where its `unit.ran` lands so
/// the commands its handler answers with land on its own stream too.
pub fn stream_of(task: &str) -> Option<String> {
    crate::groups::all()
        .find(|t| t.name == task)
        .map(|t| t.stream().to_string())
}

