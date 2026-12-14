//! incident — turn a production event into a held alarm or a bead, deduplicated on its
//! reference, through one control-store row per unfiled reference. DESIGN.md has the
//! contract, the scar and what was retired.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod alarm;
pub mod alarms_pass;
pub mod attempts;
pub mod clear;
pub mod decide;
#[cfg(test)]
mod fake;
pub mod grafana;
pub mod intake;
pub mod page;
pub mod ports;
pub mod real;
pub mod recovery;
pub mod run;
pub mod stub_bd;
pub mod supersede;
