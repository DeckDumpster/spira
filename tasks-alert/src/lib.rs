//! Family E: `alert`, `inbox.notify`, `incident.probe` and the backup-age, CI-spill, dwarf-usage,
//! off-box, pass-rate, store-unit, throughput, transitions and unit-usage watchers. Each module
//! is one task, its doc comment the task's contract (`wiki/projects/spira/designs/tasks/<task>.md`);
//! each task's own module holds its row.
//!
//! The `unit.*` effects are served by the host's shared rows, so none appears on a row here.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub use task_kernel::activation;
pub mod alert;
pub mod dependency;
pub mod halt;
pub mod peers;
pub mod world;
include!(concat!(env!("OUT_DIR"), "/task_modules.rs"));

/// What the alert tasks ask of the host's effects.
pub trait Host: 'static {
    fn run_dir(&self) -> &std::path::Path;
    fn metrics_endpoint(&self) -> Option<&str>;
    fn units(&self) -> Option<&dyn runtime::units::Units>;
    /// The mail environment `alert` sends under.
    fn concierge_mail(&self) -> Option<&mail::env::Env>;
    /// Records that an observe read the world, for the host's watch topics.
    fn watch_track(&self, input: &str);
}
