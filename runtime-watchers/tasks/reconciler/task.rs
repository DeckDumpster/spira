//! The engine's host task: each wake runs the rows (`reconciler_rows`).

mod effects;
mod hosting;
pub use hosting::*;
mod row;
pub use row::{TaskRow, CLASSES};

use runtime::event::*;

pub const STREAM: &str = "watch.reconciler";
pub const TICK: EventKindTag = "reconciler.tick";
pub const NAME: &str = "reconciler";

pub use crate::reconciler_config::Reconciler;

impl Reconciler {
    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("reconciler/boot", STREAM, EventKind::new(TICK, ""))
    }
}

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn reconciler_rows_pass(&self, input: &str) -> Result<String, String>;
}

/// What this task reads of the host's settings.
pub trait SettingsBinding: crate::Config {
    /// What the engine's rows read, which the reconciler row hosts.
    fn reconciler_reads(&self) -> Vec<reconciler_engine::table::Reads>;
    /// The files the engine's rows read.
    fn reconciler_row_files(&self) -> Vec<std::path::PathBuf>;
    /// The wake the engine's rows add to the reconciler row's.
    fn reconciler_wake(&self, base: runtime::Wake) -> runtime::Wake;
}
