//! Units every program on a Mac shares. launchd starts each one and gives it a coalition; the
//! `unit-supervise` it starts runs the command, holds it to its limits and, however it ends, ends
//! all it started. What became of a unit is a record on disk, so any program can read it: launchd
//! itself tells nobody when a job ends.

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
mod supervise;

#[cfg(target_os = "macos")]
pub use mac::*;
#[cfg(target_os = "macos")]
pub use supervise::supervise;
