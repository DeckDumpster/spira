//! What the pipeline sweep reads and what it makes of it. A source program publishes the
//! readings; the deciders turn them into the ops report and one alarm each.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod alarm;
pub mod data;
pub mod escalate;
pub mod failed;
pub mod finding;
pub mod render;
pub mod testing;
pub mod time;

pub use data::*;
pub use finding::Finding;

/// The program that publishes the readings and runs the requests the deciders make of the outside.
pub const PROGRAM: &str = "source-tower";

/// The fact a source program publishes for each reading the sweep takes, as its declaration names it.
pub mod fact {
    pub const FAILED_UNITS: &str = "sweep.failed-units";
    pub const DRAIN: &str = "sweep.drain";
    pub const COUNTERS: &str = "sweep.counters";
    pub const STRANDED: &str = "sweep.stranded";
    pub const RELEASE: &str = "sweep.release";
    pub const GATE: &str = "sweep.gate";
    pub const IDLE: &str = "sweep.idle";
    pub const REPORT: &str = "sweep.report";
}

/// The requests a decider makes of the outside, as the program names them.
pub mod request {
    pub const ALARM: &str = "source-tower.alarm";
    pub const CLEAR: &str = "source-tower.clear";
    pub const DRAIN_CHECK: &str = "source-tower.drain-check";
    pub const PROMPT: &str = "source-tower.prompt";
    pub const LOG: &str = "source-tower.log";
}
