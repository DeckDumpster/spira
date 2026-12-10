//! `hold-sweep`'s row: its decision is the `hold-sweep` decider's, called on the decider contract
//! with the store reads it declares; here are the runners that read its files, keep its diagnosis
//! cases and file what it asks for.

pub mod config;
mod effects;
mod row;
pub use deciders::hold_sweep::{
    Carry, CaseCall, CaseOp, CaseRef, CaseState, CaseView, Decide, EventRow, Filing, Observed,
    Record, Start, Sweep, CASE, FILE, MAIL, NAME, OBSERVE, RECORD, START, STATE, STREAM, TICK,
};
pub use row::{TaskRow, CLASSES};

use decider::Decider;
use runtime::event::*;
use task_kernel::decide::{Decides, Wiring};

pub fn registration(config: deciders::hold_sweep::Config) -> Registration {
    let decide = Decide::default();
    let asks = decide.declares().to_vec();
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "hold-sweep.heard",
        source: None,
    };
    Registration::new(NAME, Decides::new(decide, config, wiring))
        .with_facts(&asks)
        .with_rows(RowCodec {
            stream: STREAM,
            also: &[],
            tag: STATE,
            split: runtime::rows::split_whole,
            join: runtime::rows::join_whole,
        })
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("hold-sweep/boot", STREAM, EventKind::new(TICK, ""))
}

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn hold_sweep_observe(&self) -> Result<String, String>;
    fn hold_sweep_start(&self, input: &str) -> Result<String, String>;
    fn hold_sweep_case(&self, input: &str) -> Result<String, String>;
    fn hold_sweep_file(&self, input: &str) -> Result<String, String>;
    fn hold_sweep_record(&self, input: &str) -> Result<String, String>;
}
