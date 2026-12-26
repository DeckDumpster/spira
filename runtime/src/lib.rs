//! runtime — the event/handler contract, the `Journal` trait with an in-memory and a
//! lifecycle-store implementation, the scheduler, the in-process executor and the conformance
//! suite every executor must pass.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod bridge;
pub use decider::calendar;
pub mod changes;
pub mod conformance;
pub mod engine;
pub mod event;
pub mod facts;
pub mod firings;
pub mod host;
pub mod journal;
#[cfg(target_os = "macos")]
pub mod launchd;
pub mod marker;
pub mod offload;
mod owed;
pub mod pools;
pub mod ports;
pub mod programs;
pub mod rows;
pub mod scheduler;
pub mod socket;
pub mod sources;
pub mod status_board;
pub mod systemctl;
pub mod taskrig;
pub mod turnwait;
pub mod units;
pub mod usage;
pub mod wide;

pub use engine::{Engine, Executor, FireCommands, LateReturn, Outcome, PendingEffect, Spent};
pub use event::*;
pub use journal::{
    Boot, EffectRow, FaultyJournal, Journal, MemJournal, Poison, ScheduleRow, StateRow, Turn,
};
pub use marker::{FileMarker, Mark, Marker, MemMarker, NullMarker};
pub use wide::{Fields, MemSink, NullSink, Value, Wide, WideSink};

/// `Refused` is deterministic (the journal looked and said no); `Fault` may clear on restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Fault,
    Refused,
    /// The journal may or may not have the write: a slow or lost reply, never a verdict.
    CannotTell,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeError(pub String, pub Class);

impl RuntimeError {
    pub fn new(m: impl Into<String>) -> Self {
        RuntimeError(m.into(), Class::Fault)
    }

    pub fn refused(m: impl Into<String>) -> Self {
        RuntimeError(m.into(), Class::Refused)
    }

    pub fn cannot_tell(m: impl Into<String>) -> Self {
        RuntimeError(m.into(), Class::CannotTell)
    }

    pub fn is_refused(&self) -> bool {
        self.1 == Class::Refused
    }

    pub fn is_cannot_tell(&self) -> bool {
        self.1 == Class::CannotTell
    }
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RuntimeError {}

pub type Result<T> = std::result::Result<T, RuntimeError>;

impl From<unit_model::NameRefused> for RuntimeError {
    fn from(e: unit_model::NameRefused) -> Self {
        RuntimeError::refused(e.0)
    }
}
