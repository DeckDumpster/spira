//! The kinds of fact the control store accepts: spira-lc refuses by this list, and so does any
//! stand-in for the store.

use crate::{ejection, escalation, send_back};

pub const CHECK_WAIVED_DISABLED: &str = "check-waived-disabled";

/// Closed: a kind outside this list is refused, so a typo cannot start a new history.
pub const KINDS: &[&str] = &[
    "claimed",
    "requeued",
    "reopen",
    "reclaimed",
    "poison.cleared",
    "recurred",
    "lapsed",
    "session",
    "checkpointed",
    "fast-tier-red",
    ejection::KIND,
    send_back::KIND,
    ejection::LOGS_KIND,
    "blind-rework",
    escalation::REJECTION,
    escalation::ESCALATED,
    "no-progress",
    "gate-start",
    "build-dir",
    "suite-dropped",
    "__doctor_probe__",
    CHECK_WAIVED_DISABLED,
];

/// Kinds whose cause is kept long: a multi-line digest, or a waiver's list of its evidence.
pub const LONG_KINDS: &[&str] = &["fast-tier-red", ejection::KIND, send_back::KIND, escalation::REJECTION, CHECK_WAIVED_DISABLED];

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tz0o3pu)]
    #[test]
    fn no_kind_is_listed_twice_and_every_long_kind_is_an_accepted_one() {
        let unique: std::collections::BTreeSet<&str> = KINDS.iter().copied().collect();
        assert_eq!(unique.len(), KINDS.len(), "{KINDS:?}");
        let unlisted: Vec<&&str> = LONG_KINDS.iter().filter(|k| !KINDS.contains(k)).collect();
        assert!(unlisted.is_empty(), "{unlisted:?}");
    }
}
