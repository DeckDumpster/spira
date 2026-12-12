//! The mender's side of a failing round pass. `pack` is what it is given, the read verbs are
//! how it asks for more, `outcome` is how it answers. Every other fact about the failure —
//! the deadline, the caps, the escalation check — is the lifecycle machine's, not this crate's.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod attribution;
pub mod death;
pub mod hold;
pub mod moves;
pub mod outcome;
pub mod pack;
pub mod probe;
pub mod reach;
pub mod review;
pub mod signature;
pub mod telemetry;
pub mod verbs;
