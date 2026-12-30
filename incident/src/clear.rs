//! The detectors that end their own events, as a `clear:` label and an alarm row name them.

pub const LANDING_STALL: &str = "landing-stall";
pub const GATE_UNJUDGED: &str = "gate-unjudged";
pub const SOP_LINT: &str = "sop-lint";
pub use crate::intake::UNIT_DETECTOR;

use crate::decide::{BeadStatus, Scope};
use crate::ports::Bd;

pub fn by(detector: &str) -> Option<spira_store::incident::Clear> {
    Some(spira_store::incident::Clear::By(detector.into()))
}

pub fn no_clear() -> Option<spira_store::incident::Clear> {
    Some(spira_store::incident::Clear::NoClear)
}

/// What [`close_unheld`] closed, and what it left because a session holds it.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Closed {
    pub closed: Vec<String>,
    pub held: Vec<String>,
}

/// Closes the items filed under `reference` that nobody holds or has built on, with `evidence`,
/// whose first line names the outcome.
pub fn close_unheld(
    bd: &dyn Bd,
    db: &str,
    reference: &str,
    evidence: &str,
) -> Result<Closed, String> {
    let rows = bd.list(db, Scope::Unfinished, None, None, Some(reference))?;
    let mut out = Closed::default();
    for row in rows
        .into_iter()
        .filter(|r| r.external_ref.as_deref() == Some(reference))
    {
        match row.status {
            BeadStatus::Open => {
                bd.close(db, &row.id, evidence)
                    .map_err(|e| format!("close {}: {e}", row.id))?;
                out.closed.push(row.id);
            }
            BeadStatus::InProgress => out.held.push(row.id),
            _ => {}
        }
    }
    Ok(out)
}
