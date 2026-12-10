//! The sentinel task group: `sentinel.call` and `sift`, each on `task_kernel::shape` with its own
//! row, classes and host needs; and the runners of `gate.worker`, `sweep.target` and
//! `submission-provision`, whose decisions are in `deciders`.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

use std::path::Path;

include!(concat!(env!("OUT_DIR"), "/task_modules.rs"));
pub mod acts;
pub mod attempts;
pub mod gate_worker;
pub mod held_inputs;
pub mod submission_provision;
pub mod sweep_target;
pub use bead::hold_review;
pub mod status_verbs;
pub mod view_reads;

/// What the group asks of the host's effects.
pub trait Host: 'static {
    fn run_dir(&self) -> &Path;
    /// The store's socket.
    fn lc_socket(&self) -> &Path;
    fn metrics_endpoint(&self) -> Option<&str>;
    fn units(&self) -> Option<&dyn runtime::units::Units>;
    /// The registry of repositories under `home`, built again only when what it reads moved.
    fn held_registry(&self, run: &Path, home: &Path) -> spira_config::repos::Registry;
    /// One `unit.*` effect (`spec.name`) on the host's unit manager.
    fn unit(&self, spec: &runtime::event::EffectSpec) -> Result<String, String>;
}
