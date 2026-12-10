//! Standing conditions as the sentinel's condition deciders ask for them: one is raised unless an
//! unfinished bead already holds its reference, and one that stopped standing has its alarm ended
//! and the beads that held it closed.

use crate::incident::{self, Finding};
use std::path::Path;

fn clear_alarm(run: &Path, reference: &str) -> bool {
    incident::clear_ended(run, |r| r == reference)
}

/// Ids of the unfinished beads holding `reference`; Err is the store's own text when it did
/// not answer. The store names which beads carry the reference (content); whether each is
/// unfinished is its lifecycle row's (incident beads are work beads).
pub(crate) fn open_beads_on(
    lc: &spira_store::lc_call::LcClient,
    reference: &str,
) -> Result<Vec<String>, String> {
    let ids = crate::lc::by_ref(lc, reference).map_err(|e| e.to_string())?;
    unfinished(lc, ids)
}

/// The ids whose lifecycle row still owes builder work (READY, WORKING, REWORK). A bead the
/// machine has no row for is not live work (it can never be claimed; CHECK-ROWLESS reports
/// it). Err when the machine did not answer: a control that cannot check must not read as
/// "nothing holds it".
pub(crate) fn unfinished(
    lc: &spira_store::lc_call::LcClient,
    ids: Vec<String>,
) -> Result<Vec<String>, String> {
    let rows = spira_store::lc_state::list_ids_on(lc, &ids)?;
    Ok(ids
        .into_iter()
        .filter(|id| rows.iter().any(|r| &r.bead_id == id && !r.past_builder()))
        .collect())
}

/// How a condition's raise ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Raised {
    /// The intake took it as new.
    Noted,
    /// The intake already held it within its reminder interval.
    Deduped,
    /// An unfinished bead already holds its reference: nothing was raised.
    Held,
}

/// Raises the condition `f` names unless an unfinished bead holds its reference. `Err` when the
/// store could not say, or the intake did not take it.
pub fn raise(lc: &spira_store::lc_call::LcClient, f: &Finding) -> Result<Raised, String> {
    let reference = f.reference.clone().unwrap_or_default();
    let open = open_beads_on(lc, &reference)
        .map_err(|e| format!("{reference} stands but could not be checked: {e}"))?;
    if !open.is_empty() {
        return Ok(Raised::Held);
    }
    match incident::alarm_outcome(f) {
        incident::AlarmOutcome::Noted => Ok(Raised::Noted),
        incident::AlarmOutcome::Deduped => Ok(Raised::Deduped),
        incident::AlarmOutcome::Failed => Err(format!("{reference} was not raised")),
    }
}

/// Ends the alarm a cleared condition raised, if the intake holds one, and closes every
/// unfinished bead holding its reference. `Err` names what is left for the next try.
pub fn clear(
    run: &Path,
    lc: &spira_store::lc_call::LcClient,
    lc_bin: &str,
    reference: &str,
) -> Result<(), String> {
    let cleared = clear_alarm(run, reference);
    let ids = open_beads_on(lc, reference)
        .map_err(|e| format!("{reference} cleared but could not be checked: {e}"))?;
    let why =
        format!("The condition {reference} no longer holds; watchtower resolved this incident.");
    let unclosed: Vec<&String> = ids
        .iter()
        .filter(|id| {
            spira_store::lifecycle_row::close_with(
                lc_bin,
                id,
                &format!("OUTCOME: delivered\n{why}\n"),
                "watchtower",
                None,
            )
            .is_err()
        })
        .collect();
    match (cleared, unclosed.is_empty()) {
        (true, true) => Ok(()),
        (false, _) => Err(format!("{reference}: the held alarm was not cleared")),
        (true, false) => Err(format!("{reference}: {unclosed:?} were not closed")),
    }
}
