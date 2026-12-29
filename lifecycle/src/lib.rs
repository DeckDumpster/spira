//! lifecycle — the pure transition machines (bead, delivery, batch, ask) and the event
//! log fold that replays them. Every function here is pure: no I/O, no clock, no git.
//! A caller that needs the current time or a git fact computes it and passes it in as
//! evidence on the event; nothing in this crate ever reaches out for one.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod ask;
pub mod attempt;
pub mod batch;
pub mod bead;
pub mod certify_answer;
pub mod delivery;
pub mod duty;
pub mod mending;
pub mod provenance;
pub mod reason;
pub mod replay;

/// The row-version a compare-and-swap checks. Every applied transition increments it by
/// exactly one; a refused one leaves it untouched.
pub type Version = u64;

/// Why a machine refused an event. A refusal is not an error: the producer acted on a
/// stale or mistaken view, and the row is returned unchanged (`law-a-refusal-names-its-exit`
/// applies to callers of this crate, not to the crate itself, but the same discipline holds:
/// every refusal names the check that failed).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Refusal {
    /// The event's `expect` did not match the row's current state.
    ExpectMismatch { expected: String, actual: String },
    /// The event's `version` did not match the row's current version.
    StaleVersion { given: Version, current: Version },
    /// No transition exists for this (state, event) pair.
    IllegalTransition { state: String, event: String },
    /// A pass boundary (`SuitesStarted`, `Failed`) for pass `pass`, which already has its
    /// verdict: the row is untouched and the caller treats the event as done, not as a fault.
    LateBoundary {
        state: String,
        event: String,
        pass: u32,
    },
    /// The event's evidence names a tip other than the row's tip.
    TipMismatch { event_tip: String, row_tip: String },
    /// The row is in a terminal state; terminal states have no outgoing transitions.
    Terminal { state: String },
    /// A `claim`'s proposed `stack_depth` exceeds `stack_max_depth` (design stacked-
    /// dependents-2026-09-28 §1: "the meter and the cap").
    DepthExceeded { depth: u32, max: u32 },
    /// `submit` while the row's `stack` names a prerequisite tip that is no longer current, or
    /// a `claim` whose proposed `stack` does.
    StackStale { prereqs: Vec<String> },
    /// A `StackOn` naming a prerequisite a branch cannot stack on: not waiting at a tip, or in
    /// another repository. `why` says which.
    StackTarget { prereq: String, why: String },
    /// The row holds an `ask`: an escalation gate closes only through a `reply` carrying the
    /// reply's message id (`law-a-gate-closes-on-the-reply`), never on marker text alone.
    /// `exit` names the event that does lift it.
    AwaitingReply { event: String, exit: String },
    /// A change or close of a duty owed to the operator, handed none of his words.
    HisWordsNeeded,
    /// A member's removal while a queue round's pass is running: the pass will report and
    /// attribution ejects its red members. `exit` names the moves that do the job now.
    PassRunning { state: String, exit: String },
    /// A holder-only event (`renew`) sent by an actor that does not hold the row: a reaped
    /// dwarf's late renewal must never extend the lease its successor now holds.
    NotHolder {
        actor: String,
        holder: Option<String>,
    },
    /// A `manual` hold with no reason, a bare bead id (that is a dependency edge), or a
    /// snooze (that is a `wait` hold). `exit` names the mechanism that does the job.
    ManualHoldReason { reason: String, exit: String },
    /// `submit` at the tip a round already ejected as red for this bead: the same tree is
    /// red again, so only a changed tip can be submitted.
    EjectedRedTip { tip: String },
    /// A gate red from a run that started no later than the withdrawal, at `at`, of a red at
    /// `tip`: the old verdict, not a new one. Only a new gate run may record a red there.
    RedWithdrawn { tip: String, at: i64 },
    /// `submit` of a tip that is not a full 40-hex object name: a certification is a claim
    /// about one exact commit, and a short or symbolic name cannot be compared to a gate verdict.
    MalformedTip { tip: String },
    /// `claim` of a REWORK row after a red gate verdict, proposing the very stack the red
    /// work was built on: only a moved prerequisite tip can change the outcome.
    StackUnchanged { prereqs: Vec<String> },
    /// A `resubmit` of a REWORK row that carries no manual hold: only a bead somebody holds
    /// by hand is re-tipped past the gate.
    NotManuallyHeld,
    /// A `resubmit` is a break-glass move past the gate: it names who did it, why the normal
    /// path was bypassed, and the checks run on the very tip it admits. `missing` names the field.
    BreakGlassIncomplete { missing: String },
    /// `unlanded` of a LANDED row whose landing carried a change of its own, or whose reason
    /// is not a content proof. `exit` names the revert that does the job.
    LandingStands { why: String, exit: String },
    /// An undirected `claim` while a directed claim is being prepared; `spira-lc takeover-end`
    /// lifts it when the directed claim is abandoned.
    TakenOver { by: String },
    /// A mender's outcome arrived at or after the MENDING row's deadline; the machine's own
    /// `Expire` is the only transition left.
    DeadlinePassed { deadline: i64, at: i64 },
    /// A mended tip the machine will not take: a check missing, or an escalation with no ask.
    MendRefused { reasons: Vec<String> },
    /// A bead already mended `mends` times; a further failure returns it with one ask.
    MendCap { bead: String, mends: usize },
    /// A mend built on a tip that is not the branch's current one: the second writer on a
    /// branch rebases onto the first's commit, or returns.
    StaleTip {
        bead: String,
        current: String,
        given: String,
    },
}

/// The result of applying one event to one row. `row` is the new row when `applied` is
/// true, and the untouched input row when it is false — a refusal never mutates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome<Row> {
    pub applied: bool,
    pub row: Row,
    pub refusal: Option<Refusal>,
}

impl<Row> Outcome<Row> {
    pub fn applied(row: Row) -> Self {
        Outcome {
            applied: true,
            row,
            refusal: None,
        }
    }

    pub fn refuse(row: Row, refusal: Refusal) -> Self {
        Outcome {
            applied: false,
            row,
            refusal: Some(refusal),
        }
    }
}
