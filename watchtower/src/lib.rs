//! watchtower as a library: the readings the sweep takes and the sentinel's detectors, which the
//! sentinel's pass calls in-process.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod branch_guard;
pub mod conditions;
pub mod cpu_throttle;
pub mod ctrl_gate;
pub mod deadline;
pub mod deploy_fault;
pub mod disk_mem;
pub mod env;
pub mod failed_units;
pub mod fsstat;
pub mod gate_wait;
pub mod git;
pub mod host_real;
pub mod host_section;
pub mod incident;
pub mod lapsed;
pub mod lc;
pub use hel::lock_holders;
pub mod log;
pub mod process;
pub mod seams;
pub mod sweep;
