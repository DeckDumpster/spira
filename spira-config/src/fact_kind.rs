//! The kinds of fact the control store accepts: spira-lc refuses by this list, so does any
//! stand-in for the store, and a writer names one of these constants.

use std::fmt;

/// A kind the store accepts. The field is private, so a kind outside [`ALL`] cannot be built.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FactKind(&'static str);

/// Closed: a kind outside this list is refused, so a typo cannot start a new history.
macro_rules! kinds {
    ($($name:ident = $text:literal,)*) => {
        $(pub const $name: FactKind = FactKind($text);)*
        pub const ALL: &[FactKind] = &[$($name),*];
    };
}

kinds! {
    CLAIMED = "claimed",
    REQUEUED = "requeued",
    REOPEN = "reopen",
    RECLAIMED = "reclaimed",
    POISON_CLEARED = "poison.cleared",
    RECURRED = "recurred",
    LAPSED = "lapsed",
    SESSION = "session",
    CHECKPOINTED = "checkpointed",
    FAST_TIER_RED = "fast-tier-red",
    EJECT_FAILURE = "eject-failure",
    SEND_BACK = "send-back",
    SEND_BACK_LOGS = "send-back-logs",
    BLIND_REWORK = "blind-rework",
    REJECTION = "rejection",
    ESCALATED = "escalated",
    NO_PROGRESS = "no-progress",
    GATE_START = "gate-start",
    BUILD_DIR = "build-dir",
    SUITE_DROPPED = "suite-dropped",
    DOCTOR_PROBE = "__doctor_probe__",
    CHECK_WAIVED_DISABLED = "check-waived-disabled",
    REVIEW_SEEN = "review-seen",
    STEWARD_DRAFT_RETURN = "steward-draft-return",
    STEWARD_DEPARTURE = "steward-departure",
    STEWARD_DEPARTURE_ENTRY = "steward-departure-entry",
    STEWARD_VERDICT = "steward-verdict",
    STEWARD_PASS = "steward-pass",
    STEWARD_WANTED = "steward-wanted",
    STEWARD_SKIPPED = "steward-skipped",
    STEWARD_LANDED = "steward-landed",
    STEWARD_OVERRULE = "steward-overrule",
    STEWARD_AMENDMENT = "steward-amendment",
}

impl FactKind {
    pub const fn as_str(self) -> &'static str {
        self.0
    }

    pub fn parse(text: &str) -> Option<FactKind> {
        ALL.iter().copied().find(|k| k.0 == text)
    }

    /// Whether the cause is kept long: a multi-line digest, or a waiver's list of its evidence.
    pub fn is_long(self) -> bool {
        matches!(
            self,
            FAST_TIER_RED
                | EJECT_FAILURE
                | SEND_BACK
                | REJECTION
                | CHECK_WAIVED_DISABLED
                | STEWARD_VERDICT
                | STEWARD_OVERRULE
        )
    }
}

impl fmt::Display for FactKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

/// The accepted kinds as a refusal names them.
pub fn accepted() -> String {
    ALL.iter().map(|k| k.0).collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(telnw8l)]
    #[test]
    fn no_kind_name_is_listed_twice() {
        let unique: std::collections::BTreeSet<&str> = ALL.iter().map(|k| k.as_str()).collect();
        assert_eq!(unique.len(), ALL.len(), "{ALL:?}");
    }

    #[test_id(t32225e)]
    #[test]
    fn every_accepted_kind_parses_back_from_its_own_name() {
        assert!(!ALL.is_empty());
        for &k in ALL {
            assert_eq!(FactKind::parse(k.as_str()), Some(k));
            assert_eq!(k.to_string(), k.as_str());
        }
    }

    #[test_id(tu09mco)]
    #[test]
    fn a_misspelled_kind_does_not_parse() {
        assert_eq!(FactKind::parse("check-waived-disabld"), None);
    }

    #[test_id(tjtvm32)]
    #[test]
    fn the_long_kinds_are_the_digests_the_disabled_test_waiver_and_the_stewards_records() {
        let long: Vec<&str> = ALL
            .iter()
            .filter(|k| k.is_long())
            .map(|k| k.as_str())
            .collect();
        assert_eq!(
            long,
            [
                "fast-tier-red",
                "eject-failure",
                "send-back",
                "rejection",
                "check-waived-disabled",
                "steward-verdict",
                "steward-overrule"
            ]
        );
    }
}
