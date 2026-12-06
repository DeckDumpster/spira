//! The reconciler's invariant engine: (desired, observed) in, per-invariant gaps and remedy
//! verdicts out. [`core`] is the pure diff-plus-hysteresis logic; [`alert`] is the pure half
//! of the evidence-carrying wake to the Concierge; [`io`] is the seam that persists
//! hysteresis state across passes and appends each pass's verdicts to the time series.
//! Callers own observation — reading units, /proc, the
//! store, the forge — and feed the result in as a [`core::RawStatus`].

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod alert;
pub mod arm;
pub mod assemble;
pub mod causal_map;
pub mod clock;
pub mod core;
pub mod decision;
pub mod effect;
pub mod flow;
pub mod goodput_pass;
pub mod holds;
pub mod io;
pub mod mail;
pub mod pass_record;
pub mod paths;
pub mod rank;
pub mod select;
pub mod table;

pub use alert::{classify_escalation, compose_alert, should_alert, EscalationClass};
pub use core::{last_remedy, record_remedy, step, HysteresisState, RawStatus, Verdict};
