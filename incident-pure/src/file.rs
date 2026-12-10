//! Which unfiled incident rows a filing pass takes, from what each row says of itself.

/// What an unfiled row waits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase<'a> {
    Pending,
    /// A claim is held until `claim_until`; none held is a lapsed claim.
    Filing {
        claim_until: Option<i64>,
    },
    /// Refused under `lanes`.
    Refused {
        lanes: Option<&'a str>,
    },
    /// Unread until `retry_at`; none is due now.
    Unread {
        retry_at: Option<i64>,
    },
}

/// Whether a pass files a row at `now`: a pending one; a filing one whose claim lapsed; a refused
/// one whose repository admits other lanes than it was refused under; an unread one whose retry
/// time has come.
pub fn eligible(phase: Phase<'_>, lanes_now: Option<&str>, now: i64) -> bool {
    match phase {
        Phase::Pending => true,
        Phase::Filing { claim_until } => claim_until.is_none_or(|until| until <= now),
        Phase::Refused { lanes } => lanes != lanes_now,
        Phase::Unread { retry_at } => retry_at.is_none_or(|t| t <= now),
    }
}

/// The time the row's cause moves with the clock, if it does.
pub fn due(phase: Phase<'_>) -> Option<i64> {
    match phase {
        Phase::Unread { retry_at } => retry_at,
        Phase::Filing { claim_until } => claim_until,
        Phase::Pending | Phase::Refused { .. } => None,
    }
}
