//! rebase-stale — rebases a submitted branch that went stale against its land ref
//! mechanically, so a bead reaches a dwarf only for a real content conflict or a red gate.
//! See DESIGN.md for the contract this implements.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod branch;
pub mod engine;
pub mod git;
pub mod holder;
pub mod merge_into;
pub mod record;
pub mod resolve;
pub mod said;
pub mod seam;
pub mod telemetry;
