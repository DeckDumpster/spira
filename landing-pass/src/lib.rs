//! landing-pass — the one landing pass for every land mode. See DESIGN.md for the contract
//! this implements.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod ask;
pub mod budget;
pub mod cli;
pub mod gateq;
pub mod halt;
pub mod land_verify;
pub mod lifecycle;
pub mod model;
pub mod order;
pub mod pass;
pub mod ports;
pub mod pr;
pub mod pr_branch;
pub mod push;
pub mod real;
pub mod records;
mod ref_moves;
pub mod refute;
pub mod report;
pub mod review;
pub mod seam;
pub mod signals;
pub mod steward;
pub mod stops;
pub mod telemetry;
pub mod text_only;
pub mod util;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod testutil;
