//! The per-unit verdict of the failed-unit alarm.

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
