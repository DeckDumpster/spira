//! round-vm — a pool of one ephemeral round VM from the hypervisor. See DESIGN.md.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod alarm;
pub mod bins;
pub mod ci_yield;
pub mod cli;
pub mod config;
pub mod executor;
pub mod fixtures;
pub mod host;
pub mod job;
pub mod load;
pub mod machine;
pub mod naming;
pub mod policy_run;
pub mod pool;
pub mod pressure;
pub mod procs;
pub mod progress;
pub mod provider;
pub mod pve;
pub mod recipe;
pub mod run;
pub mod schema;
pub mod section;
pub mod spool;
pub mod telemetry;
pub mod template;
pub mod vm_fault;
pub mod worker;

#[cfg(test)]
pub mod testutil;
