//! The scheduler service's host machinery that reads no task: settings loading, registering and
//! waking the rows a composition hands it, the engine's start-up, the control socket and status,
//! re-pinning, the engine's sink, the store's projection, and the sources that submit events to
//! it from outside. What runs it under systemd and the resident topic publisher live here too.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod composition;
pub mod decision;
pub mod dial;
pub mod facts;
pub mod held_inputs;
pub mod modes;
pub mod notify;
pub mod pr_topics;
pub mod programs;
pub mod repin;
pub mod resident;
pub mod resident_topics;
pub mod settings;
pub mod sink;
pub mod sources;
pub mod status;
pub mod store;
pub mod watch_topics;

pub use composition::{Check, Composition, StoreViews};
pub use settings::{HostSettings, Pinned};

/// `line` under the UTC stamp every line in the service's log carries.
pub fn stamped(line: &str) -> String {
    format!(
        "{} {line}",
        task_kernel::time::iso8601(
            runtime::ports::Clock::now_ms(&runtime::ports::WallClock) / 1000
        )
    )
}
