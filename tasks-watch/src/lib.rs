//! Family D, the watcher and alarm tasks: `broker.exec` and the `watch.mend`, `watch.perf`,
//! `watch.refusals`, `watch.runtime` and `watch.skew` watchers.
//! Each module is one task's row, declared by its `task.toml`, with its effect classes and what it
//! needs of the host; `watch.mend`, `watch.refusals`, `watch.runtime` and `watch.skew` decide as deciders, the others on [`pattern`].

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

use std::path::Path;

include!(concat!(env!("OUT_DIR"), "/task_modules.rs"));
pub use task_kernel::pattern;

/// What every watcher that reads the store or the metrics asks of the host's effects.
pub trait Host: 'static {
    fn run_dir(&self) -> &Path;
    /// The store's socket.
    fn lc_socket(&self) -> &Path;
    fn metrics_endpoint(&self) -> Option<&str>;
}
