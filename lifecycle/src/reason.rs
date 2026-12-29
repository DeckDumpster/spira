//! Typed reasons for the bead machine's `returned`, `gate_red`, `hold` and `drop` events
//! (design reconciler-time-series-2026-09-27 §2a, row 2b under sp-pswer). The reconciler's
//! rework-by-cause query aggregates these, and it must not invent its own list — so the
//! machine's own reasons are closed enums here, not free text.
//!
//! Each is a plain, data-less enum like [`crate::bead::HoldKind`]: a category the machine
//! already knows, never a place for a caller's own prose. `serde`'s default enum
//! representation refuses an unrecognized variant name at deserialization — the boundary
//! where a caller's raw string becomes evidence, not a new field to check inside `apply`.

/// Why a delivery machine returned a bead to REWORK — the same reason a `bead::Returned`
/// event carries, since a delivery exit's reason is exactly what the bead machine sees
/// (design: "returned(reason) -> REWORK. The failure is the bead's own.").
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReturnedReason {
    /// pr mode: the PR was closed without merging.
    PrClosedUnmerged,
    /// pr mode: a reviewer requested changes.
    PrChangesRequested,
    /// push mode: the push was rejected by a moved base.
    PushRejected,
    /// queue mode: the batch settled red and this member was ejected.
    BatchEjected,
    /// queue mode: as `BatchEjected`, and the member's own tip is what a round judged red.
    BatchEjectedRed,
    /// queue mode: the member did not merge into the round being cut.
    BatchConflict,
    /// queue mode: this member was not itself red, but was stacked (design stacked-
    /// dependents-2026-09-28 §1) on a prerequisite that was ejected from the same round —
    /// the cascade §3 describes: "the batch machine's SETTLED emits returned for the
    /// ejected prerequisite and returned(base_withdrawn) for its dependents." Distinct from
    /// `BatchEjected` so the reconciler's rework-by-cause query can tell collateral rework
    /// apart from the rework the red itself caused.
    BaseWithdrawn,
}

impl ReturnedReason {
    pub fn as_str(self) -> &'static str {
        match self {
            ReturnedReason::PrClosedUnmerged => "pr-closed-unmerged",
            ReturnedReason::PrChangesRequested => "pr-changes-requested",
            ReturnedReason::PushRejected => "push-rejected",
            ReturnedReason::BatchEjected => "batch-ejected",
            ReturnedReason::BatchEjectedRed => "batch-ejected-red",
            ReturnedReason::BatchConflict => "batch-conflict",
            ReturnedReason::BaseWithdrawn => "base-withdrawn",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        Some(match s {
            "pr-closed-unmerged" => ReturnedReason::PrClosedUnmerged,
            "pr-changes-requested" => ReturnedReason::PrChangesRequested,
            "push-rejected" => ReturnedReason::PushRejected,
            "batch-ejected" => ReturnedReason::BatchEjected,
            "batch-ejected-red" => ReturnedReason::BatchEjectedRed,
            "batch-conflict" => ReturnedReason::BatchConflict,
            "base-withdrawn" => ReturnedReason::BaseWithdrawn,
            _ => return None,
        })
    }
}

/// Why the certifier's verdict was red. The producer table (design §3.2) names `landing.sh,
/// gate-run` — the categories below are the verdict tokens those emit today (`branch-red`,
/// `syntax`, `beads-data`/`foreign-harness`, plus the confinement/rebase/timeout classes),
/// not a set invented for this crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GateRedReason {
    /// A suite the gate ran came back red.
    SuitesFailed,
    /// `bash -n` (or an equivalent syntax check) failed.
    Syntax,
    /// A guard refused the branch outright (e.g. beads data in the harness tree, a foreign
    /// harness reference) — the branch never reached its suites.
    PolicyViolation,
    /// The branch does not rebase cleanly onto the current base.
    NoRebase,
    /// The gate ran longer than its budget and was killed.
    Timeout,
    /// A sandbox/confinement violation during the run.
    Confine,
    /// The branch cites a bead id that does not exist; no suite ran.
    PhantomBeadId,
    /// The testenv image the item waits on failed to build; no suite ran.
    ImageBuild,
}

impl GateRedReason {
    pub fn as_str(self) -> &'static str {
        match self {
            GateRedReason::SuitesFailed => "suites-failed",
            GateRedReason::Syntax => "syntax",
            GateRedReason::PolicyViolation => "policy-violation",
            GateRedReason::NoRebase => "no-rebase",
            GateRedReason::Timeout => "timeout",
            GateRedReason::Confine => "confine",
            GateRedReason::PhantomBeadId => "phantom-bead-id",
            GateRedReason::ImageBuild => "image-build",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        Some(match s {
            "suites-failed" => GateRedReason::SuitesFailed,
            "syntax" => GateRedReason::Syntax,
            "policy-violation" => GateRedReason::PolicyViolation,
            "no-rebase" => GateRedReason::NoRebase,
            "timeout" => GateRedReason::Timeout,
            "confine" => GateRedReason::Confine,
            "phantom-bead-id" => GateRedReason::PhantomBeadId,
            "image-build" => GateRedReason::ImageBuild,
            _ => return None,
        })
    }
}

/// Why a bead was dropped. The producer table (design §3.2) names "sweep, operator" —
/// the sweep's own vocabulary (`closed-no-branch`) is the mechanical case, and
/// `unwanted` is the policy call the sweep refuses to make and escalates instead
/// (law-escalate-decisions-not-problems), so it can only ever arrive here as the operator's
/// own event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DropReason {
    /// Closed with no branch ever committed — nothing to rework.
    ClosedNoBranch,
    /// The operator decided the bead should not be done.
    Unwanted,
    /// The detector that filed the bead saw its condition end.
    Cleared,
}

impl DropReason {
    pub fn as_str(self) -> &'static str {
        match self {
            DropReason::ClosedNoBranch => "closed-no-branch",
            DropReason::Unwanted => "unwanted",
            DropReason::Cleared => "cleared",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        Some(match s {
            "closed-no-branch" => DropReason::ClosedNoBranch,
            "unwanted" => DropReason::Unwanted,
            "cleared" => DropReason::Cleared,
            _ => return None,
        })
    }
}

/// Why a hold was placed. One per [`crate::bead::HoldKind`] the design names a producer for
/// (design §3.2: "CHECK 4, semantic layer `work blocked`, CHECK 3b, operator"); the literal
/// question or blocker id a producer knows is carried alongside the event by its own caller
/// (e.g. the mail sent to the operator), never inside this field — the same split as
/// `gate_red`'s `tip` (identifying data) versus its `reason` (category).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HoldCause {
    /// CHECK 4: the bead has failed enough attempts to stop retrying it.
    AttemptsExhausted,
    /// semantic layer `work blocked`: a dwarf asked the operator a question.
    OperatorQuestion,
    /// CHECK 3b: blocked on a dependency that has not landed.
    UnlandedBlocker,
    /// a session ended without moving the branch: the timed snooze before the bead is
    /// offered again, with no blocking edge behind it.
    NoProgressBackoff,
    /// a dwarf's own request that the bead be superseded, pending confirmation.
    SupersedeRequest,
    /// a manual hold from before holds named a purpose; judged as `Verification`.
    ManualHold,
    /// a manual hold that waits for other work and vouches for nothing.
    Sequencing,
    /// a manual hold that vouches for the row's tip.
    Verification,
    /// a registered attempt owes a completed result under the claim.
    ResultOwed,
}

impl HoldCause {
    pub fn as_str(self) -> &'static str {
        match self {
            HoldCause::AttemptsExhausted => "attempts-exhausted",
            HoldCause::OperatorQuestion => "operator-question",
            HoldCause::UnlandedBlocker => "unlanded-blocker",
            HoldCause::NoProgressBackoff => "no-progress-backoff",
            HoldCause::SupersedeRequest => "supersede-request",
            HoldCause::ManualHold => "manual-hold",
            HoldCause::Sequencing => "sequencing",
            HoldCause::Verification => "verification",
            HoldCause::ResultOwed => "result-owed",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        Some(match s {
            "attempts-exhausted" => HoldCause::AttemptsExhausted,
            "operator-question" => HoldCause::OperatorQuestion,
            "unlanded-blocker" => HoldCause::UnlandedBlocker,
            "no-progress-backoff" => HoldCause::NoProgressBackoff,
            "supersede-request" => HoldCause::SupersedeRequest,
            "manual-hold" => HoldCause::ManualHold,
            "sequencing" => HoldCause::Sequencing,
            "verification" => HoldCause::Verification,
            "result-owed" => HoldCause::ResultOwed,
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_RETURNED: [ReturnedReason; 7] = [
        ReturnedReason::PrClosedUnmerged,
        ReturnedReason::PrChangesRequested,
        ReturnedReason::PushRejected,
        ReturnedReason::BatchEjected,
        ReturnedReason::BatchEjectedRed,
        ReturnedReason::BatchConflict,
        ReturnedReason::BaseWithdrawn,
    ];
    const ALL_GATE_RED: [GateRedReason; 6] = [
        GateRedReason::SuitesFailed,
        GateRedReason::Syntax,
        GateRedReason::PolicyViolation,
        GateRedReason::NoRebase,
        GateRedReason::Timeout,
        GateRedReason::Confine,
    ];
    const ALL_DROP: [DropReason; 3] = [
        DropReason::ClosedNoBranch,
        DropReason::Unwanted,
        DropReason::Cleared,
    ];
    const ALL_HOLD_CAUSE: [HoldCause; 9] = [
        HoldCause::AttemptsExhausted,
        HoldCause::OperatorQuestion,
        HoldCause::UnlandedBlocker,
        HoldCause::NoProgressBackoff,
        HoldCause::SupersedeRequest,
        HoldCause::ManualHold,
        HoldCause::Sequencing,
        HoldCause::Verification,
        HoldCause::ResultOwed,
    ];

    #[test_id(ttr5vtl)]
    #[test]
    fn every_returned_reason_round_trips_through_its_own_string() {
        for r in ALL_RETURNED {
            assert_eq!(ReturnedReason::from_str(r.as_str()), Some(r));
        }
    }

    #[test_id(tezn43c)]
    #[test]
    fn every_gate_red_reason_round_trips_through_its_own_string() {
        for r in ALL_GATE_RED {
            assert_eq!(GateRedReason::from_str(r.as_str()), Some(r));
        }
    }

    #[test_id(tvbmfvy)]
    #[test]
    fn the_image_build_gate_red_reason_is_named_and_serialises_by_that_name() {
        assert_eq!(GateRedReason::ImageBuild.as_str(), "image-build");
        let json = serde_json::to_string(&GateRedReason::ImageBuild).unwrap();
        assert_eq!(json, "\"image-build\"");
        assert_eq!(
            serde_json::from_str::<GateRedReason>(&json).unwrap(),
            GateRedReason::ImageBuild
        );
    }

    #[test_id(tvc89nz)]
    #[test]
    fn every_drop_reason_round_trips_through_its_own_string() {
        for r in ALL_DROP {
            assert_eq!(DropReason::from_str(r.as_str()), Some(r));
        }
    }

    #[test_id(ti0r68x)]
    #[test]
    fn every_hold_cause_round_trips_through_its_own_string() {
        for r in ALL_HOLD_CAUSE {
            assert_eq!(HoldCause::from_str(r.as_str()), Some(r));
        }
    }

    #[test_id(talojhm)]
    #[test]
    fn a_merge_conflict_return_is_named_and_serialises_by_that_name() {
        assert_eq!(ReturnedReason::BatchConflict.as_str(), "batch-conflict");
        assert_eq!(
            ReturnedReason::from_str("batch-conflict"),
            Some(ReturnedReason::BatchConflict)
        );
        assert_eq!(
            serde_json::to_string(&ReturnedReason::BatchConflict).unwrap(),
            "\"batch-conflict\""
        );
    }

    #[test_id(tkqk32v)]
    #[test]
    fn an_unrecognized_returned_reason_is_refused_by_from_str() {
        assert_eq!(ReturnedReason::from_str("flaky"), None);
    }

    #[test_id(tiak3wh)]
    #[test]
    fn an_unrecognized_reason_is_refused_as_evidence_at_deserialization() {
        // The boundary a producer's raw string crosses to become an event's evidence
        // (see spira-lc's `event bead ... --kind <json>`, which already treats a parse
        // error as "cannot tell", i.e. refused). A tag this crate's enum does not name
        // must fail here, not silently become a new, uncounted reason.
        let bogus = r#"{"GateRed":{"tip":"t1","reason":"flaky"}}"#;
        let parsed: Result<crate::bead::BeadEventKind, _> = serde_json::from_str(bogus);
        assert!(
            parsed.is_err(),
            "an unrecognized gate_red reason must be refused, not accepted as {parsed:?}"
        );

        let known = r#"{"GateRed":{"tip":"t1","reason":"suites-failed"}}"#;
        let parsed: crate::bead::BeadEventKind =
            serde_json::from_str(known).expect("a known reason must still parse");
        assert_eq!(
            parsed,
            crate::bead::BeadEventKind::GateRed {
                tip: "t1".into(),
                reason: GateRedReason::SuitesFailed,
                step: None,
                message: None,
                deny: None,
                run_started: None,
            }
        );
    }
}
