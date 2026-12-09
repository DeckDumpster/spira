//! cockpit-collect as a library: the probe library and [`tiers`], the in-process face the cockpit's snapshot program
//! (`cockpit-snapshot`) calls instead of re-executing this binary per probe.
//! `main.rs` is the CLI over the same modules.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod io;
pub mod metrics;
pub mod probes;
pub mod quoting;
pub mod store;
pub mod tiers;
pub mod timeutil;
