//! The reconciler's pure judgement: [`core`] is hysteresis over one invariant's raw readings,
//! [`alert`] when a gap alerts and what it says, [`flow`] the flow invariants' raw readings, and
//! [`record`] the status rows a pass records, [`clock`] an instant as a stamp. Nothing here reads
//! a clock, a file or a socket.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod alert;
pub mod clock;
pub mod core;
pub mod flow;
pub mod record;
