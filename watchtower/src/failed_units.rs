//! Failed spira-* and shared systemd units (sp-niqjl). The Units port gives the CURRENT list; the caller persists the pass each unit was FIRST seen failing,
//! because a unit crash-looping every 30s re-enters `activating` then `failed` on every
//! restart and systemd's own timestamps never age past one restart interval. One escalation
//! per failure, not per pass — a unit carried with its escalated flag set does not re-file; a
//! unit that recovers (absent from the current list) is dropped, so a later, unrelated failure
//! of the same unit starts its own clock.

use runtime::units::{UnitHandle, UnitState, Units};

/// Units no instance owns, so `spira-*` never matches them.
pub const SHARED_UNITS: &[&str] = &[
    "cockpit-ensure.service",
    "concierge.service",
    "dolt-beads.service",
    "dolt-store-gc.service",
    "dolt-tmp-prune.service",
    "lc-serve.service",
    "sccache-dav.service",
];

/// Every failed unit of the manager's scope, transient ones included, and the shared ones. `None` means the manager could
/// not be asked, rendered `?`, never an empty (all-clear) list. A unit whose file is gone is
/// `Absent`, not failed.
pub fn gather(units: &dyn Units) -> Option<Vec<String>> {
    Some(
        gather_runs(units)?
            .into_iter()
            .map(|(name, _)| name)
            .collect(),
    )
}

/// `gather`, each failed unit with the `InvocationID` of the run that failed ("" if systemd gave none).
pub fn gather_runs(units: &dyn Units) -> Option<Vec<(String, String)>> {
    let names = gather_names(units)?;
    Some(
        names
            .into_iter()
            .map(|n| {
                let inv = units
                    .detail(&UnitHandle::named(&n))
                    .ok()
                    .and_then(|d| d.invocation_id)
                    .unwrap_or_default();
                (n, inv)
            })
            .collect(),
    )
}

fn gather_names(units: &dyn Units) -> Option<Vec<String>> {
    let mut failed: Vec<String> = units
        .list("*")
        .ok()?
        .into_iter()
        .filter(|d| d.state == UnitState::Failed)
        .map(|d| d.name)
        .collect();
    for name in SHARED_UNITS {
        if !failed.iter().any(|f| f == name)
            && units.facts(&UnitHandle::named(name)).ok()?.state == UnitState::Failed
        {
            failed.push((*name).to_string());
        }
    }
    Some(crate::ctrl_gate::without_suspended(failed))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateRow {
    pub unit: String,
    pub first_seen: i64,
    pub escalated: bool,
    pub invocation: String,
}

/// The pure per-unit decision: given what the caller carried for this unit (or none, a
/// first sighting), what its new row should be and whether this pass must escalate. The age
/// is of one failed invocation: a row of another invocation starts over.
pub fn decide(
    now: i64,
    unit: &str,
    invocation: &str,
    prev: Option<&StateRow>,
    warn_mins: i64,
) -> (StateRow, bool) {
    let (first_seen, escalated) = match prev {
        Some(r) if r.invocation == invocation => (r.first_seen, r.escalated),
        _ => (now, false),
    };
    let age_mins = (now - first_seen) / 60;
    let should_escalate = !escalated && age_mins >= warn_mins;
    let new_escalated = escalated || should_escalate;
    (
        StateRow {
            unit: unit.to_string(),
            first_seen,
            escalated: new_escalated,
            invocation: invocation.to_string(),
        },
        should_escalate,
    )
}
