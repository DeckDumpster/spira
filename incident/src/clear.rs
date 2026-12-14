//! The detectors that end their own events, as a `clear:` label and an alarm row name them.

pub const LANDING_STALL: &str = "landing-stall";
pub const GATE_UNJUDGED: &str = "gate-unjudged";
pub const SOP_LINT: &str = "sop-lint";
pub use crate::intake::UNIT_DETECTOR;

pub fn by(detector: &str) -> Option<spira_store::incident::Clear> {
    Some(spira_store::incident::Clear::By(detector.into()))
}

pub fn no_clear() -> Option<spira_store::incident::Clear> {
    Some(spira_store::incident::Clear::NoClear)
}
