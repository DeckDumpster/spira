//! The detectors that end their own events, as a `clear:` label and an alarm row name them.

pub const LANDING_STALL: &str = "landing-stall";
pub const GATE_UNJUDGED: &str = "gate-unjudged";
pub const SOP_LINT: &str = "sop-lint";
pub use crate::intake::UNIT_DETECTOR;

use spira_store::lifecycle_row::close_on;

use crate::decide::{BeadStatus, Scope};
use crate::real::RealBd;

pub fn by(detector: &str) -> Option<spira_store::incident::Clear> {
    Some(spira_store::incident::Clear::By(detector.into()))
}

pub fn no_clear() -> Option<spira_store::incident::Clear> {
    Some(spira_store::incident::Clear::NoClear)
}

/// Closes the items filed under `reference` that nobody holds or has built on, with `evidence`,
/// whose first line names the outcome. Answers the ids closed.
pub fn close_unheld(bd: &RealBd, reference: &str, evidence: &str) -> Result<Vec<String>, String> {
    let rows = bd.list_beads(Scope::Unfinished, None, None, Some(reference))?;
    let mut closed = vec![];
    for (row, _) in rows
        .into_iter()
        .filter(|(r, _)| r.status == BeadStatus::Open)
    {
        bd.with_client(|c| {
            close_on(c, &row.id, evidence, "incident", &["--cleared"]).map_err(String::from)
        })
        .map_err(|e| format!("close {}: {e}", row.id))?;
        closed.push(row.id);
    }
    Ok(closed)
}
