//! heimdall — the watchdog over the loop. See DESIGN.md.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod alarm;
pub mod alerts;
pub mod broker;
pub mod classify;
pub mod conditions;
pub mod fallback;
pub mod gather;
pub mod hosted;
pub mod pass;
pub mod reconcile;
pub mod serve;
pub mod sources;
pub mod state;
pub mod streak;
pub mod util;
pub mod wake;
pub mod watch;
