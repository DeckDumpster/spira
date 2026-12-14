//! The reconciler's pure judgement: [`core`] is hysteresis over one invariant's raw readings,
//! [`alert`] the classes an escalation may name, [`record`] the status rows a pass records, [`clock`] an instant as a stamp and [`shadow`] the
//! kill switch. Nothing here reads a clock, a file or a socket.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod alert;
pub mod clock;
pub mod core;
pub mod record;
pub mod shadow;
