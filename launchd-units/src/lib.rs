//! Units every program on a Mac shares. launchd starts each one and gives it a coalition; the
//! `unit-supervise` it starts runs the command, holds it to its limits and, however it ends, ends
//! all it started. What became of a unit is a record on disk, so any program can read it: launchd
//! itself tells nobody when a job ends.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

// Only the macOS code uses these; `otel-binaries` requires the dependency on every platform.
#[cfg(not(target_os = "macos"))]
use {spira_config as _, spira_otel as _};

#[cfg(target_os = "macos")]
mod calendar;
#[cfg(target_os = "macos")]
mod installed;
#[cfg(target_os = "macos")]
mod mac;
mod names;
#[cfg(target_os = "macos")]
mod supervise;
#[cfg(target_os = "macos")]
mod unit_file;

#[cfg(target_os = "macos")]
pub use installed::{Installed, State};
#[cfg(target_os = "macos")]
pub use mac::*;
pub use names::{make_systemd_links, systemd_links};
#[cfg(target_os = "macos")]
pub use supervise::supervise;
#[cfg(target_os = "macos")]
pub use unit_file::{nice_of, UnitFile, EVEN_WEIGHT};
