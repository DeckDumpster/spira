//! The bead machine (design §3.1.1): mode-independent, one row per work bead. It never
//! knows whether delivery is a batch, a PR or a push — that is the delivery machine's job.

use std::collections::{BTreeMap, BTreeSet};

use crate::reason::{DropReason, GateRedReason, HoldCause, ReturnedReason};
use crate::{Outcome, Refusal, Version};

/// A dependent's stack (design stacked-dependents-2026-09-28 §1): the certified tip of
/// each prerequisite its current work was built on, keyed by prerequisite `bead_id`. Empty
/// for a bead that is not stacked on anything.
pub type Stack = BTreeMap<String, String>;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum BeadState {
    /// A container (an epic): never claimable, never READY; bd's open/closed is its lifecycle.
    Open,
    Ready,
    Working,
    Submitted,
    Certified,
    InDelivery,
    Rework,
    Landed,
    Superseded,
    Dropped,
    Done,
}

impl BeadState {
    /// Terminal states have no outgoing transitions, for every actor, the operator
    /// included (design: "Terminal means terminal").
    pub fn is_terminal(self) -> bool {
        Self::TERMINAL.contains(&self)
    }

    pub const TERMINAL: [BeadState; 4] = [
        BeadState::Landed,
        BeadState::Superseded,
        BeadState::Dropped,
        BeadState::Done,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            BeadState::Open => "OPEN",
            BeadState::Ready => "READY",
            BeadState::Working => "WORKING",
            BeadState::Submitted => "SUBMITTED",
            BeadState::Certified => "CERTIFIED",
            BeadState::InDelivery => "IN_DELIVERY",
            BeadState::Rework => "REWORK",
            BeadState::Landed => "LANDED",
            BeadState::Superseded => "SUPERSEDED",
            BeadState::Dropped => "DROPPED",
            BeadState::Done => "DONE",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        Some(match s {
            "OPEN" => BeadState::Open,
            "READY" => BeadState::Ready,
            "WORKING" => BeadState::Working,
            "SUBMITTED" => BeadState::Submitted,
            "CERTIFIED" => BeadState::Certified,
            "IN_DELIVERY" => BeadState::InDelivery,
            "REWORK" => BeadState::Rework,
            "LANDED" => BeadState::Landed,
            "SUPERSEDED" => BeadState::Superseded,
            "DROPPED" => BeadState::Dropped,
            "DONE" => BeadState::Done,
            _ => return None,
        })
    }
}

/// Where a WORKING bead's dwarf is in its own run. Forward-only: a phase may be recorded only
/// once, and only after every earlier one. `Teardown` is last; leaving WORKING clears it.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum DwarfPhase {
    Claimed,
    Building,
    Session,
    Teardown,
}

impl DwarfPhase {
    pub const ALL: [DwarfPhase; 4] = [
        DwarfPhase::Claimed,
        DwarfPhase::Building,
        DwarfPhase::Session,
        DwarfPhase::Teardown,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            DwarfPhase::Claimed => "claimed",
            DwarfPhase::Building => "building",
            DwarfPhase::Session => "session",
            DwarfPhase::Teardown => "teardown",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == s)
    }
}

/// How a session was cut short, recorded on the WORKING row by whoever cut it. The ranking is
/// the teardown's precedence: a stop by the operator outranks a thrash trip, which outranks a
/// lapsed lease, so a later, weaker word never overwrites a stronger one.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum DispositionStatus {
    Lapsed,
    Thrash,
    /// The session's tool could not sign in: leaving WORKING refunds the session and the claim.
    SignIn,
    /// The claim's stacked base could not be built: no session ran, refunded like a sign-in.
    Unbuilt,
    Slain,
}

impl DispositionStatus {
    pub const ALL: [DispositionStatus; 5] = [
        DispositionStatus::Lapsed,
        DispositionStatus::Thrash,
        DispositionStatus::SignIn,
        DispositionStatus::Unbuilt,
        DispositionStatus::Slain,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            DispositionStatus::Lapsed => "lapsed",
            DispositionStatus::Thrash => "thrash",
            DispositionStatus::SignIn => "signin",
            DispositionStatus::Unbuilt => "unbuilt",
            DispositionStatus::Slain => "slain",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == s)
    }
}

/// Holds are orthogonal to state: they suspend any non-terminal state without losing it
/// (design: "Holds are a dimension, not states").
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum HoldKind {
    Poison,
    Ask,
    Wait,
    #[serde(alias = "Operator")]
    Manual,
    /// A tip of an item that names its issue's images, not yet matched. The machine alone places
    /// and lifts it, from [`LifecycleRow::issue_match`].
    IssueMatch,
    /// A registered attempt owes a completed result under this claim: dead-holder-reclaim leaves the
    /// row alone. Lifted by the attempt's settle, a submit applied, a cancel or any move off WORKING.
    ResultOwed,
}

impl HoldKind {
    pub fn as_str(self) -> &'static str {
        match self {
            HoldKind::Poison => "poison",
            HoldKind::Ask => "ask",
            HoldKind::Wait => "wait",
            HoldKind::Manual => "manual",
            HoldKind::IssueMatch => "issue-match",
            HoldKind::ResultOwed => "result-owed",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        Some(match s {
            "poison" => HoldKind::Poison,
            "ask" => HoldKind::Ask,
            "wait" => HoldKind::Wait,
            "manual" => HoldKind::Manual,
            "issue-match" => HoldKind::IssueMatch,
            "result-owed" => HoldKind::ResultOwed,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LifecycleRow {
    pub bead_id: String,
    pub state: BeadState,
    pub tip: Option<String>,
    pub gate_key: Option<String>,
    pub holder: Option<String>,
    /// The claiming persona (rune), recorded at `claim`; NULL for a row claimed before it was recorded.
    #[serde(default)]
    pub persona: Option<String>,
    pub lease_until: Option<i64>,
    pub holds: BTreeSet<HoldKind>,
    pub reason: Option<String>,
    pub version: Version,
    /// The prerequisite tips this bead's current work was built on, recorded at `claim`.
    /// Empty for an unstacked bead (design §1: "the stack is state the machine holds").
    #[serde(default)]
    pub stack: Stack,
    /// `1 + max(depth of each prerequisite)`, recorded alongside `stack` at `claim`.
    #[serde(default)]
    pub stack_depth: u32,
    /// When the row last entered its current state (the event's `at`); unset when that event carried none.
    #[serde(default)]
    pub since: Option<i64>,
    /// When the last hold on the row was lifted; unset when none was or the event carried no time.
    #[serde(default)]
    pub unheld_at: Option<i64>,
    /// When the row entered SUBMITTED, kept while it stays SUBMITTED, CERTIFIED or IN_DELIVERY.
    #[serde(default)]
    pub waiting_since: Option<i64>,
    /// The one sanctioned way to put a bead ahead of the line; orthogonal to state.
    #[serde(default)]
    pub express: bool,
    /// The holder's place in its run; set only while WORKING (see [`DwarfPhase`]).
    #[serde(default)]
    pub phase: Option<DwarfPhase>,
    /// How the session was cut short, with the cutter's own words in `disposition_note`;
    /// set only while WORKING.
    #[serde(default)]
    pub disposition: Option<DispositionStatus>,
    #[serde(default)]
    pub disposition_note: Option<String>,
    /// The tip a round last ejected as red for this bead; `submit` refuses it.
    #[serde(default)]
    pub ejected_red_tip: Option<String>,
    /// The tip a round's last pass was red at when the round was abandoned with no member ejected;
    /// bars stacking on it, not resubmission.
    #[serde(default)]
    pub round_red_tip: Option<String>,
    /// Which round's pass was red at `round_red_tip`, and on which checks; the cut names it.
    #[serde(default)]
    pub round_red_cause: Option<String>,
    /// The tip the pre-round screen last passed; the batcher cuts only a bead whose current tip is this.
    #[serde(default)]
    pub sifted_tip: Option<String>,
    /// The state the current claim was taken from (READY or REWORK); set only while WORKING.
    /// An un-claim returns the bead there, so rework is never demoted to new work. `None` on
    /// a row claimed before the field existed, which reads as READY.
    #[serde(default)]
    pub claimed_from: Option<BeadState>,
    /// The launch profile this bead's sessions run on, assigned once by the first claim carrying one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<LaunchAssignment>,
    /// Seconds of completed WORKING sessions.
    #[serde(default)]
    pub worked_s: i64,
    /// Entries into WORKING.
    #[serde(default)]
    pub sessions: u32,
    /// Claims made with persona `builder`, directed ones included.
    #[serde(default)]
    pub builder_claims: u32,
    /// How each of the last [`SESSION_ENDS_KEPT`] builder sessions ended, oldest first.
    #[serde(default)]
    pub session_ends: Vec<SessionEnd>,
    /// The newest applied manual `Hold`'s raise; cleared by a manual `Unhold`.
    #[serde(default)]
    pub manual_hold: Option<ManualHold>,
    /// When the standing Ask hold was raised; a re-raise overwrites it, a reply, a withdrawal
    /// or a terminal move clears it.
    #[serde(default)]
    pub ask_since: Option<i64>,
    /// A directed claim is being prepared: undirected claims are refused until it applies,
    /// its owner ends it, or the row leaves the claimable and working states.
    #[serde(default)]
    pub takeover: Option<Takeover>,
    /// The deny list the gate red that sent this row to REWORK at `tip` was judged under. Kept
    /// through a claim and its release; dropped when the row moves anywhere else.
    #[serde(default)]
    pub red_deny: Option<String>,
    /// The candidate a `Rejected` event sent back and the check that judged it red; kept through
    /// a claim and its release, dropped when the row moves anywhere else.
    #[serde(default)]
    pub rejected: Option<Rejection>,
    /// The last red withdrawn by hand; a gate run that started no later cannot record it again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withdrawn: Option<Withdrawal>,
    /// Set while the item names images of its issue: no tip is delivered until `issue-match`
    /// has found no difference at that tip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_match: Option<IssueMatch>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Withdrawal {
    pub tip: String,
    pub at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct IssueMatch {
    /// The newest tip `issue-match` recorded `none` for.
    #[serde(default)]
    pub passed: Option<String>,
}

impl IssueMatch {}

impl LifecycleRow {}

/// What the pre-submit checks said of a rejected candidate: the check's name, its last output
/// line and a reference to the full output.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Rejection {
    pub tip: String,
    pub check: String,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub output_ref: Option<String>,
}

/// Who reserved the row (`by`) and the session that must end the reservation (`owner`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Takeover {
    pub by: String,
    pub owner: String,
}

/// The persona a builder claims with.
pub const BUILDER_PERSONA: &str = "builder";
/// How many [`SessionEnd`]s a row keeps.
pub const SESSION_ENDS_KEPT: usize = 8;

/// How one builder session ended: `left` is the event that took the row out of WORKING, `back`
/// the event that later made it claimable again. Typed fields only, never prose.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SessionEnd {
    pub claim: u32,
    pub left: String,
    pub back: Option<String>,
    pub at: Option<i64>,
}

/// When and why the standing manual hold was raised.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ManualHold {
    pub at: Option<i64>,
    pub cause: HoldCause,
    #[serde(default)]
    pub detail: Option<String>,
}

impl LifecycleRow {
    /// The row a bead starts in when it is filed. Not itself a transition — there is no
    /// prior row to compare-and-swap against.
    pub fn filed(bead_id: impl Into<String>) -> Self {
        LifecycleRow {
            bead_id: bead_id.into(),
            state: BeadState::Ready,
            tip: None,
            gate_key: None,
            holder: None,
            persona: None,
            lease_until: None,
            holds: BTreeSet::new(),
            reason: None,
            version: 0,
            stack: Stack::new(),
            stack_depth: 0,
            since: None,
            unheld_at: None,
            waiting_since: None,
            express: false,
            phase: None,
            disposition: None,
            disposition_note: None,
            ejected_red_tip: None,
            round_red_tip: None,
            round_red_cause: None,
            sifted_tip: None,
            claimed_from: None,
            launch: None,
            worked_s: 0,
            sessions: 0,
            builder_claims: 0,
            session_ends: Vec::new(),
            manual_hold: None,
            ask_since: None,
            withdrawn: None,
            takeover: None,
            red_deny: None,
            rejected: None,
            issue_match: None,
        }
    }
}

/// Recorded in `reason` when a SUBMITTED bead enters delivery, so a requeue returns it to
/// SUBMITTED and never promotes it to CERTIFIED.
pub const FROM_SUBMITTED: &str = "delivered-from-submitted";
/// [`FROM_SUBMITTED`] for a row that carried [`CERTIFIES_NOTHING_MARK`]: a requeue at the same
/// tip restores the mark.
pub const DELIVERED_CERTIFIES_NOTHING: &str = "delivered-certifies-nothing";

fn taken_from_submitted(reason: Option<&str>) -> bool {
    matches!(reason, Some(FROM_SUBMITTED | DELIVERED_CERTIFIES_NOTHING))
}

/// An IN_DELIVERY row that was never certified: a round member taken straight from SUBMITTED,
/// whose tip a red gate withdraws, so nothing may build on it.
pub fn provisional(state: BeadState, reason: Option<&str>) -> bool {
    state == BeadState::InDelivery && taken_from_submitted(reason)
}
/// Recorded in `reason` on a SUBMITTED row whose gate ran nothing for the tests its repository
/// declares: a batch may take it provisionally, and its PR's CI is its check.
pub const CERTIFIES_NOTHING_MARK: &str = "gate-certifies-nothing";

/// A SUBMITTED row the gate could certify nothing about, at its current tip.
pub fn certifies_nothing(state: BeadState, reason: Option<&str>) -> bool {
    state == BeadState::Submitted && reason == Some(CERTIFIES_NOTHING_MARK)
}

/// The mark is about one tip: a move that changes the tip, or a verdict that supersedes it, drops it.
fn retire_certifies_nothing(row: &mut LifecycleRow) {
    if row.reason.as_deref() == Some(CERTIFIES_NOTHING_MARK) {
        row.reason = None;
    }
}

/// Prefix of the reason an IN_DELIVERY row carries once a red gate verdict at its tip arrived.
pub const GATE_RED_MARK: &str = "gate-red: ";

/// The launch profile a bead's sessions run on: its name and what it named when assigned, and
/// the digest of the policy that picked it. Recorded once, at the first claim that carries one.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LaunchAssignment {
    pub profile: String,
    pub executor: String,
    pub agent: String,
    pub model: String,
    pub policy_version: String,
}

/// Who directed the dwarf that made this claim, why, and which dwarf held the bead before.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Direction {
    pub by: String,
    pub reason: String,
    #[serde(default)]
    pub previous_holder: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum BeadEventKind {
    /// `stack`/`stack_depth` are the caller's already-computed proposal (design §1: "stack
    /// recorded at claim, from the certified tips of every open work-bead blocker"); this
    /// machine checks only the depth ceiling it can see from the event alone — whether the
    /// proposed stack itself is still fresh against each prerequisite's live row is a
    /// multi-row check the caller makes before ever proposing a claim (see
    /// `claim_refusal_for_stale_stack`). `stack_max_depth` is the caller's own config read,
    /// carried as evidence exactly like `lease_until`.
    Claim {
        holder: String,
        lease_until: i64,
        #[serde(default)]
        stack: Stack,
        #[serde(default)]
        stack_depth: u32,
        #[serde(default)]
        stack_max_depth: u32,
        #[serde(default)]
        persona: Option<String>,
        #[serde(default)]
        directed: Option<Direction>,
        #[serde(default)]
        account: Option<String>,
        /// Kept on the row only when it has none: the first assignment stands for every later claim.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        launch: Option<Box<LaunchAssignment>>,
    },
    Release,
    HolderDead,
    Submit {
        tip: String,
    },
    /// A WORKING row's candidate `tip` was judged red by the pre-submit check `check`: back to
    /// REWORK, the tip barred, the diagnostics kept on the row as [`LifecycleRow::rejected`].
    Rejected {
        tip: String,
        check: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_ref: Option<String>,
    },
    Done {
        delivers: String,
    },
    GatePass {
        tip: String,
        gate_key: String,
    },
    /// `step` and `message` name where the gate went red (the fence or suite, and its last output
    /// line); absent on a red whose producer saw neither.
    /// `deny` names the deny list the red was judged under; absent on a red no deny list shaped.
    GateRed {
        tip: String,
        reason: GateRedReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        deny: Option<String>,
        /// When the gate run that judged this red started, epoch seconds, 0 when it did not
        /// say; absent on a red no gate run produced.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_started: Option<i64>,
    },
    /// A SUBMITTED row handed back to REWORK by name rather than by a gate verdict. `cause`
    /// becomes the row's reason; `bars_tip` alone says whether the tip may be submitted again.
    Reopened {
        tip: String,
        cause: String,
        bars_tip: bool,
    },
    /// A REWORK row's red tip passed a later gate judged under another deny list: back to
    /// SUBMITTED at that tip, with the red withdrawn. Legal only while the row records `red_deny`.
    Rejudged {
        tip: String,
    },
    /// A REWORK row's red tip was judged red again; the row stays REWORK and records the new
    /// red. `deny` must differ from the recorded one: the same inputs are never judged twice.
    RejudgeRed {
        tip: String,
        reason: GateRedReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        deny: Option<String>,
    },
    GateInfra {
        tip: String,
    },
    /// The gate at `tip` certifies nothing: no verdict on the tree, recorded as
    /// [`CERTIFIES_NOTHING_MARK`]. The state does not move.
    GateNothing {
        tip: String,
    },
    Deliver,
    Delivered {
        merge_sha: String,
        proof: String,
    },
    Returned {
        reason: ReturnedReason,
    },
    Requeued {
        tip: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        red: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cause: Option<String>,
    },
    ContentOnBase {
        proof: String,
    },
    Supersede {
        by: String,
    },
    Drop {
        reason: DropReason,
    },
    /// The condition the item was filed for has ended: READY, REWORK or WORKING goes to DROPPED
    /// with `why` as its reason, so nothing is started on it.
    Retire {
        why: String,
    },
    /// `detail` is the free text a caller already knows (a question, a proposed successor
    /// id) — carried alongside `cause`'s category, never folded into it (design: the same
    /// split as `gate_red`'s `tip` versus its `reason`). It becomes the row's own `reason`
    /// display when given, falling back to the category's own name otherwise.
    Hold {
        kind: HoldKind,
        cause: HoldCause,
        #[serde(default)]
        detail: Option<String>,
    },
    /// Break-glass only for a verification hold (or one from before holds named a purpose)
    /// on a REWORK row whose tip a round ejected red; a sequencing hold lifts bare.
    Unhold {
        kind: HoldKind,
        #[serde(default, skip_serializing_if = "BreakGlass::is_empty")]
        break_glass: BreakGlass,
    },
    /// The operator's answer to an `ask`, carrying the reply's message id. The only event
    /// that lifts the ask hold, and so the only way an escalation gate reaches a close.
    Reply {
        message_id: String,
    },
    /// The ask was withdrawn with no answer. Lifts the ask hold by its own event, never by a reply.
    AskWithdrawn,
    /// The holder's own lease renewal (sp-2jf0a): a WORKING row's `lease_until` advances to
    /// the given deadline. Only the row's current holder (the event's `actor`) may send it,
    /// and only forward — a lease never shrinks. A holder that stops renewing (a dead dwarf)
    /// still expires, and the stale-lease reaper's `HolderDead` clears it as before.
    Renew {
        lease_until: i64,
    },
    /// The holder's move to its next [`DwarfPhase`]. Holder-only like `Renew`, WORKING only,
    /// and strictly forward: a repeat or a step back is refused naming the phase.
    Phase {
        phase: DwarfPhase,
    },
    /// The session was cut short. WORKING only; replaces an earlier disposition only with a
    /// stronger one ([`DispositionStatus`] ranking).
    Disposition {
        status: DispositionStatus,
        #[serde(default)]
        note: String,
    },
    /// Put the bead ahead of the line. Idempotent: a second `Express` applies and changes nothing.
    Express,
    /// Withdraw `Express`. Idempotent likewise.
    Unexpress,
    /// The pre-round screen passed `tip`. Recorded only against a SUBMITTED or CERTIFIED row at
    /// that tip; the state does not move. A rework verdict is a `GateRed`, not this.
    Sifted {
        tip: String,
    },
    /// A SUBMITTED or CERTIFIED row is re-cut onto a prerequisite's tip: records `stack` and
    /// `stack_depth` and the new `tip` in one step. The row returns to SUBMITTED with its
    /// certification and screen verdict dropped, because both were for the old tip. `stack` must name
    /// at least one prerequisite and no bead twice over itself; `stack_depth` is the caller's.
    Restack {
        tip: String,
        stack: Stack,
        stack_depth: u32,
    },
    /// A WORKING row adopts a stack mid-session: `stack` names every prerequisite the branch now
    /// carries (the whole stack, replacing any recorded one) and `stack_depth` is the caller's, as
    /// for `Claim`. Refused above `stack_max_depth`, with an empty stack, or naming the row itself.
    StackOn {
        stack: Stack,
        stack_depth: u32,
        stack_max_depth: u32,
    },
    /// The branch of a WORKING row no longer carries some of its prerequisites: `stack` is what
    /// remains. It only removes: every entry is one the row records, at the same
    /// tip, fewer than it records, and `stack_depth` is 0 exactly when none remain.
    Unstack {
        stack: Stack,
        stack_depth: u32,
    },
    /// The prerequisite `prereq`, whose `tip` this SUBMITTED or CERTIFIED row's stack names, was
    /// withdrawn: the row goes to REWORK with reason `base_withdrawn: <prereq> <tip>`.
    BaseWithdrawn {
        prereq: String,
        tip: String,
    },
    /// A REWORK bead held manual is re-tipped and put back to SUBMITTED, with no gate verdict:
    /// the round it is admitted to certifies it, or its own gate does first. Refused without a manual hold. A break-glass
    /// move: refused unless `break_glass` is complete. A resubmit at the tip recorded as
    /// `ejected_red_tip` withdraws that red, as `Absolve` does; at any other tip the red stays.
    Resubmit {
        tip: String,
        #[serde(default)]
        break_glass: BreakGlass,
    },
    /// Withdraw a red recorded against `tip` that was not the tree's fault (a misattributed
    /// infrastructure failure). Legal only while `ejected_red_tip` is that tip; a REWORK row
    /// goes back to SUBMITTED at it. Break-glass: refused unless `break_glass` is complete.
    Absolve {
        tip: String,
        break_glass: BreakGlass,
    },
    /// A LANDED row whose landing was reverted on the landing ref returns to REWORK at `tip`, the
    /// re-application commit on top of the revert `revert_sha`; `tip` is recorded as the ejected red
    /// tip so submitting it unchanged is refused. Break-glass: `break_glass.evidence_tip` must be
    /// `revert_sha`.
    Reverted {
        revert_sha: String,
        tip: String,
        break_glass: BreakGlass,
    },
    /// A LANDED row whose landing was a content proof with no tip of its own, and whose
    /// deliverable is not on the landing ref, returns to READY. Break-glass:
    /// `break_glass.evidence_tip` is the landing-ref commit the deliverable is absent at.
    Unlanded {
        break_glass: BreakGlass,
    },
    /// A commit the item's work stands on is not in its repository after a restore: any live row
    /// but an OPEN one goes back to READY with nothing of that work. Holds and the reservation stay.
    StartOver {
        why: String,
    },
    /// Filing has finished: an OPEN record, born before its planning writes, becomes READY.
    Promote,
    /// Reserve a READY, REWORK or WORKING row for a directed claim; a newer one replaces.
    Takeover {
        by: String,
        owner: String,
    },
    /// End the reservation; applies only to the owner that made it.
    TakeoverEnd {
        owner: String,
    },
    /// Whether the item's body names images of its issue, as read when a tip is submitted.
    AwaitMatch {
        required: bool,
    },
    /// `issue-match` found no difference between `tip` and the images. Refused unless `tip` is
    /// the row's.
    Matched {
        tip: String,
    },
}

/// The provenance a past-the-gate move carries: why the normal path was bypassed, and the
/// checks (command and result) that ran on `evidence_tip`, which must be the tip admitted.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BreakGlass {
    pub reason: String,
    pub evidence: String,
    pub evidence_tip: String,
}

impl BreakGlass {
    pub fn is_empty(&self) -> bool {
        *self == BreakGlass::default()
    }

    /// The first missing or contradicted field of a move admitting `tip` as `actor`, by name.
    pub fn gap(&self, actor: &str, tip: &str) -> Option<String> {
        if actor.trim().is_empty() {
            return Some("actor (--by)".into());
        }
        if self.reason.trim().is_empty() {
            return Some("reason (--reason)".into());
        }
        if self.evidence.trim().is_empty() {
            return Some(
                "evidence (--evidence: the checks run on the tip, command and result)".into(),
            );
        }
        if self.evidence_tip != tip {
            return Some(format!(
                "evidence tip (--evidence-tip must equal the tip {tip}, got {:?})",
                self.evidence_tip
            ));
        }
        None
    }

    pub fn stamp(&self, actor: &str, tip: &str) -> String {
        format!(
            "break_glass=true actor={actor} tip={tip} reason={} evidence={}",
            self.reason.trim(),
            self.evidence.trim()
        )
    }
}

/// The classifier's no-evidence default for a closed bead.
pub const RESIDUE_RULE: &str = "residue-closed-no-landing-evidence";

/// The only actor whose `Done` may move a DROPPED row to DONE: the correction of hand-delivered
/// work that was closed before a delivered close existed.
pub const DELIVERED_CORRECTION_ACTOR: &str = "delivered-correction";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BeadEvent {
    pub expect: BeadState,
    pub version: Version,
    pub kind: BeadEventKind,
    pub actor: String,
    /// Caller's clock, epoch seconds; the machine does no I/O. Recorded as `since` on every
    /// change of state; a move within a state leaves it alone.
    #[serde(default)]
    pub at: Option<i64>,
}

fn illegal(row: &LifecycleRow, kind: &BeadEventKind) -> Outcome<LifecycleRow> {
    Outcome::refuse(
        row.clone(),
        Refusal::IllegalTransition {
            state: row.state.as_str().to_string(),
            event: format!("{kind:?}"),
        },
    )
}

fn illegal_in_phase(row: &LifecycleRow, kind: &BeadEventKind) -> Outcome<LifecycleRow> {
    let state = match row.phase {
        Some(p) => format!("{}/{}", row.state.as_str(), p.as_str()),
        None => row.state.as_str().to_string(),
    };
    Outcome::refuse(
        row.clone(),
        Refusal::IllegalTransition {
            state,
            event: format!("{kind:?}"),
        },
    )
}

fn awaiting_reply(row: &LifecycleRow, kind: &BeadEventKind) -> Outcome<LifecycleRow> {
    Outcome::refuse(
        row.clone(),
        Refusal::AwaitingReply {
            event: format!("{kind:?}"),
            exit: "record the operator's answer with a reply event carrying its message id (mail reply), then close".to_string(),
        },
    )
}

/// A sequencing hold laid over any other standing manual hold must not shed that hold's need
/// for evidence at the unhold.
fn standing_cause(row: &LifecycleRow, new: HoldCause) -> HoldCause {
    if new != HoldCause::Sequencing || !row.holds.contains(&HoldKind::Manual) {
        return new;
    }
    match row.manual_hold.as_ref().map(|h| h.cause) {
        Some(c @ (HoldCause::Sequencing | HoldCause::Verification)) => c,
        _ => HoldCause::ManualHold,
    }
}

fn manual_reason_refusal(detail: Option<&str>) -> Option<Refusal> {
    let reason = detail.map(str::trim).unwrap_or("");
    let exit = if reason.is_empty() {
        "a manual hold needs a reason: say who lifts it and how"
    } else if is_bead_id(reason) {
        "a hold whose whole reason is a bead waits on that bead: add the edge with `bead.sh dep add <id> <blocker>` and the graph releases it when the blocker lands"
    } else if is_snooze_reason(reason) {
        "a timed snooze is a wait hold: `spira-lc hold <id> wait snooze-until:<epoch>`"
    } else {
        return None;
    };
    Some(Refusal::ManualHoldReason {
        reason: reason.to_string(),
        exit: exit.to_string(),
    })
}

fn is_bead_id(x: &str) -> bool {
    x.len() > 3
        && x[..3].eq_ignore_ascii_case("sp-")
        && x[3..]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.')
}

fn is_snooze_reason(reason: &str) -> bool {
    reason.starts_with("snooze-until:")
}

fn holds_ask(row: &LifecycleRow) -> bool {
    row.holds.contains(&HoldKind::Ask)
}

fn terminal(row: &LifecycleRow) -> Outcome<LifecycleRow> {
    Outcome::refuse(
        row.clone(),
        Refusal::Terminal {
            state: row.state.as_str().to_string(),
        },
    )
}

fn tip_mismatch(row: &LifecycleRow, event_tip: &str) -> Outcome<LifecycleRow> {
    Outcome::refuse(
        row.clone(),
        Refusal::TipMismatch {
            event_tip: event_tip.to_string(),
            row_tip: row.tip.clone().unwrap_or_default(),
        },
    )
}

fn base_withdrawn(row: &LifecycleRow, prereq: &str, tip: &str) -> Outcome<LifecycleRow> {
    let mut new = row.clone();
    new.state = BeadState::Rework;
    new.gate_key = None;
    new.reason = Some(format!("{BASE_WITHDRAWN_MARK}{prereq} {tip}"));
    new.version += 1;
    Outcome::applied(new)
}

/// Prefix of the reason a stacked row carries once the prerequisite whose tip it names was withdrawn.
pub const BASE_WITHDRAWN_MARK: &str = "base_withdrawn: ";

fn unstack(
    row: &LifecycleRow,
    kind: &BeadEventKind,
    stack: &Stack,
    stack_depth: u32,
) -> Outcome<LifecycleRow> {
    let only_removes = stack.len() < row.stack.len()
        && stack.iter().all(|(id, tip)| row.stack.get(id) == Some(tip));
    if !only_removes || stack.is_empty() != (stack_depth == 0) {
        return illegal(row, kind);
    }
    let mut new = row.clone();
    new.stack = stack.clone();
    new.stack_depth = stack_depth;
    new.version += 1;
    Outcome::applied(new)
}

fn depth_exceeded(row: &LifecycleRow, depth: u32, max: u32) -> Outcome<LifecycleRow> {
    Outcome::refuse(row.clone(), Refusal::DepthExceeded { depth, max })
}

/// A red verdict on the tree itself bars that tip from resubmission; a rebase conflict or a
/// killed run says nothing about the tree.
fn gate_red_bars_tip(reason: GateRedReason) -> bool {
    !matches!(reason, GateRedReason::NoRebase | GateRedReason::Timeout)
}

/// Whether the reason a `GATE_RED_MARK` carries bars its tip; a reason this build does not know bars it.
pub fn mark_bars_tip(mark: &str) -> bool {
    GateRedReason::from_str(mark).is_none_or(gate_red_bars_tip)
}

/// Whether a round or a gate found the row's tip red, so nothing may be built on it.
pub fn known_red(row: &LifecycleRow) -> bool {
    let at_tip = |red: &Option<String>| red.is_some() && *red == row.tip;
    if at_tip(&row.ejected_red_tip) || at_tip(&row.round_red_tip) {
        return true;
    }
    row.state == BeadState::InDelivery
        && row
            .reason
            .as_deref()
            .and_then(|r| r.strip_prefix(GATE_RED_MARK))
            .is_some_and(mark_bars_tip)
}

/// Apply one event to one row. Pure: the only inputs are the row and the event, and the
/// only output is the outcome. Every (state, event) pair is covered by rustc's exhaustive-
/// match check on both `BeadState` and `BeadEventKind` — a new variant on either enum fails
/// to compile here until this function accounts for it, which is the property the design
/// calls "a test that fails when a state or event variant is added without an entry."
/// A red of a gate run that started no later than the withdrawal of a red at its tip.
fn withdrawn_red(row: &LifecycleRow, kind: &BeadEventKind) -> Option<Refusal> {
    let BeadEventKind::GateRed {
        tip,
        run_started: Some(started),
        ..
    } = kind
    else {
        return None;
    };
    let w = row.withdrawn.as_ref()?;
    (w.tip == *tip && *started <= w.at).then(|| Refusal::RedWithdrawn {
        tip: tip.clone(),
        at: w.at,
    })
}

pub fn apply(row: &LifecycleRow, ev: &BeadEvent) -> Outcome<LifecycleRow> {
    let mut out = apply_transition(row, ev);
    if out.applied {
        if let Some(refusal) = withdrawn_red(row, &ev.kind) {
            return Outcome::refuse(row.clone(), refusal);
        }
    }
    if out.applied {
        record_builder_session(row, ev, &mut out.row);
        if let BeadEventKind::Claim {
            launch: Some(l), ..
        } = &ev.kind
        {
            out.row.launch = out.row.launch.take().or_else(|| Some((**l).clone()));
        }
    }
    let entered = out.row.state != row.state;
    if out.applied && entered {
        if out.row.state == BeadState::Working {
            out.row.sessions += 1;
        }
        if row.state == BeadState::Working {
            if let (Some(at), Some(since)) = (ev.at, row.since) {
                out.row.worked_s += (at - since).max(0);
            }
        }
        out.row.since = ev.at;
    }
    if out.applied {
        stamp_waiting(row, ev, &mut out.row);
    }
    if out.applied && out.row.state != row.state {
        out.row.phase = (out.row.state == BeadState::Working).then_some(DwarfPhase::Claimed);
        out.row.disposition = None;
        out.row.disposition_note = None;
        if out.row.state != BeadState::Working {
            out.row.claimed_from = None;
        }
    }
    if out.applied && entered && out.row.state == BeadState::Rework {
        out.row.holder = None;
        out.row.persona = None;
        out.row.lease_until = None;
    }
    let red_again = matches!(ev.kind, BeadEventKind::GateRed { .. });
    let moved_off_the_red = match out.row.state {
        BeadState::Working => false,
        BeadState::Rework => entered && row.state != BeadState::Working && !red_again,
        _ => entered,
    };
    if out.applied && moved_off_the_red {
        out.row.red_deny = None;
        out.row.rejected = None;
    }
    if out.applied && row.takeover.is_some() && out.row.takeover == row.takeover {
        let kept = matches!(
            ev.kind,
            BeadEventKind::Release
                | BeadEventKind::HolderDead
                | BeadEventKind::Takeover { .. }
                | BeadEventKind::StartOver { .. }
        );
        if matches!(ev.kind, BeadEventKind::Claim { .. }) || (entered && !kept) {
            out.row.takeover = None;
        }
    }
    if out.applied {
        bind_match(ev, &mut out.row);
    }
    if out.applied && out.row.state != BeadState::Working {
        out.row.holds.remove(&HoldKind::ResultOwed);
    }
    if out.applied && out.row.state.is_terminal() {
        out.row.takeover = None;
        out.row.holder = None;
        out.row.persona = None;
        out.row.lease_until = None;
        out.row.holds.clear();
        out.row.manual_hold = None;
        out.row.ask_since = None;
    }
    out
}

/// The `issue-match` hold stands exactly while a delivery could take an unmatched tip.
fn reopened(row: &LifecycleRow, tip: &str, cause: &str, bars_tip: bool) -> Outcome<LifecycleRow> {
    if row.tip.as_deref() != Some(tip) {
        return tip_mismatch(row, tip);
    }
    let mut new = row.clone();
    new.holds.remove(&HoldKind::Wait);
    new.state = BeadState::Rework;
    new.reason = (!cause.is_empty()).then(|| cause.to_string());
    if bars_tip {
        new.ejected_red_tip = row.tip.clone();
    }
    new.version += 1;
    Outcome::applied(new)
}

/// Falls back to `since` for a row that was waiting before the field existed.
fn stamp_waiting(before: &LifecycleRow, ev: &BeadEvent, after: &mut LifecycleRow) {
    let waits = |s| {
        matches!(
            s,
            BeadState::Submitted | BeadState::Certified | BeadState::InDelivery
        )
    };
    after.waiting_since = match (waits(before.state), waits(after.state)) {
        (_, false) => None,
        (false, true) => ev.at,
        (true, true) => before.waiting_since.or(before.since),
    };
}

/// No check sets this hold any more; a row that still carries one loses it at its next event.
fn bind_match(ev: &BeadEvent, row: &mut LifecycleRow) {
    if row.holds.remove(&HoldKind::IssueMatch) {
        row.unheld_at = ev.at.or(row.unheld_at);
    }
}

fn record_builder_session(before: &LifecycleRow, ev: &BeadEvent, after: &mut LifecycleRow) {
    if matches!(&ev.kind, BeadEventKind::Claim { persona: Some(p), .. } if p == BUILDER_PERSONA) {
        after.builder_claims += 1;
    }
    let was_working = before.state == BeadState::Working;
    if was_working
        && after.state != BeadState::Working
        && before.persona.as_deref() == Some(BUILDER_PERSONA)
    {
        // None of these is a session the item is charged for.
        if matches!(
            before.disposition,
            Some(DispositionStatus::SignIn | DispositionStatus::Unbuilt)
        ) || matches!(ev.kind, BeadEventKind::StartOver { .. })
        {
            after.builder_claims = after.builder_claims.saturating_sub(1);
            after.sessions = after.sessions.saturating_sub(1);
            return;
        }
        let mut left = kind_name(&ev.kind).to_string();
        if let Some(d) = before.disposition {
            left = format!("{left}/{}", d.as_str());
        }
        for h in &before.holds {
            left = format!("{left}+{}", h.as_str());
        }
        after.session_ends.push(SessionEnd {
            claim: before.builder_claims,
            left: format!("{left} by {}", ev.actor),
            back: None,
            at: ev.at,
        });
        let excess = after.session_ends.len().saturating_sub(SESSION_ENDS_KEPT);
        after.session_ends.drain(..excess);
    }
    let claimable = matches!(after.state, BeadState::Ready | BeadState::Rework);
    if claimable && before.state != after.state && !was_working {
        let why = match &ev.kind {
            BeadEventKind::GateRed { reason, step, .. } => Some(format!(
                "{}:{}{}",
                kind_name(&ev.kind),
                reason.as_str(),
                step.as_ref().map_or(String::new(), |s| format!("@{s}"))
            )),
            BeadEventKind::Returned { reason } => {
                Some(format!("{}:{}", kind_name(&ev.kind), reason.as_str()))
            }
            BeadEventKind::Reopened { cause, .. } => {
                Some(format!("{}:{cause}", kind_name(&ev.kind)))
            }
            BeadEventKind::Reverted { revert_sha, .. } => {
                Some(format!("{}:{revert_sha}", kind_name(&ev.kind)))
            }
            BeadEventKind::Unlanded { break_glass } => Some(format!(
                "{}:{}",
                kind_name(&ev.kind),
                break_glass.evidence_tip
            )),
            _ => None,
        };
        if let (Some(last), Some(why)) = (after.session_ends.last_mut(), why) {
            if last.back.is_none() {
                last.back = Some(format!("{why} by {}", ev.actor));
            }
        }
    }
}

/// The commit a LANDED row's `reason` names as the proof of its landing. Whether that commit is
/// on the landing ref is the caller's to check.
pub fn proof_commit(reason: &str) -> Option<&str> {
    let (form, rest) = reason.split_once(':')?;
    let named = match form {
        "merge-tree" | "ancestry" | "landed" => rest,
        "settle-landed" => rest.split_whitespace().next()?,
        "integration" => rest.rsplit_once('@')?.1,
        _ => return None,
    };
    is_full_sha(named).then_some(named)
}

pub fn is_full_sha(tip: &str) -> bool {
    tip.len() == 40
        && tip
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// How a `ContentOnBase` proof starts, one per producer; a round's delivery records a bare sha.
const CONTENT_PROOFS: [&str; 6] = [
    "merge-tree:",
    "ancestry:",
    "landed:",
    "integration:",
    "settle-landed:",
    "ungated:",
];

/// Why a LANDED row's landing may have carried a change of its own; `None` when it did not.
fn landing_stands(row: &LifecycleRow) -> Option<String> {
    if let Some(tip) = row.tip.as_deref().filter(|t| is_full_sha(t)) {
        return Some(format!("it landed with a change of its own, tip {tip}"));
    }
    let reason = row.reason.as_deref().unwrap_or("");
    (!CONTENT_PROOFS.iter().any(|p| reason.starts_with(p)))
        .then(|| format!("its landing reason {reason:?} is not a content-on-base proof"))
}

fn apply_transition(row: &LifecycleRow, ev: &BeadEvent) -> Outcome<LifecycleRow> {
    if ev.version != row.version {
        return Outcome::refuse(
            row.clone(),
            Refusal::StaleVersion {
                given: ev.version,
                current: row.version,
            },
        );
    }
    if ev.expect != row.state {
        return Outcome::refuse(
            row.clone(),
            Refusal::ExpectMismatch {
                expected: ev.expect.as_str().to_string(),
                actual: row.state.as_str().to_string(),
            },
        );
    }

    if let BeadEventKind::Submit { tip }
    | BeadEventKind::Rejected { tip, .. }
    | BeadEventKind::Resubmit { tip, .. }
    | BeadEventKind::Restack { tip, .. } = &ev.kind
    {
        if !is_full_sha(tip) {
            return Outcome::refuse(row.clone(), Refusal::MalformedTip { tip: tip.clone() });
        }
    }

    if let BeadEventKind::Reverted {
        revert_sha, tip, ..
    } = &ev.kind
    {
        if row.state == BeadState::Landed {
            if let Some(bad) = [revert_sha, tip].into_iter().find(|t| !is_full_sha(t)) {
                return Outcome::refuse(row.clone(), Refusal::MalformedTip { tip: bad.clone() });
            }
        }
    }

    if let (BeadEventKind::Claim { directed: None, .. }, Some(t)) = (&ev.kind, &row.takeover) {
        return Outcome::refuse(row.clone(), Refusal::TakenOver { by: t.by.clone() });
    }

    match &ev.kind {
        // Orthogonal: valid from any non-terminal state, regardless of which one.
        BeadEventKind::ContentOnBase { proof } => {
            if row.state.is_terminal() {
                return terminal(row);
            }
            if holds_ask(row) {
                return awaiting_reply(row, &ev.kind);
            }
            let mut new = row.clone();
            new.state = BeadState::Landed;
            new.reason = Some(proof.clone());
            new.version += 1;
            Outcome::applied(new)
        }
        BeadEventKind::Supersede { by } => {
            if row.state.is_terminal() {
                return terminal(row);
            }
            if holds_ask(row) {
                return awaiting_reply(row, &ev.kind);
            }
            let mut new = row.clone();
            new.state = BeadState::Superseded;
            new.reason = Some(by.clone());
            new.version += 1;
            Outcome::applied(new)
        }
        BeadEventKind::Drop { reason } => {
            if row.state.is_terminal() {
                return terminal(row);
            }
            if holds_ask(row) {
                return awaiting_reply(row, &ev.kind);
            }
            let mut new = row.clone();
            new.state = BeadState::Dropped;
            new.reason = Some(reason.as_str().to_string());
            new.version += 1;
            Outcome::applied(new)
        }
        BeadEventKind::Retire { why } => {
            if row.state.is_terminal() {
                return terminal(row);
            }
            if holds_ask(row) {
                return awaiting_reply(row, &ev.kind);
            }
            if !matches!(
                row.state,
                BeadState::Ready | BeadState::Rework | BeadState::Working
            ) {
                return Outcome::refuse(
                    row.clone(),
                    Refusal::IllegalTransition {
                        state: row.state.as_str().into(),
                        event: "Retire".into(),
                    },
                );
            }
            let mut new = row.clone();
            new.state = BeadState::Dropped;
            new.reason = Some(why.clone());
            new.version += 1;
            Outcome::applied(new)
        }
        BeadEventKind::StartOver { why } => {
            if row.state.is_terminal() {
                return terminal(row);
            }
            if row.state == BeadState::Open {
                return illegal(row, &ev.kind);
            }
            let mut new = row.clone();
            new.state = BeadState::Ready;
            new.tip = None;
            new.gate_key = None;
            new.holder = None;
            new.persona = None;
            new.lease_until = None;
            new.stack = Stack::new();
            new.stack_depth = 0;
            new.sifted_tip = None;
            new.ejected_red_tip = None;
            new.round_red_tip = None;
            new.round_red_cause = None;
            new.red_deny = None;
            new.rejected = None;
            new.claimed_from = None;
            if let Some(m) = new.issue_match.as_mut() {
                m.passed = None;
            }
            new.reason = Some(why.clone());
            new.version += 1;
            Outcome::applied(new)
        }
        BeadEventKind::Done { delivers }
            if row.state == BeadState::Dropped && ev.actor == DELIVERED_CORRECTION_ACTOR =>
        {
            let mut new = row.clone();
            new.state = BeadState::Done;
            new.reason = Some(delivers.clone());
            new.version += 1;
            Outcome::applied(new)
        }
        BeadEventKind::Hold {
            kind,
            cause,
            detail,
        } => {
            if row.state.is_terminal() {
                return terminal(row);
            }
            if *kind == HoldKind::Manual
                && matches!(
                    cause,
                    HoldCause::ManualHold | HoldCause::Sequencing | HoldCause::Verification
                )
            {
                if let Some(refusal) = manual_reason_refusal(detail.as_deref()) {
                    return Outcome::refuse(row.clone(), refusal);
                }
            }
            let mut new = row.clone();
            new.holds.insert(*kind);
            if *kind == HoldKind::Ask {
                new.ask_since = Some(ev.at.unwrap_or(0));
            }
            if *kind == HoldKind::Manual {
                new.manual_hold = Some(ManualHold {
                    at: ev.at,
                    cause: standing_cause(row, *cause),
                    detail: detail.clone(),
                });
            }
            if !(*kind == HoldKind::Wait && certifies_nothing(row.state, row.reason.as_deref())) {
                new.reason = Some(detail.clone().unwrap_or_else(|| cause.as_str().to_string()));
            }
            new.version += 1;
            Outcome::applied(new)
        }
        BeadEventKind::Express | BeadEventKind::Unexpress => {
            if row.state.is_terminal() {
                return terminal(row);
            }
            let mut new = row.clone();
            new.express = matches!(ev.kind, BeadEventKind::Express);
            new.version += 1;
            Outcome::applied(new)
        }
        BeadEventKind::Promote => {
            if row.state != BeadState::Open {
                return illegal(row, &ev.kind);
            }
            let mut new = row.clone();
            new.state = BeadState::Ready;
            new.version += 1;
            Outcome::applied(new)
        }
        BeadEventKind::Takeover { by, owner } => {
            if row.state.is_terminal() {
                return terminal(row);
            }
            if !matches!(
                row.state,
                BeadState::Ready | BeadState::Rework | BeadState::Working
            ) {
                return illegal(row, &ev.kind);
            }
            let mut new = row.clone();
            new.takeover = Some(Takeover {
                by: by.clone(),
                owner: owner.clone(),
            });
            new.version += 1;
            Outcome::applied(new)
        }
        BeadEventKind::AwaitMatch { required } => {
            if row.state.is_terminal() {
                return terminal(row);
            }
            let mut new = row.clone();
            new.issue_match = required.then(|| new.issue_match.take().unwrap_or_default());
            new.version += 1;
            Outcome::applied(new)
        }
        BeadEventKind::Matched { tip } => {
            if row.issue_match.is_none() {
                return illegal(row, &ev.kind);
            }
            if !matches!(
                row.state,
                BeadState::Submitted | BeadState::Certified | BeadState::InDelivery
            ) {
                return illegal(row, &ev.kind);
            }
            if row.tip.as_deref() != Some(tip.as_str()) {
                return tip_mismatch(row, tip);
            }
            let mut new = row.clone();
            new.issue_match = Some(IssueMatch {
                passed: Some(tip.clone()),
            });
            new.version += 1;
            Outcome::applied(new)
        }
        BeadEventKind::TakeoverEnd { owner } => {
            if row.state.is_terminal() {
                return terminal(row);
            }
            if row.takeover.as_ref().map(|t| &t.owner) != Some(owner) {
                return illegal(row, &ev.kind);
            }
            let mut new = row.clone();
            new.takeover = None;
            new.version += 1;
            Outcome::applied(new)
        }
        BeadEventKind::Sifted { tip } => {
            if !matches!(row.state, BeadState::Submitted | BeadState::Certified) {
                return illegal(row, &ev.kind);
            }
            if row.tip.as_deref() != Some(tip.as_str()) {
                return tip_mismatch(row, tip);
            }
            let mut new = row.clone();
            new.sifted_tip = Some(tip.clone());
            new.version += 1;
            Outcome::applied(new)
        }
        BeadEventKind::Restack {
            tip,
            stack,
            stack_depth,
        } => {
            if !matches!(row.state, BeadState::Submitted | BeadState::Certified) {
                return illegal(row, &ev.kind);
            }
            if stack.is_empty() || *stack_depth == 0 || stack.contains_key(&row.bead_id) {
                return illegal(row, &ev.kind);
            }
            let mut new = row.clone();
            new.state = BeadState::Submitted;
            if new.tip.as_deref() != Some(tip.as_str()) {
                retire_certifies_nothing(&mut new);
            }
            new.tip = Some(tip.clone());
            new.stack = stack.clone();
            new.stack_depth = *stack_depth;
            new.gate_key = None;
            new.sifted_tip = None;
            new.version += 1;
            Outcome::applied(new)
        }
        BeadEventKind::Reverted {
            revert_sha,
            tip,
            break_glass,
        } => {
            if row.state != BeadState::Landed {
                return if row.state.is_terminal() {
                    terminal(row)
                } else {
                    illegal(row, &ev.kind)
                };
            }
            if let Some(missing) = break_glass.gap(&ev.actor, revert_sha) {
                return Outcome::refuse(row.clone(), Refusal::BreakGlassIncomplete { missing });
            }
            let mut new = row.clone();
            new.state = BeadState::Rework;
            new.tip = Some(tip.clone());
            new.ejected_red_tip = Some(tip.clone());
            new.gate_key = None;
            new.reason = Some(format!("reverted:{revert_sha}"));
            new.version += 1;
            Outcome::applied(new)
        }
        BeadEventKind::Unlanded { break_glass } => {
            if row.state != BeadState::Landed {
                return if row.state.is_terminal() {
                    terminal(row)
                } else {
                    illegal(row, &ev.kind)
                };
            }
            if let Some(why) = landing_stands(row) {
                return Outcome::refuse(
                    row.clone(),
                    Refusal::LandingStands {
                        why,
                        exit: format!(
                            "take the landing off the ref with `queue revert {} --by <actor> --reason <why> --round <wait|subvert>` (the Reverted exit)",
                            row.bead_id
                        ),
                    },
                );
            }
            let at = &break_glass.evidence_tip;
            let missing = break_glass.gap(&ev.actor, at).or_else(|| {
                (!is_full_sha(at)).then(|| {
                    format!("landing-ref commit (--evidence-tip: the full sha the deliverable is absent at, got {at:?})")
                })
            });
            if let Some(missing) = missing {
                return Outcome::refuse(row.clone(), Refusal::BreakGlassIncomplete { missing });
            }
            let mut new = row.clone();
            new.state = BeadState::Ready;
            new.tip = None;
            new.gate_key = None;
            new.sifted_tip = None;
            new.stack = Stack::new();
            new.stack_depth = 0;
            new.reason = None;
            new.version += 1;
            Outcome::applied(new)
        }
        BeadEventKind::Absolve { tip, break_glass } => {
            if row.state.is_terminal() {
                return terminal(row);
            }
            let red_here = |red: &Option<String>| red.as_deref() == Some(tip.as_str());
            if !red_here(&row.ejected_red_tip) && !red_here(&row.round_red_tip) {
                return illegal(row, &ev.kind);
            }
            if let Some(missing) = break_glass.gap(&ev.actor, tip) {
                return Outcome::refuse(row.clone(), Refusal::BreakGlassIncomplete { missing });
            }
            let mut new = row.clone();
            if new.ejected_red_tip.as_deref() == Some(tip.as_str()) {
                new.ejected_red_tip = None;
            }
            if new.round_red_tip.as_deref() == Some(tip.as_str()) {
                new.round_red_tip = None;
                new.round_red_cause = None;
            }
            if row.state == BeadState::Rework && row.tip.as_deref() == Some(tip.as_str()) {
                new.state = BeadState::Submitted;
                new.gate_key = None;
            }
            new.reason = Some(break_glass.stamp(&ev.actor, tip));
            new.withdrawn = Some(Withdrawal {
                tip: tip.clone(),
                at: ev.at.unwrap_or(0),
            });
            new.version += 1;
            Outcome::applied(new)
        }
        BeadEventKind::Unhold { kind, break_glass } => {
            if row.state.is_terminal() {
                return terminal(row);
            }
            if *kind == HoldKind::Ask {
                return awaiting_reply(row, &ev.kind);
            }
            let sequencing = row
                .manual_hold
                .as_ref()
                .is_some_and(|h| h.cause == HoldCause::Sequencing);
            let gate_hold = *kind == HoldKind::Manual
                && !sequencing
                && row.state == BeadState::Rework
                && row.ejected_red_tip.is_some()
                && row.ejected_red_tip == row.tip;
            if gate_hold {
                let tip = row.tip.clone().unwrap_or_default();
                if let Some(missing) = break_glass.gap(&ev.actor, &tip) {
                    return Outcome::refuse(row.clone(), Refusal::BreakGlassIncomplete { missing });
                }
            }
            let mut new = row.clone();
            new.holds.remove(kind);
            new.unheld_at = ev.at.or(new.unheld_at);
            if *kind == HoldKind::Manual {
                if let Some(h) = new.manual_hold.take() {
                    let wrote = h.detail.as_deref().unwrap_or(h.cause.as_str());
                    if new.reason.as_deref() == Some(wrote) {
                        new.reason = None;
                    }
                }
            }
            if gate_hold {
                new.reason =
                    Some(break_glass.stamp(&ev.actor, row.tip.as_deref().unwrap_or_default()));
            }
            new.version += 1;
            Outcome::applied(new)
        }

        BeadEventKind::Reply { message_id } => {
            if row.state.is_terminal() {
                return terminal(row);
            }
            if !holds_ask(row) || message_id.is_empty() {
                return illegal(row, &ev.kind);
            }
            let mut new = row.clone();
            new.holds.remove(&HoldKind::Ask);
            new.unheld_at = ev.at.or(new.unheld_at);
            new.ask_since = None;
            new.reason = Some(format!("reply: {message_id}"));
            new.version += 1;
            Outcome::applied(new)
        }

        BeadEventKind::AskWithdrawn => {
            if row.state.is_terminal() {
                return terminal(row);
            }
            if !holds_ask(row) {
                return illegal(row, &ev.kind);
            }
            let mut new = row.clone();
            new.holds.remove(&HoldKind::Ask);
            new.unheld_at = ev.at.or(new.unheld_at);
            new.ask_since = None;
            new.reason = Some("ask withdrawn".to_string());
            new.version += 1;
            Outcome::applied(new)
        }

        // The primary, state-shaped transitions.
        BeadEventKind::Claim { .. }
        | BeadEventKind::Release
        | BeadEventKind::HolderDead
        | BeadEventKind::Submit { .. }
        | BeadEventKind::Done { .. }
        | BeadEventKind::GatePass { .. }
        | BeadEventKind::GateRed { .. }
        | BeadEventKind::Reopened { .. }
        | BeadEventKind::Rejudged { .. }
        | BeadEventKind::Rejected { .. }
        | BeadEventKind::RejudgeRed { .. }
        | BeadEventKind::GateInfra { .. }
        | BeadEventKind::GateNothing { .. }
        | BeadEventKind::Deliver
        | BeadEventKind::Delivered { .. }
        | BeadEventKind::Returned { .. }
        | BeadEventKind::Requeued { .. }
        | BeadEventKind::StackOn { .. }
        | BeadEventKind::Unstack { .. }
        | BeadEventKind::BaseWithdrawn { .. } => primary_transition(row, &ev.kind),

        BeadEventKind::Resubmit { tip, break_glass } => {
            if matches!(
                row.state,
                BeadState::Ready | BeadState::Rework | BeadState::Submitted
            ) {
                if let Some(missing) = break_glass.gap(&ev.actor, tip) {
                    return Outcome::refuse(row.clone(), Refusal::BreakGlassIncomplete { missing });
                }
            }
            let mut out = primary_transition(row, &ev.kind);
            let same_tip_again =
                row.state == BeadState::Submitted && row.tip.as_deref() == Some(tip.as_str());
            if out.applied && !same_tip_again {
                out.row.reason = Some(break_glass.stamp(&ev.actor, tip));
                if row.ejected_red_tip.as_deref() == Some(tip.as_str()) {
                    out.row.ejected_red_tip = None;
                    out.row.withdrawn = Some(Withdrawal {
                        tip: tip.clone(),
                        at: ev.at.unwrap_or(0),
                    });
                }
                if row.round_red_tip.as_deref() == Some(tip.as_str()) {
                    out.row.round_red_tip = None;
                    out.row.round_red_cause = None;
                }
            }
            out
        }

        BeadEventKind::Phase { phase } => {
            if row.state.is_terminal() {
                return terminal(row);
            }
            if row.state != BeadState::Working {
                return illegal(row, &ev.kind);
            }
            if row.holder.as_deref() != Some(ev.actor.as_str()) {
                return Outcome::refuse(
                    row.clone(),
                    Refusal::NotHolder {
                        actor: ev.actor.clone(),
                        holder: row.holder.clone(),
                    },
                );
            }
            if row.phase.is_some_and(|cur| *phase <= cur) {
                return illegal_in_phase(row, &ev.kind);
            }
            let mut new = row.clone();
            new.phase = Some(*phase);
            new.version += 1;
            Outcome::applied(new)
        }

        BeadEventKind::Disposition { status, note } => {
            if row.state.is_terminal() {
                return terminal(row);
            }
            if row.state != BeadState::Working {
                return illegal(row, &ev.kind);
            }
            if row.disposition.is_some_and(|cur| *status <= cur) {
                return illegal_in_phase(row, &ev.kind);
            }
            let mut new = row.clone();
            new.disposition = Some(*status);
            new.disposition_note = Some(note.clone());
            new.version += 1;
            Outcome::applied(new)
        }

        // Holder-only: the one event whose legality turns on who sends it. Checked here,
        // where the actor is in hand; the per-state table below decides the rest.
        BeadEventKind::Renew { .. } => {
            if row.state == BeadState::Working && row.holder.as_deref() != Some(ev.actor.as_str()) {
                return Outcome::refuse(
                    row.clone(),
                    Refusal::NotHolder {
                        actor: ev.actor.clone(),
                        holder: row.holder.clone(),
                    },
                );
            }
            primary_transition(row, &ev.kind)
        }
    }
}

/// The state-specific half of the table: the primary events, crossed with every state.
/// Every arm is named explicitly; no `_` pattern appears anywhere in this function.
fn primary_transition(row: &LifecycleRow, kind: &BeadEventKind) -> Outcome<LifecycleRow> {
    // Deliberately not `use BeadState::*`: `BeadState::Done` and `BeadEventKind::Done`
    // share a name, and importing both makes a bare `Done` pattern an ambiguous binding
    // instead of a match on the event variant. States are qualified below instead.
    use BeadEventKind::*;

    match row.state {
        BeadState::Ready => match kind {
            Claim {
                holder,
                lease_until,
                stack,
                stack_depth,
                stack_max_depth,
                persona,
                ..
            } => {
                if *stack_depth > *stack_max_depth {
                    return depth_exceeded(row, *stack_depth, *stack_max_depth);
                }
                let mut new = row.clone();
                new.state = BeadState::Working;
                new.claimed_from = Some(BeadState::Ready);
                new.holds.remove(&HoldKind::Wait);
                new.holder = Some(holder.clone());
                new.persona = persona.clone();
                new.lease_until = Some(*lease_until);
                new.stack = stack.clone();
                new.stack_depth = *stack_depth;
                new.version += 1;
                Outcome::applied(new)
            }
            Done { .. } if holds_ask(row) => awaiting_reply(row, kind),
            // Hand-delivered work has no WORKING stage.
            Done { delivers } => {
                let mut new = row.clone();
                new.state = BeadState::Done;
                new.reason = Some(delivers.clone());
                new.version += 1;
                Outcome::applied(new)
            }
            Resubmit { .. } if holds_ask(row) => awaiting_reply(row, kind),
            // Hand-built work on a bead nobody has claimed: no WORKING stage to pass through.
            Resubmit { tip, .. } => {
                if row.holds.contains(&HoldKind::Wait) {
                    return illegal(row, kind);
                }
                let mut new = row.clone();
                new.state = BeadState::Submitted;
                new.tip = Some(tip.clone());
                new.gate_key = None;
                new.reason = None;
                new.version += 1;
                Outcome::applied(new)
            }
            Release
            | HolderDead
            | Submit { .. }
            | GatePass { .. }
            | GateRed { .. }
            | GateInfra { .. }
            | GateNothing { .. }
            | Deliver
            | Delivered { .. }
            | Returned { .. }
            | Requeued { .. }
            | ContentOnBase { .. }
            | Supersede { .. }
            | Drop { .. }
            | Retire { .. }
            | Hold { .. }
            | Unhold { .. }
            | Reply { .. }
            | AskWithdrawn
            | Renew { .. }
            | Phase { .. }
            | Disposition { .. }
            | Express
            | Unexpress
            | Sifted { .. }
            | Restack { .. }
            | StackOn { .. }
            | Unstack { .. }
            | BaseWithdrawn { .. }
            | Absolve { .. }
            | Reverted { .. }
            | Unlanded { .. }
            | Rejudged { .. }
            | Rejected { .. }
            | RejudgeRed { .. }
            | Promote
            | StartOver { .. }
            | Reopened { .. }
            | Takeover { .. }
            | TakeoverEnd { .. }
            | AwaitMatch { .. }
            | Matched { .. } => illegal(row, kind),
        },

        BeadState::Open => illegal(row, kind),

        BeadState::Working => match kind {
            Release | HolderDead => {
                let mut new = row.clone();
                new.state = match row.claimed_from {
                    Some(BeadState::Rework) => BeadState::Rework,
                    _ => BeadState::Ready,
                };
                new.holder = None;
                new.persona = None;
                new.lease_until = None;
                // The claim this stack belonged to is voided; the next claim proposes a
                // fresh one rather than carrying a stale one into READY.
                new.stack = Stack::new();
                new.stack_depth = 0;
                new.version += 1;
                Outcome::applied(new)
            }
            Submit { tip } => {
                if row.ejected_red_tip.as_deref() == Some(tip.as_str()) {
                    return Outcome::refuse(
                        row.clone(),
                        Refusal::EjectedRedTip { tip: tip.clone() },
                    );
                }
                let mut new = row.clone();
                new.state = BeadState::Submitted;
                new.tip = Some(tip.clone());
                new.gate_key = None;
                new.holder = None;
                new.persona = None;
                new.lease_until = None;
                new.version += 1;
                Outcome::applied(new)
            }
            Rejected {
                tip,
                check,
                message,
                output_ref,
            } => {
                let mut new = row.clone();
                new.state = BeadState::Rework;
                new.ejected_red_tip = Some(tip.clone());
                new.rejected = Some(Rejection {
                    tip: tip.clone(),
                    check: check.clone(),
                    message: message.clone(),
                    output_ref: output_ref.clone(),
                });
                new.reason = Some(format!("rejected: {check}"));
                new.stack = Stack::new();
                new.stack_depth = 0;
                new.version += 1;
                Outcome::applied(new)
            }
            Done { .. } if holds_ask(row) => awaiting_reply(row, kind),
            Done { delivers } => {
                let mut new = row.clone();
                new.state = BeadState::Done;
                new.reason = Some(delivers.clone());
                new.version += 1;
                Outcome::applied(new)
            }
            // The holder check is `apply_transition`'s; here only "forward, never back".
            Renew { lease_until } => {
                if row.lease_until.is_some_and(|cur| *lease_until <= cur) {
                    return illegal(row, kind);
                }
                let mut new = row.clone();
                new.lease_until = Some(*lease_until);
                new.version += 1;
                Outcome::applied(new)
            }
            Delivered {
                merge_sha,
                proof: _,
            } => landed_under_holder(row, merge_sha),
            Unstack { stack, stack_depth } => unstack(row, kind, stack, *stack_depth),
            StackOn {
                stack,
                stack_depth,
                stack_max_depth,
            } => {
                if stack.is_empty() || *stack_depth == 0 || stack.contains_key(&row.bead_id) {
                    return illegal(row, kind);
                }
                if stack_depth > stack_max_depth {
                    return depth_exceeded(row, *stack_depth, *stack_max_depth);
                }
                let mut new = row.clone();
                new.stack = stack.clone();
                new.stack_depth = *stack_depth;
                new.version += 1;
                Outcome::applied(new)
            }
            Claim { .. }
            | GatePass { .. }
            | GateRed { .. }
            | GateInfra { .. }
            | GateNothing { .. }
            | Deliver
            | Returned { .. }
            | Requeued { .. }
            | ContentOnBase { .. }
            | Supersede { .. }
            | Drop { .. }
            | Retire { .. }
            | Hold { .. }
            | Unhold { .. }
            | Reply { .. }
            | AskWithdrawn
            | Phase { .. }
            | Disposition { .. }
            | Express
            | Unexpress
            | Sifted { .. }
            | Restack { .. }
            | BaseWithdrawn { .. }
            | Absolve { .. }
            | Reverted { .. }
            | Unlanded { .. }
            | Rejudged { .. }
            | RejudgeRed { .. }
            | Promote
            | StartOver { .. }
            | Reopened { .. }
            | Takeover { .. }
            | TakeoverEnd { .. }
            | AwaitMatch { .. }
            | Matched { .. }
            | Resubmit { .. } => illegal(row, kind),
        },

        BeadState::Submitted => match kind {
            // The tip invariant, as in CERTIFIED: a dwarf that commits again after submitting
            // resubmits its moved tip, which replaces the pending one (any verdict on the old
            // tip is now TipMismatch); the same tip again is a no-op. Refusing it stranded the
            // bead: certification of the real tip was refused forever (sp-dvyic).
            Submit { tip } => {
                let mut new = row.clone();
                if row.tip.as_deref() != Some(tip.as_str()) {
                    new.tip = Some(tip.clone());
                    new.gate_key = None;
                    retire_certifies_nothing(&mut new);
                }
                new.version += 1;
                Outcome::applied(new)
            }
            // The concierge moved a submitted branch by hand: the tip is replaced as `Submit`
            // replaces it, and the outer arm stamps the break-glass provenance.
            Resubmit { tip, .. } => {
                let mut new = row.clone();
                if row.tip.as_deref() != Some(tip.as_str()) {
                    new.tip = Some(tip.clone());
                    new.gate_key = None;
                    retire_certifies_nothing(&mut new);
                }
                new.version += 1;
                Outcome::applied(new)
            }
            // A verdict settles the wait the gate placed after two verdictless runs (`gateq.rs` `settle`).
            GatePass { tip, gate_key } => {
                if row.tip.as_deref() != Some(tip.as_str()) {
                    return tip_mismatch(row, tip);
                }
                let mut new = row.clone();
                new.holds.remove(&HoldKind::Wait);
                new.state = BeadState::Certified;
                new.gate_key = Some(gate_key.clone());
                retire_certifies_nothing(&mut new);
                new.version += 1;
                Outcome::applied(new)
            }
            GateRed {
                tip, reason, deny, ..
            } => {
                if row.tip.as_deref() != Some(tip.as_str()) {
                    return tip_mismatch(row, tip);
                }
                let mut new = row.clone();
                new.holds.remove(&HoldKind::Wait);
                new.state = BeadState::Rework;
                new.red_deny = deny.clone();
                new.reason = Some(reason.as_str().to_string());
                if gate_red_bars_tip(*reason) {
                    new.ejected_red_tip = row.tip.clone();
                }
                new.version += 1;
                Outcome::applied(new)
            }
            Reopened {
                tip,
                cause,
                bars_tip,
            } => reopened(row, tip, cause, *bars_tip),
            // A row written before Submit cleared the holder keeps a dead one; reaping it
            // leaves the state alone.
            HolderDead => {
                let mut new = row.clone();
                new.holder = None;
                new.persona = None;
                new.lease_until = None;
                new.version += 1;
                Outcome::applied(new)
            }
            // A round takes SUBMITTED beads directly (law-a-round-is-feature-first-then-catch-all):
            // the round's full suite on the merged tree is the certification, so a submitted tip
            // enters delivery without a per-bead gate first. The tip stays the submitted one.
            Deliver => {
                if let Some(tip) = row
                    .tip
                    .as_ref()
                    .filter(|t| row.ejected_red_tip.as_ref() == Some(*t))
                {
                    return Outcome::refuse(
                        row.clone(),
                        Refusal::EjectedRedTip { tip: tip.clone() },
                    );
                }
                let mut new = row.clone();
                new.state = BeadState::InDelivery;
                let marked = row.reason.as_deref() == Some(CERTIFIES_NOTHING_MARK);
                new.reason = Some(
                    if marked {
                        DELIVERED_CERTIFIES_NOTHING
                    } else {
                        FROM_SUBMITTED
                    }
                    .to_string(),
                );
                new.version += 1;
                Outcome::applied(new)
            }
            GateInfra { tip } => {
                if row.tip.as_deref() != Some(tip.as_str()) {
                    return tip_mismatch(row, tip);
                }
                // A retry: the row stays SUBMITTED, but the CAS still advances the
                // version, because the row was written (an infra-failure attempt is
                // recorded, even though it changes no field a caller can see).
                let mut new = row.clone();
                new.version += 1;
                Outcome::applied(new)
            }
            GateNothing { tip } => {
                if row.tip.as_deref() != Some(tip.as_str()) {
                    return tip_mismatch(row, tip);
                }
                let mut new = row.clone();
                new.reason = Some(CERTIFIES_NOTHING_MARK.to_string());
                new.version += 1;
                Outcome::applied(new)
            }
            BaseWithdrawn { prereq, tip } => base_withdrawn(row, prereq, tip),
            Claim { .. }
            | Release
            | Done { .. }
            | Delivered { .. }
            | Returned { .. }
            | Requeued { .. }
            | ContentOnBase { .. }
            | Supersede { .. }
            | Drop { .. }
            | Retire { .. }
            | Hold { .. }
            | Unhold { .. }
            | Reply { .. }
            | AskWithdrawn
            | Renew { .. }
            | Phase { .. }
            | Disposition { .. }
            | Express
            | Unexpress
            | Sifted { .. }
            | Restack { .. }
            | StackOn { .. }
            | Unstack { .. }
            | Absolve { .. }
            | Reverted { .. }
            | Unlanded { .. }
            | Rejudged { .. }
            | Rejected { .. }
            | RejudgeRed { .. }
            | Promote
            | StartOver { .. }
            | Takeover { .. }
            | TakeoverEnd { .. }
            | AwaitMatch { .. }
            | Matched { .. } => illegal(row, kind),
        },

        BeadState::Certified => match kind {
            Deliver => {
                let mut new = row.clone();
                new.state = BeadState::InDelivery;
                new.reason = None;
                new.version += 1;
                Outcome::applied(new)
            }
            // THE TIP INVARIANT (design §3, sp-vd9dn): a certification is a claim about one
            // exact tree, and a bead that moved since — a rebase, an amend, a new push — is
            // no longer that claim. Resubmitting the SAME tip is a no-op (nothing to void);
            // resubmitting a DIFFERENT one voids the certification and starts a fresh trial,
            // exactly as a stale-tip GatePass/GateRed/GateInfra is refused by TipMismatch.
            Submit { tip } => {
                let mut new = row.clone();
                if row.tip.as_deref() != Some(tip.as_str()) {
                    new.state = BeadState::Submitted;
                    new.tip = Some(tip.clone());
                    new.gate_key = None;
                }
                new.version += 1;
                Outcome::applied(new)
            }
            GateRed {
                tip, reason, deny, ..
            } => {
                if row.tip.as_deref() != Some(tip.as_str()) {
                    return tip_mismatch(row, tip);
                }
                let mut new = row.clone();
                new.state = BeadState::Rework;
                new.red_deny = deny.clone();
                new.gate_key = None;
                new.reason = Some(reason.as_str().to_string());
                if gate_red_bars_tip(*reason) {
                    new.ejected_red_tip = row.tip.clone();
                }
                new.version += 1;
                Outcome::applied(new)
            }
            Reopened {
                tip,
                cause,
                bars_tip,
            } => reopened(row, tip, cause, *bars_tip),
            BaseWithdrawn { prereq, tip } => base_withdrawn(row, prereq, tip),
            Claim { .. }
            | Release
            | HolderDead
            | Done { .. }
            | GatePass { .. }
            | GateInfra { .. }
            | GateNothing { .. }
            | Delivered { .. }
            | Returned { .. }
            | Requeued { .. }
            | ContentOnBase { .. }
            | Supersede { .. }
            | Drop { .. }
            | Retire { .. }
            | Hold { .. }
            | Unhold { .. }
            | Reply { .. }
            | AskWithdrawn
            | Renew { .. }
            | Phase { .. }
            | Disposition { .. }
            | Express
            | Unexpress
            | Sifted { .. }
            | Restack { .. }
            | StackOn { .. }
            | Unstack { .. }
            | Absolve { .. }
            | Reverted { .. }
            | Unlanded { .. }
            | Rejudged { .. }
            | Rejected { .. }
            | RejudgeRed { .. }
            | Promote
            | StartOver { .. }
            | Takeover { .. }
            | TakeoverEnd { .. }
            | AwaitMatch { .. }
            | Matched { .. }
            | Resubmit { .. } => illegal(row, kind),
        },

        BeadState::InDelivery => match kind {
            Delivered {
                merge_sha,
                proof: _,
            } => {
                let mut new = row.clone();
                new.state = BeadState::Landed;
                new.reason = Some(merge_sha.clone());
                new.version += 1;
                Outcome::applied(new)
            }
            Returned { reason } => {
                let mut new = row.clone();
                new.state = BeadState::Rework;
                new.reason = Some(reason.as_str().to_string());
                if matches!(
                    reason,
                    ReturnedReason::BatchEjectedRed | ReturnedReason::PrChangesRequested
                ) {
                    new.ejected_red_tip = row.tip.clone();
                }
                new.version += 1;
                Outcome::applied(new)
            }
            Requeued { tip, red, cause } => {
                // The tip invariant: a requeue whose tip no longer matches the row's
                // does not resurrect CERTIFIED — it voids the certification the same
                // way a live tip change would, and returns to SUBMITTED instead.
                let mut new = row.clone();
                let certified_before =
                    row.gate_key.is_some() && !taken_from_submitted(row.reason.as_deref());
                if *red {
                    new.round_red_tip = Some(tip.clone());
                    new.round_red_cause = cause.clone();
                }
                if row.ejected_red_tip.as_deref() == Some(tip.as_str()) {
                    new.state = BeadState::Rework;
                    new.reason = None;
                    new.version += 1;
                    return Outcome::applied(new);
                }
                let same_tip = row.tip.as_deref() == Some(tip.as_str());
                new.state = if certified_before && same_tip {
                    BeadState::Certified
                } else {
                    BeadState::Submitted
                };
                let keeps_mark =
                    same_tip && row.reason.as_deref() == Some(DELIVERED_CERTIFIES_NOTHING);
                new.reason = keeps_mark.then(|| CERTIFIES_NOTHING_MARK.to_string());
                new.version += 1;
                Outcome::applied(new)
            }
            // A red verdict that lands while the bead is already in a round is recorded, not
            // dropped: the row stays IN_DELIVERY and its reason marks the member for eject.
            GateRed { tip, reason, .. } => {
                if row.tip.as_deref() != Some(tip.as_str()) {
                    return tip_mismatch(row, tip);
                }
                let mut new = row.clone();
                new.reason = Some(format!("{GATE_RED_MARK}{}", reason.as_str()));
                new.version += 1;
                Outcome::applied(new)
            }
            Claim { .. }
            | Release
            | HolderDead
            | Submit { .. }
            | Done { .. }
            | GatePass { .. }
            | GateInfra { .. }
            | GateNothing { .. }
            | Deliver
            | ContentOnBase { .. }
            | Supersede { .. }
            | Drop { .. }
            | Retire { .. }
            | Hold { .. }
            | Unhold { .. }
            | Reply { .. }
            | AskWithdrawn
            | Renew { .. }
            | Phase { .. }
            | Disposition { .. }
            | Express
            | Unexpress
            | Sifted { .. }
            | Restack { .. }
            | StackOn { .. }
            | Unstack { .. }
            | BaseWithdrawn { .. }
            | Absolve { .. }
            | Reverted { .. }
            | Unlanded { .. }
            | Rejudged { .. }
            | Rejected { .. }
            | RejudgeRed { .. }
            | Promote
            | StartOver { .. }
            | Reopened { .. }
            | Takeover { .. }
            | TakeoverEnd { .. }
            | AwaitMatch { .. }
            | Matched { .. }
            | Resubmit { .. } => illegal(row, kind),
        },

        BeadState::Rework => match kind {
            Claim {
                holder,
                lease_until,
                stack,
                stack_depth,
                stack_max_depth,
                persona,
                ..
            } => {
                if *stack_depth > *stack_max_depth {
                    return depth_exceeded(row, *stack_depth, *stack_max_depth);
                }
                if rework_claim_stack_unchanged(&row.stack, row.reason.as_deref(), stack) {
                    return Outcome::refuse(
                        row.clone(),
                        Refusal::StackUnchanged {
                            prereqs: stack.keys().cloned().collect(),
                        },
                    );
                }
                let mut new = row.clone();
                new.state = BeadState::Working;
                new.claimed_from = Some(BeadState::Rework);
                new.holds.remove(&HoldKind::Wait);
                new.holder = Some(holder.clone());
                new.persona = persona.clone();
                new.lease_until = Some(*lease_until);
                new.stack = stack.clone();
                new.stack_depth = *stack_depth;
                new.version += 1;
                Outcome::applied(new)
            }
            // The concierge re-tips a bead it holds and admits it to a round: the round's full
            // suite is the certification, so no gate verdict is needed. Refused unless the row
            // carries a manual hold, so a bead nobody holds cannot be re-tipped this way.
            Resubmit { tip, .. } => {
                if !row.holds.contains(&HoldKind::Manual) {
                    return Outcome::refuse(row.clone(), Refusal::NotManuallyHeld);
                }
                let mut new = row.clone();
                new.state = BeadState::Submitted;
                new.tip = Some(tip.clone());
                new.gate_key = None;
                new.reason = None;
                new.version += 1;
                Outcome::applied(new)
            }
            Delivered {
                merge_sha,
                proof: _,
            } => landed_under_holder(row, merge_sha),
            Rejudged { tip } => {
                if row.tip.as_deref() != Some(tip.as_str()) {
                    return tip_mismatch(row, tip);
                }
                if row.red_deny.is_none() {
                    return illegal(row, kind);
                }
                let mut new = row.clone();
                new.state = BeadState::Submitted;
                new.holds.remove(&HoldKind::Wait);
                new.gate_key = None;
                new.reason = None;
                if row.ejected_red_tip.as_deref() == Some(tip.as_str()) {
                    new.ejected_red_tip = None;
                }
                new.version += 1;
                Outcome::applied(new)
            }
            RejudgeRed {
                tip, reason, deny, ..
            } => {
                if row.tip.as_deref() != Some(tip.as_str()) {
                    return tip_mismatch(row, tip);
                }
                if row.red_deny.is_none() || row.red_deny == *deny {
                    return illegal(row, kind);
                }
                let mut new = row.clone();
                new.reason = Some(reason.as_str().to_string());
                new.red_deny = deny.clone();
                if gate_red_bars_tip(*reason) {
                    new.ejected_red_tip = row.tip.clone();
                }
                new.version += 1;
                Outcome::applied(new)
            }
            Release
            | HolderDead
            | Submit { .. }
            | Rejected { .. }
            | Done { .. }
            | GatePass { .. }
            | GateRed { .. }
            | GateInfra { .. }
            | GateNothing { .. }
            | Deliver
            | Returned { .. }
            | Requeued { .. }
            | ContentOnBase { .. }
            | Supersede { .. }
            | Drop { .. }
            | Retire { .. }
            | Hold { .. }
            | Unhold { .. }
            | Reply { .. }
            | AskWithdrawn
            | Renew { .. }
            | Phase { .. }
            | Disposition { .. }
            | Express
            | Unexpress
            | Sifted { .. }
            | Restack { .. }
            | StackOn { .. }
            | Unstack { .. }
            | BaseWithdrawn { .. }
            | Absolve { .. }
            | Reverted { .. }
            | Unlanded { .. }
            | Promote
            | StartOver { .. }
            | Reopened { .. }
            | Takeover { .. }
            | TakeoverEnd { .. }
            | AwaitMatch { .. }
            | Matched { .. } => illegal(row, kind),
        },

        // Terminal states: every primary event is illegal here, because there is no
        // outgoing transition at all — not because any one event is refused for its own
        // reason. Named individually, per the no-wildcard rule. (The orthogonal five are
        // unreachable in practice, since `apply` intercepts and refuses them before this
        // function is ever called; naming them here too keeps this match exhaustive on its
        // own terms, without relying on that caller behavior.)
        BeadState::Landed | BeadState::Superseded | BeadState::Dropped | BeadState::Done => {
            match kind {
                Claim { .. }
                | Release
                | HolderDead
                | Submit { .. }
                | Done { .. }
                | GatePass { .. }
                | GateRed { .. }
                | GateInfra { .. }
                | GateNothing { .. }
                | Deliver
                | Delivered { .. }
                | Returned { .. }
                | Requeued { .. }
                | ContentOnBase { .. }
                | Supersede { .. }
                | Drop { .. }
                | Retire { .. }
                | Hold { .. }
                | Unhold { .. }
                | Reply { .. }
                | AskWithdrawn
                | Renew { .. }
                | Phase { .. }
                | Disposition { .. }
                | Express
                | Unexpress
                | Sifted { .. }
                | Restack { .. }
                | StackOn { .. }
                | Unstack { .. }
                | BaseWithdrawn { .. }
                | Absolve { .. }
                | Reverted { .. }
                | Unlanded { .. }
                | Rejudged { .. }
                | Rejected { .. }
                | RejudgeRed { .. }
                | Promote
                | StartOver { .. }
                | Reopened { .. }
                | Takeover { .. }
                | TakeoverEnd { .. }
                | AwaitMatch { .. }
                | Matched { .. }
                | Resubmit { .. } => terminal(row),
            }
        }
    }
}

/// A round delivered a bead a dwarf holds or has been handed back for rework: the landed
/// content decides, the row closes LANDED and the holder finds a terminal row.
fn landed_under_holder(row: &LifecycleRow, merge_sha: &str) -> Outcome<LifecycleRow> {
    let mut new = row.clone();
    new.state = BeadState::Landed;
    new.reason = Some(merge_sha.to_string());
    new.version += 1;
    Outcome::applied(new)
}

/// Whether a row in `state` still stands behind the tip it records: a withdrawn tip (REWORK, or
/// a row dropped or superseded) is not one a stack may name.
fn tip_stands(state: BeadState) -> bool {
    matches!(
        state,
        BeadState::Submitted | BeadState::Certified | BeadState::InDelivery
    )
}

/// One entry of a proposed stack that no longer matches its prerequisite's live row —
/// evidence a claim's caller gathers before ever proposing the claim (design §1: "the tip
/// invariant, extended"). `current_tip` is `None` when the prerequisite is not (or no
/// longer) CERTIFIED at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleStackEntry {
    pub prereq: String,
    pub given_tip: String,
    pub current_tip: Option<String>,
}

/// Every entry of `stack` whose tip no longer matches the named prerequisite's own row —
/// empty means the proposed stack is entirely fresh. A LANDED prerequisite is on the landing
/// ref, so it is never stale whatever tip the entry names. Pure and multi-row (unlike `apply`,
/// which sees only the one row being transitioned): the caller already read every
/// prerequisite's row to build `stack` in the first place, so passing them back in adds no
/// I/O this crate would otherwise have to perform itself.
pub fn stale_stack_entries(stack: &Stack, prereqs: &[LifecycleRow]) -> Vec<StaleStackEntry> {
    stack
        .iter()
        .filter_map(|(prereq, given_tip)| {
            let row = prereqs.iter().find(|r| &r.bead_id == prereq);
            if row.is_some_and(|r| r.state == BeadState::Landed) {
                return None;
            }
            let current_tip = row
                .filter(|r| tip_stands(r.state))
                .and_then(|r| r.tip.clone());
            if current_tip.as_deref() == Some(given_tip.as_str()) {
                None
            } else {
                Some(StaleStackEntry {
                    prereq: prereq.clone(),
                    given_tip: given_tip.clone(),
                    current_tip,
                })
            }
        })
        .collect()
}

/// Whether a `stack` — a row's already-recorded one, or a `claim`'s proposed one — should be
/// refused because an entry no longer names its prerequisite's current certified tip (design
/// §1: "the tip invariant, extended"). The machine's own `apply` cannot make this check
/// itself, since it sees only the one row being transitioned; the caller makes it against the
/// same live prerequisite rows it already read to build `stack` in the first place, right
/// before proposing `submit` or `claim`.
pub fn stale_stack_refusal(stack: &Stack, prereqs: &[LifecycleRow]) -> Option<Refusal> {
    let stale = stale_stack_entries(stack, prereqs);
    if stale.is_empty() {
        None
    } else {
        Some(Refusal::StackStale {
            prereqs: stale.into_iter().map(|e| e.prereq).collect(),
        })
    }
}

/// Why `prereq` cannot be stacked on by a row in `own_repo`: not waiting at a tip, red, or in
/// another repository.
pub fn stack_target_refusal(
    prereq: &LifecycleRow,
    prereq_repo: Option<&str>,
    own_repo: Option<&str>,
) -> Option<Refusal> {
    let why = if !matches!(
        prereq.state,
        BeadState::Submitted | BeadState::Certified | BeadState::InDelivery
    ) {
        let state = prereq.state.as_str();
        match prereq.state {
            BeadState::Landed => format!("it is {state}; its change is on the landing ref, so rebase onto that instead of stacking on it"),
            BeadState::Superseded | BeadState::Dropped | BeadState::Done => {
                format!("it is {state} and will not submit; finish this item without stacking on it")
            }
            _ => format!("it is {state}; stack on it once it has submitted"),
        }
    } else if own_repo.is_none() || prereq_repo != own_repo {
        "it is in another repository".to_string()
    } else if known_red(prereq) {
        "its tip is red".to_string()
    } else {
        return None;
    };
    Some(Refusal::StackTarget {
        prereq: prereq.bead_id.clone(),
        why,
    })
}

/// `submit`'s stale-stack check (design §1: "its eventual submit is refused while the stack
/// names a withdrawn tip") — [`stale_stack_refusal`] against the row's own recorded `stack`.
pub fn submit_refusal_for_stale_stack(
    row: &LifecycleRow,
    prereqs: &[LifecycleRow],
) -> Option<Refusal> {
    stale_stack_refusal(&row.stack, prereqs)
}

/// `claim`'s stale-stack check — [`stale_stack_refusal`] against the stack a claim proposes,
/// before that stack is ever recorded on the row. Without this, a claim whose proposal was
/// computed against a prerequisite's tip that has since moved (e.g. a resubmit after
/// CERTIFIED) would be accepted by the `Claim` arm, which validates only `stack_depth`
/// against `stack_max_depth` and has no way to see the prerequisite's row.
pub fn claim_refusal_for_stale_stack(stack: &Stack, prereqs: &[LifecycleRow]) -> Option<Refusal> {
    stale_stack_refusal(stack, prereqs)
}

/// A REWORK claim on the stack the gate already went red on repeats the red; the `Claim`
/// arm refuses it and every counter of claimable work must agree.
pub fn rework_claim_stack_unchanged(
    recorded: &Stack,
    reason: Option<&str>,
    proposed: &Stack,
) -> bool {
    !proposed.is_empty()
        && proposed == recorded
        && reason.is_some_and(|r| GateRedReason::from_str(r).is_some())
}

/// One legal move of the bead machine: `event` takes a row in `from` to `to`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub struct LegalEdge {
    pub from: BeadState,
    pub event: &'static str,
    pub to: BeadState,
}

/// The event's name as `event.event` logs it (the serde variant tag). Exhaustive, so a new
/// variant does not compile until it is named here and its probes added to [`edge_probes`].
fn kind_name(kind: &BeadEventKind) -> &'static str {
    match kind {
        BeadEventKind::Claim { .. } => "Claim",
        BeadEventKind::Release => "Release",
        BeadEventKind::HolderDead => "HolderDead",
        BeadEventKind::Submit { .. } => "Submit",
        BeadEventKind::Rejected { .. } => "Rejected",
        BeadEventKind::Done { .. } => "Done",
        BeadEventKind::GatePass { .. } => "GatePass",
        BeadEventKind::GateRed { .. } => "GateRed",
        BeadEventKind::Reopened { .. } => "Reopened",
        BeadEventKind::Rejudged { .. } => "Rejudged",
        BeadEventKind::RejudgeRed { .. } => "RejudgeRed",
        BeadEventKind::GateInfra { .. } => "GateInfra",
        BeadEventKind::GateNothing { .. } => "GateNothing",
        BeadEventKind::Deliver => "Deliver",
        BeadEventKind::Delivered { .. } => "Delivered",
        BeadEventKind::Returned { .. } => "Returned",
        BeadEventKind::Requeued { .. } => "Requeued",
        BeadEventKind::ContentOnBase { .. } => "ContentOnBase",
        BeadEventKind::Supersede { .. } => "Supersede",
        BeadEventKind::Drop { .. } => "Drop",
        BeadEventKind::Retire { .. } => "Retire",
        BeadEventKind::Hold { .. } => "Hold",
        BeadEventKind::Unhold { .. } => "Unhold",
        BeadEventKind::Reply { .. } => "Reply",
        BeadEventKind::AskWithdrawn => "AskWithdrawn",
        BeadEventKind::Renew { .. } => "Renew",
        BeadEventKind::Phase { .. } => "Phase",
        BeadEventKind::Disposition { .. } => "Disposition",
        BeadEventKind::Express => "Express",
        BeadEventKind::Unexpress => "Unexpress",
        BeadEventKind::Sifted { .. } => "Sifted",
        BeadEventKind::Restack { .. } => "Restack",
        BeadEventKind::StackOn { .. } => "StackOn",
        BeadEventKind::Unstack { .. } => "Unstack",
        BeadEventKind::BaseWithdrawn { .. } => "BaseWithdrawn",
        BeadEventKind::Absolve { .. } => "Absolve",
        BeadEventKind::Resubmit { .. } => "Resubmit",
        BeadEventKind::Reverted { .. } => "Reverted",
        BeadEventKind::Unlanded { .. } => "Unlanded",
        BeadEventKind::StartOver { .. } => "StartOver",
        BeadEventKind::Promote => "Promote",
        BeadEventKind::Takeover { .. } => "Takeover",
        BeadEventKind::TakeoverEnd { .. } => "TakeoverEnd",
        BeadEventKind::AwaitMatch { .. } => "AwaitMatch",
        BeadEventKind::Matched { .. } => "Matched",
    }
}

const TIP: &str = "1111111111111111111111111111111111111111";
const OTHER_TIP: &str = "2222222222222222222222222222222222222222";

/// The probe events: one per variant, plus the variants whose target depends on the evidence
/// (`Requeued` with the row's tip or another).
fn edge_probes() -> Vec<BeadEventKind> {
    vec![
        BeadEventKind::Claim {
            holder: "h".into(),
            lease_until: 1,
            stack: Stack::new(),
            stack_depth: 0,
            stack_max_depth: 4,
            persona: None,
            directed: None,
            account: None,
            launch: None,
        },
        BeadEventKind::Release,
        BeadEventKind::HolderDead,
        BeadEventKind::Submit { tip: TIP.into() },
        BeadEventKind::Submit {
            tip: OTHER_TIP.into(),
        },
        BeadEventKind::Done {
            delivers: "d".into(),
        },
        BeadEventKind::GatePass {
            tip: TIP.into(),
            gate_key: "k".into(),
        },
        BeadEventKind::GateRed {
            tip: TIP.into(),
            reason: GateRedReason::SuitesFailed,
            step: None,
            message: None,
            deny: None,
            run_started: None,
        },
        BeadEventKind::Reopened {
            tip: TIP.into(),
            cause: "probe".into(),
            bars_tip: false,
        },
        BeadEventKind::Rejudged { tip: TIP.into() },
        BeadEventKind::RejudgeRed {
            tip: TIP.into(),
            reason: GateRedReason::SuitesFailed,
            step: None,
            message: None,
            deny: Some("probe".into()),
        },
        BeadEventKind::GateInfra { tip: TIP.into() },
        BeadEventKind::GateNothing { tip: TIP.into() },
        BeadEventKind::Deliver,
        BeadEventKind::Delivered {
            merge_sha: "s".into(),
            proof: "p".into(),
        },
        BeadEventKind::Returned {
            reason: ReturnedReason::PushRejected,
        },
        BeadEventKind::Requeued {
            tip: TIP.into(),
            red: false,
            cause: None,
        },
        BeadEventKind::Requeued {
            tip: OTHER_TIP.into(),
            red: false,
            cause: None,
        },
        BeadEventKind::ContentOnBase { proof: "p".into() },
        BeadEventKind::Supersede { by: "sp-2".into() },
        BeadEventKind::Drop {
            reason: DropReason::Unwanted,
        },
        BeadEventKind::Retire { why: "w".into() },
        BeadEventKind::Hold {
            kind: HoldKind::Poison,
            cause: HoldCause::AttemptsExhausted,
            detail: None,
        },
        BeadEventKind::Unhold {
            kind: HoldKind::Poison,
            break_glass: BreakGlass::default(),
        },
        BeadEventKind::Renew { lease_until: 2 },
        BeadEventKind::Phase {
            phase: DwarfPhase::Building,
        },
        BeadEventKind::Disposition {
            status: DispositionStatus::Slain,
            note: "n".into(),
        },
        BeadEventKind::Express,
        BeadEventKind::Unexpress,
        BeadEventKind::Sifted { tip: TIP.into() },
        BeadEventKind::Restack {
            tip: TIP.into(),
            stack: Stack::from([("sp-base".to_string(), "t0".to_string())]),
            stack_depth: 1,
        },
        BeadEventKind::StackOn {
            stack: Stack::from([("sp-base".to_string(), "t0".to_string())]),
            stack_depth: 1,
            stack_max_depth: 4,
        },
        BeadEventKind::Unstack {
            stack: Stack::new(),
            stack_depth: 0,
        },
        BeadEventKind::Rejected {
            tip: TIP.into(),
            check: "probe".into(),
            message: None,
            output_ref: None,
        },
        BeadEventKind::BaseWithdrawn {
            prereq: "sp-base".into(),
            tip: "t0".into(),
        },
        BeadEventKind::Absolve {
            tip: TIP.into(),
            break_glass: BreakGlass::default(),
        },
        BeadEventKind::Resubmit {
            tip: TIP.into(),
            break_glass: BreakGlass {
                reason: "r".into(),
                evidence: "e".into(),
                evidence_tip: TIP.into(),
            },
        },
        BeadEventKind::Reverted {
            revert_sha: TIP.into(),
            tip: OTHER_TIP.into(),
            break_glass: BreakGlass {
                reason: "r".into(),
                evidence: "e".into(),
                evidence_tip: TIP.into(),
            },
        },
        BeadEventKind::Unlanded {
            break_glass: BreakGlass {
                reason: "r".into(),
                evidence: "e".into(),
                evidence_tip: TIP.into(),
            },
        },
        BeadEventKind::Promote,
        BeadEventKind::Takeover {
            by: "op".into(),
            owner: "o".into(),
        },
        BeadEventKind::TakeoverEnd { owner: "o".into() },
        BeadEventKind::AwaitMatch { required: true },
        BeadEventKind::Matched { tip: TIP.into() },
    ]
}

/// Every event name the machine has: the probes' and the two no probe moves a row with.
pub fn event_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = Vec::new();
    for name in edge_probes()
        .iter()
        .map(kind_name)
        .chain(["Reply", "AskWithdrawn"])
    {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// Every `(state, event, to)` the machine accepts that moves a row to a different state,
/// read by applying each probe to each state through [`apply`] — so a drawn graph is the code's
/// own table. A move whose target depends on the row's holds, stack or reason is found only
/// for the row shapes probed.
pub fn legal_edges() -> Vec<LegalEdge> {
    let states = [
        BeadState::Open,
        BeadState::Ready,
        BeadState::Working,
        BeadState::Submitted,
        BeadState::Certified,
        BeadState::InDelivery,
        BeadState::Rework,
        BeadState::Landed,
        BeadState::Superseded,
        BeadState::Dropped,
        BeadState::Done,
    ];
    let mut edges = BTreeSet::new();
    for state in states {
        let content_only = format!("{}{TIP}", CONTENT_PROOFS[0]);
        for (tip, reason) in [
            (Some(TIP), None),
            (Some(TIP), Some(FROM_SUBMITTED)),
            (None, Some(content_only.as_str())),
        ] {
            if tip.is_none() && state != BeadState::Landed {
                continue;
            }
            let mut row = LifecycleRow::filed("sp-edge");
            row.state = state;
            row.tip = tip.map(String::from);
            row.gate_key = Some("k".into());
            row.holder = Some("h".into());
            row.lease_until = Some(1);
            row.reason = reason.map(String::from);
            row.red_deny = (state == BeadState::Rework).then(|| "d".to_string());
            for kind in edge_probes() {
                let ev = BeadEvent {
                    expect: state,
                    version: row.version,
                    kind,
                    actor: "h".into(),
                    at: Some(0),
                };
                let out = apply(&row, &ev);
                if out.applied && out.row.state != state {
                    edges.insert(LegalEdge {
                        from: state,
                        event: kind_name(&ev.kind),
                        to: out.row.state,
                    });
                }
            }
        }
    }
    edges.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(state: BeadState) -> LifecycleRow {
        let mut r = LifecycleRow::filed("sp-test");
        r.state = state;
        r
    }

    fn ev(expect: BeadState, version: Version, kind: BeadEventKind) -> BeadEvent {
        BeadEvent {
            expect,
            version,
            kind,
            actor: "test".into(),
            at: None,
        }
    }

    #[test_id(t4wq8nf)]
    #[test]
    fn starting_over_returns_live_work_to_ready_keeping_holds_and_charging_nothing() {
        let why = || BeadEventKind::StartOver { why: "gone".into() };
        for state in ALL_STATES.into_iter().filter(|s| !s.is_terminal()) {
            if state == BeadState::Open {
                continue;
            }
            let mut r = row(state);
            r.tip = Some(TIP.into());
            r.holds.insert(HoldKind::Manual);
            r.takeover = Some(Takeover {
                by: "c".into(),
                owner: "o".into(),
            });
            r.persona = Some(BUILDER_PERSONA.into());
            r.builder_claims = 1;
            r.sessions = 1;
            let out = apply(&r, &ev(state, 0, why()));
            assert!(out.applied, "{state:?}");
            assert_eq!((out.row.state, &out.row.tip), (BeadState::Ready, &None));
            assert_eq!((&out.row.holds, &out.row.takeover), (&r.holds, &r.takeover));
            let charged = if state == BeadState::Working { 0 } else { 1 };
            assert_eq!(out.row.builder_claims, charged, "{state:?}");
            assert!(out.row.session_ends.is_empty(), "{state:?}");
        }
        for state in ALL_STATES.into_iter().filter(|s| s.is_terminal()) {
            assert!(
                !apply(&row(state), &ev(state, 0, why())).applied,
                "{state:?}"
            );
        }
        let open = ev(BeadState::Open, 0, why());
        assert!(!apply(&row(BeadState::Open), &open).applied);
    }

    // Every (state, event-kind) pair, exhaustively, so a variant added to either enum
    // without a line added here is caught by a failing test, not just by the compiler.
    const ALL_STATES: [BeadState; 10] = [
        BeadState::Ready,
        BeadState::Working,
        BeadState::Submitted,
        BeadState::Certified,
        BeadState::InDelivery,
        BeadState::Rework,
        BeadState::Landed,
        BeadState::Superseded,
        BeadState::Dropped,
        BeadState::Done,
    ];

    fn red_row(deny: Option<&str>) -> LifecycleRow {
        let mut r = row(BeadState::Submitted);
        r.tip = Some(TIP.into());
        let red = BeadEventKind::GateRed {
            tip: TIP.into(),
            reason: GateRedReason::SuitesFailed,
            step: None,
            message: None,
            deny: deny.map(String::from),
            run_started: None,
        };
        apply(&r, &ev(BeadState::Submitted, r.version, red)).row
    }

    fn send(r: &LifecycleRow, kind: BeadEventKind) -> Outcome<LifecycleRow> {
        apply(r, &ev(r.state, r.version, kind))
    }

    fn red_again(deny: &str) -> BeadEventKind {
        BeadEventKind::RejudgeRed {
            tip: TIP.into(),
            reason: GateRedReason::Syntax,
            step: None,
            message: None,
            deny: Some(deny.into()),
        }
    }

    fn claim() -> BeadEventKind {
        BeadEventKind::Claim {
            holder: "h".into(),
            lease_until: 1,
            stack: Stack::new(),
            stack_depth: 0,
            stack_max_depth: 4,
            persona: None,
            directed: None,
            account: None,
            launch: None,
        }
    }

    #[test_id(txzek00)]
    #[test]
    fn a_landing_proof_names_its_commit_only_in_the_forms_that_prove_one() {
        let sha = "a".repeat(40);
        for reason in [
            format!("merge-tree:{sha}"),
            format!("ancestry:{sha}"),
            format!("landed:{sha}"),
            format!("settle-landed:{sha} ancestor-of:local/main@{sha}"),
            format!("integration:sp-x@{sha}"),
        ] {
            assert_eq!(proof_commit(&reason), Some(sha.as_str()), "{reason}");
        }
        for reason in [
            "merge-tree:abc".to_string(),
            "landed:unknown".to_string(),
            format!("ungated:who:why:evidence={sha}"),
            sha.clone(),
        ] {
            assert_eq!(proof_commit(&reason), None, "{reason}");
        }
    }

    #[test_id(tkuhzjv)]
    #[test]
    fn a_rejudged_red_tip_goes_back_to_submitted_with_the_red_withdrawn() {
        let r = red_row(Some("d1"));
        assert_eq!(
            (r.state, r.red_deny.as_deref(), r.ejected_red_tip.as_deref()),
            (BeadState::Rework, Some("d1"), Some(TIP))
        );
        let out = send(&r, BeadEventKind::Rejudged { tip: TIP.into() });
        assert!(out.applied);
        assert_eq!(
            (
                out.row.state,
                out.row.red_deny,
                out.row.ejected_red_tip,
                out.row.tip.as_deref()
            ),
            (BeadState::Submitted, None, None, Some(TIP))
        );
    }

    #[test_id(tscenpz)]
    #[test]
    fn a_second_red_stays_rework_and_records_the_new_deny_list_but_never_the_same_one() {
        let r = red_row(Some("d1"));
        assert!(
            !send(&r, red_again("d1")).applied,
            "the same inputs are not judged twice"
        );
        let out = send(&r, red_again("d2"));
        assert!(out.applied);
        assert_eq!(
            (
                out.row.state,
                out.row.red_deny.as_deref(),
                out.row.reason.as_deref()
            ),
            (BeadState::Rework, Some("d2"), Some("syntax"))
        );
    }

    #[test_id(tosoxip)]
    #[test]
    fn a_rejudge_records_nothing_on_a_claimed_row_another_tip_or_a_red_no_deny_list_shaped() {
        let claimed = send(&red_row(Some("d1")), claim()).row;
        let moved = BeadEventKind::Rejudged {
            tip: OTHER_TIP.into(),
        };
        for (r, kind) in [
            (claimed.clone(), BeadEventKind::Rejudged { tip: TIP.into() }),
            (claimed, red_again("d2")),
            (red_row(Some("d1")), moved),
            (red_row(None), BeadEventKind::Rejudged { tip: TIP.into() }),
        ] {
            assert!(!send(&r, kind.clone()).applied, "{:?} {kind:?}", r.state);
        }
    }

    #[test_id(t0adjj9)]
    #[test]
    fn the_recorded_deny_list_survives_a_released_claim_and_no_other_way_back_to_rework() {
        let released = send(
            &send(&red_row(Some("d1")), claim()).row,
            BeadEventKind::Release,
        )
        .row;
        assert_eq!(released.red_deny.as_deref(), Some("d1"));
        let submitted = send(
            &send(&red_row(Some("d1")), claim()).row,
            BeadEventKind::Submit {
                tip: OTHER_TIP.into(),
            },
        )
        .row;
        assert_eq!(submitted.red_deny, None);
        let mut round = red_row(Some("d1"));
        round.state = BeadState::InDelivery;
        assert_eq!(
            send(
                &round,
                BeadEventKind::Returned {
                    reason: ReturnedReason::BatchEjectedRed
                }
            )
            .row
            .red_deny,
            None
        );
    }

    fn sample_kinds() -> Vec<BeadEventKind> {
        vec![
            BeadEventKind::Phase {
                phase: DwarfPhase::Session,
            },
            BeadEventKind::Disposition {
                status: DispositionStatus::Lapsed,
                note: "n".into(),
            },
            BeadEventKind::Express,
            BeadEventKind::Unexpress,
            BeadEventKind::Sifted {
                tip: "1111111111111111111111111111111111111111".into(),
            },
            BeadEventKind::Restack {
                tip: "1111111111111111111111111111111111111111".into(),
                stack: Stack::from([("sp-base".to_string(), "t0".to_string())]),
                stack_depth: 1,
            },
            BeadEventKind::StackOn {
                stack: Stack::from([("sp-base".to_string(), "t0".to_string())]),
                stack_depth: 1,
                stack_max_depth: 4,
            },
            BeadEventKind::Unstack {
                stack: Stack::new(),
                stack_depth: 0,
            },
            BeadEventKind::BaseWithdrawn {
                prereq: "sp-base".into(),
                tip: "t0".into(),
            },
            BeadEventKind::Absolve {
                tip: "1111111111111111111111111111111111111111".into(),
                break_glass: BreakGlass::default(),
            },
            BeadEventKind::Resubmit {
                tip: "1111111111111111111111111111111111111111".into(),
                break_glass: BreakGlass::default(),
            },
            BeadEventKind::Claim {
                holder: "h".into(),
                lease_until: 1,
                stack: Stack::new(),
                stack_depth: 0,
                stack_max_depth: 4,
                persona: None,
                directed: None,
                account: None,
                launch: None,
            },
            BeadEventKind::Release,
            BeadEventKind::HolderDead,
            BeadEventKind::Submit {
                tip: "1111111111111111111111111111111111111111".into(),
            },
            BeadEventKind::Done {
                delivers: "d".into(),
            },
            BeadEventKind::GatePass {
                tip: "1111111111111111111111111111111111111111".into(),
                gate_key: "k".into(),
            },
            BeadEventKind::GateRed {
                tip: "1111111111111111111111111111111111111111".into(),
                reason: GateRedReason::SuitesFailed,
                step: None,
                message: None,
                deny: None,
                run_started: None,
            },
            BeadEventKind::GateInfra {
                tip: "1111111111111111111111111111111111111111".into(),
            },
            BeadEventKind::GateNothing {
                tip: "1111111111111111111111111111111111111111".into(),
            },
            BeadEventKind::Deliver,
            BeadEventKind::Delivered {
                merge_sha: "s".into(),
                proof: "p".into(),
            },
            BeadEventKind::Returned {
                reason: ReturnedReason::PushRejected,
            },
            BeadEventKind::Requeued {
                tip: "1111111111111111111111111111111111111111".into(),
                red: false,
                cause: None,
            },
            BeadEventKind::ContentOnBase { proof: "p".into() },
            BeadEventKind::Supersede { by: "sp-2".into() },
            BeadEventKind::Drop {
                reason: DropReason::Unwanted,
            },
            BeadEventKind::Hold {
                kind: HoldKind::Poison,
                cause: HoldCause::AttemptsExhausted,
                detail: None,
            },
            BeadEventKind::Unhold {
                kind: HoldKind::Poison,
                break_glass: BreakGlass::default(),
            },
            BeadEventKind::Renew { lease_until: 2 },
            BeadEventKind::Reverted {
                revert_sha: "1111111111111111111111111111111111111111".into(),
                tip: "2222222222222222222222222222222222222222".into(),
                break_glass: BreakGlass::default(),
            },
            BeadEventKind::Unlanded {
                break_glass: BreakGlass::default(),
            },
            BeadEventKind::Promote,
            BeadEventKind::Takeover {
                by: "op".into(),
                owner: "o".into(),
            },
            BeadEventKind::TakeoverEnd { owner: "o".into() },
        ]
    }

    fn unland(g: BreakGlass) -> BeadEventKind {
        BeadEventKind::Unlanded { break_glass: g }
    }

    fn landed_by_content(tip: Option<&str>, reason: &str) -> LifecycleRow {
        let mut r = row(BeadState::Landed);
        r.tip = tip.map(String::from);
        r.reason = Some(reason.into());
        r
    }

    #[test_id(thyeb23)]
    #[test]
    fn a_landing_with_no_tip_of_its_own_is_returned_to_ready_with_its_reason_cleared() {
        let sha = OTHER_TIP;
        for (tip, proof) in [
            (None, format!("merge-tree:{sha}")),
            (Some("abc"), format!("merge-tree:{sha}")),
            (None, format!("ancestry:{sha}")),
            (None, format!("landed:{sha}")),
            (None, format!("integration:sp-i@{sha}")),
            (None, format!("settle-landed:{sha} ancestor-of:main@{sha}")),
            (None, "ungated:op:why:evidence=ran".into()),
        ] {
            let landed = landed_by_content(tip, &proof);
            let out = send(&landed, unland(bg(TIP)));
            assert!(out.applied, "{tip:?} {proof}: {:?}", out.refusal);
            assert_eq!(
                (out.row.state, out.row.version, out.row.tip, out.row.reason),
                (BeadState::Ready, landed.version + 1, None, None)
            );
        }
    }

    #[test_id(tm4dhpk)]
    #[test]
    fn unlanding_without_complete_provenance_is_refused_naming_what_is_missing() {
        let landed = landed_by_content(None, &format!("merge-tree:{OTHER_TIP}"));
        let no_why = BreakGlass {
            reason: " ".into(),
            ..bg(TIP)
        };
        let no_evidence = BreakGlass {
            evidence: String::new(),
            ..bg(TIP)
        };
        for (glass, actor, field) in [
            (bg(TIP), "", "actor"),
            (no_why, "op", "reason"),
            (no_evidence, "op", "evidence ("),
            (bg("abc"), "op", "landing-ref commit"),
            (BreakGlass::default(), "op", "reason"),
        ] {
            let mut e = ev(BeadState::Landed, landed.version, unland(glass));
            e.actor = actor.into();
            let out = apply(&landed, &e);
            assert!(
                matches!(&out.refusal, Some(Refusal::BreakGlassIncomplete { missing }) if missing.contains(field)),
                "{field}: {:?}",
                out.refusal
            );
            assert_eq!(out.row, landed);
        }
    }

    #[test_id(t1cbtph)]
    #[test]
    fn a_landing_that_carried_a_change_of_its_own_is_refused_naming_queue_revert() {
        let sha = OTHER_TIP.to_string();
        for landed in [
            landed_by_content(Some(TIP), &format!("merge-tree:{sha}")),
            landed_by_content(None, &sha),
            {
                let mut r = row(BeadState::Landed);
                r.tip = None;
                r
            },
        ] {
            let out = send(&landed, unland(bg(TIP)));
            let Some(Refusal::LandingStands { why, exit }) = &out.refusal else {
                panic!("{:?}: {:?}", landed.reason, out.refusal);
            };
            for part in ["queue revert sp-test", "--by", "--reason", "--round"] {
                assert!(exit.contains(part), "{why}: {exit}");
            }
            assert_eq!(out.row, landed);
        }
    }

    #[test_id(t20rr51)]
    #[test]
    fn only_a_landed_row_can_be_unlanded() {
        let ready = row(BeadState::Ready);
        let out = send(&ready, unland(bg(TIP)));
        assert!(
            matches!(out.refusal, Some(Refusal::IllegalTransition { .. })),
            "{:?}",
            out.refusal
        );
        for state in [BeadState::Dropped, BeadState::Superseded, BeadState::Done] {
            let mut r = row(state);
            r.reason = Some(format!("merge-tree:{OTHER_TIP}"));
            let out = send(&r, unland(bg(TIP)));
            assert!(
                matches!(out.refusal, Some(Refusal::Terminal { .. })),
                "{state:?}: {:?}",
                out.refusal
            );
        }
    }

    fn revert(revert_sha: &str, tip: &str, g: BreakGlass) -> BeadEventKind {
        BeadEventKind::Reverted {
            revert_sha: revert_sha.into(),
            tip: tip.into(),
            break_glass: g,
        }
    }

    #[test_id(tmnvdvu)]
    #[test]
    fn a_landed_row_reverted_returns_to_rework_at_the_new_tip_with_it_barred() {
        let (rv, tip) = (TIP, OTHER_TIP);
        let mut landed = row(BeadState::Landed);
        landed.tip = Some(TIP.into());
        landed.gate_key = Some("k".into());
        landed.session_ends.push(SessionEnd {
            claim: 1,
            left: "Done by dwarf".into(),
            back: None,
            at: None,
        });
        let mut e = ev(BeadState::Landed, landed.version, revert(rv, tip, bg(rv)));
        e.actor = "concierge".into();
        let out = apply(&landed, &e);
        assert!(out.applied, "{:?}", out.refusal);
        let r = out.row;
        assert_eq!(
            r.session_ends.last().and_then(|s| s.back.as_deref()),
            Some(format!("Reverted:{rv} by concierge").as_str())
        );
        assert_eq!(
            (
                r.state,
                r.tip.as_deref(),
                r.ejected_red_tip.as_deref(),
                r.gate_key.clone()
            ),
            (BeadState::Rework, Some(tip), Some(tip), None)
        );
        assert_eq!(
            (r.reason.as_deref(), r.version),
            (Some(format!("reverted:{rv}").as_str()), landed.version + 1)
        );

        let claim = BeadEventKind::Claim {
            holder: "h".into(),
            lease_until: 1,
            stack: Stack::new(),
            stack_depth: 0,
            stack_max_depth: 4,
            persona: None,
            directed: None,
            account: None,
            launch: None,
        };
        let working = apply(&r, &ev(BeadState::Rework, r.version, claim));
        assert!(working.applied, "{:?}", working.refusal);
        let submit = apply(
            &working.row,
            &ev(
                BeadState::Working,
                working.row.version,
                BeadEventKind::Submit { tip: tip.into() },
            ),
        );
        assert!(
            !submit.applied && matches!(submit.refusal, Some(Refusal::EjectedRedTip { .. })),
            "{:?}",
            submit.refusal
        );
    }

    #[test_id(tgvrif3)]
    #[test]
    fn revert_is_refused_without_complete_break_glass_or_off_landed() {
        let (rv, tip) = (TIP, OTHER_TIP);
        let mut landed = row(BeadState::Landed);
        landed.tip = Some(TIP.into());
        type Case = (
            BeadEventKind,
            &'static str,
            &'static str,
            fn(&Option<Refusal>) -> bool,
        );
        let cases: [Case; 6] = [
            (
                revert(
                    rv,
                    tip,
                    BreakGlass {
                        reason: String::new(),
                        ..bg(rv)
                    },
                ),
                "concierge",
                "empty reason",
                |r| matches!(r, Some(Refusal::BreakGlassIncomplete { .. })),
            ),
            (
                revert(
                    rv,
                    tip,
                    BreakGlass {
                        evidence: String::new(),
                        ..bg(rv)
                    },
                ),
                "concierge",
                "empty evidence",
                |r| matches!(r, Some(Refusal::BreakGlassIncomplete { .. })),
            ),
            (
                revert(rv, tip, bg(tip)),
                "concierge",
                "evidence tip is not the revert commit",
                |r| matches!(r, Some(Refusal::BreakGlassIncomplete { .. })),
            ),
            (revert(rv, tip, bg(rv)), "", "empty actor", |r| {
                matches!(r, Some(Refusal::BreakGlassIncomplete { .. }))
            }),
            (
                revert("abc", tip, bg("abc")),
                "concierge",
                "short revert sha",
                |r| matches!(r, Some(Refusal::MalformedTip { .. })),
            ),
            (revert(rv, "abc", bg(rv)), "concierge", "short tip", |r| {
                matches!(r, Some(Refusal::MalformedTip { .. }))
            }),
        ];
        for (kind, actor, why, expected) in cases {
            let mut e = ev(BeadState::Landed, landed.version, kind);
            e.actor = actor.into();
            let out = apply(&landed, &e);
            assert!(
                !out.applied && out.row == landed && expected(&out.refusal),
                "{why}: {:?}",
                out.refusal
            );
        }
        for state in ALL_STATES.into_iter().filter(|s| *s != BeadState::Landed) {
            let r = row(state);
            let mut e = ev(state, r.version, revert(rv, tip, bg(rv)));
            e.actor = "concierge".into();
            let out = apply(&r, &e);
            let right = if state.is_terminal() {
                matches!(out.refusal, Some(Refusal::Terminal { .. }))
            } else {
                matches!(out.refusal, Some(Refusal::IllegalTransition { .. }))
            };
            assert!(
                !out.applied && out.row == r && right,
                "{state:?}: {:?}",
                out.refusal
            );
        }
    }

    #[test_id(to9hu14)]
    #[test]
    fn builder_time_and_sessions_accumulate_over_entries_to_and_exits_from_working() {
        let tip = "1111111111111111111111111111111111111111";
        let claim = BeadEventKind::Claim {
            holder: "h".into(),
            lease_until: 1,
            stack: Stack::new(),
            stack_depth: 0,
            stack_max_depth: 4,
            persona: None,
            directed: None,
            account: None,
            launch: None,
        };
        let step = |r: &LifecycleRow, kind: BeadEventKind, at: i64| {
            let mut e = ev(r.state, r.version, kind);
            e.at = Some(at);
            e.actor = "h".into();
            let out = apply(r, &e);
            assert!(out.applied, "{:?}", out.refusal);
            out.row
        };
        let r = step(&row(BeadState::Ready), claim.clone(), 0);
        assert_eq!((r.sessions, r.worked_s), (1, 0));
        let r = step(&r, BeadEventKind::Renew { lease_until: 2 }, 600);
        assert_eq!(
            (r.sessions, r.worked_s),
            (1, 0),
            "a renewal is neither an entry nor an exit"
        );
        let r = step(&r, BeadEventKind::Submit { tip: tip.into() }, 17580);
        assert_eq!(
            (r.state, r.sessions, r.worked_s),
            (BeadState::Submitted, 1, 17580)
        );
        let r = step(
            &r,
            BeadEventKind::GateRed {
                tip: tip.into(),
                reason: GateRedReason::SuitesFailed,
                step: None,
                message: None,
                deny: None,
                run_started: None,
            },
            17600,
        );
        assert_eq!(
            (r.state, r.worked_s),
            (BeadState::Rework, 17580),
            "leaving a state other than WORKING adds nothing"
        );
        let r = step(&r, claim, 18120);
        assert_eq!((r.sessions, r.worked_s), (2, 17580));
    }

    fn builder_claim(persona: Option<&str>, directed: bool) -> BeadEventKind {
        let directed = directed.then(|| Direction {
            by: "op".into(),
            reason: "r".into(),
            previous_holder: None,
        });
        BeadEventKind::Claim {
            holder: "dwarf-a".into(),
            lease_until: 1,
            stack: Stack::new(),
            stack_depth: 0,
            stack_max_depth: 4,
            persona: persona.map(String::from),
            directed,
            account: None,
            launch: None,
        }
    }

    fn drive(r: &LifecycleRow, actor: &str, kind: BeadEventKind) -> LifecycleRow {
        let mut e = ev(r.state, r.version, kind);
        e.actor = actor.into();
        let out = apply(r, &e);
        assert!(out.applied, "{:?}", out.refusal);
        let mut row = out.row;
        row.version += 1;
        row
    }

    #[test_id(tsg4r7e)]
    #[test]
    fn a_builder_session_that_could_not_sign_in_is_neither_a_session_nor_a_claim() {
        let mut r = LifecycleRow::filed("sp-x");
        r = drive(&r, "dwarf-a", builder_claim(Some("builder"), false));
        r = drive(&r, "dwarf-a", BeadEventKind::Release);
        let before = (r.builder_claims, r.sessions, r.session_ends.len());
        r = drive(&r, "dwarf-b", builder_claim(Some("builder"), false));
        r = drive(
            &r,
            "dwarf-b",
            BeadEventKind::Disposition {
                status: DispositionStatus::SignIn,
                note: "agy:agy-home".into(),
            },
        );
        r = drive(&r, "dwarf-b", BeadEventKind::Release);
        assert_eq!(r.state, BeadState::Ready);
        assert_eq!((r.builder_claims, r.sessions, r.session_ends.len()), before);
    }

    #[test_id(tz787hn)]
    #[test]
    fn a_claim_whose_stack_could_not_be_built_is_not_counted() {
        let mut r = LifecycleRow::filed("sp-x");
        for _ in 0..3 {
            r = drive(&r, "dwarf-a", builder_claim(Some("builder"), false));
            r = drive(
                &r,
                "dwarf-a",
                BeadEventKind::Disposition {
                    status: DispositionStatus::Unbuilt,
                    note: "stack".into(),
                },
            );
            r = drive(&r, "dwarf-a", BeadEventKind::Release);
        }
        assert_eq!(
            (r.builder_claims, r.sessions, r.session_ends.len()),
            (0, 0, 0)
        );
    }

    #[test_id(tvuz0hw)]
    #[test]
    fn a_row_counts_builder_claims_and_keeps_how_each_builder_session_ended() {
        let tip = "1111111111111111111111111111111111111111";
        let red = |reason, step: Option<&str>| BeadEventKind::GateRed {
            tip: tip.into(),
            reason,
            step: step.map(String::from),
            message: Some("prose".into()),
            deny: None,
            run_started: None,
        };
        let submit = || BeadEventKind::Submit { tip: tip.into() };
        let mut r = LifecycleRow::filed("sp-x");
        r = drive(&r, "dwarf-a", builder_claim(Some("builder"), false));
        r = drive(&r, "dwarf-a", submit());
        r = drive(&r, "sift", red(GateRedReason::NoRebase, None));
        r = drive(&r, "dwarf-a", builder_claim(Some("builder"), true));
        r = drive(
            &r,
            "dwarf-a",
            BeadEventKind::Hold {
                kind: HoldKind::Ask,
                cause: HoldCause::OperatorQuestion,
                detail: Some("prose".into()),
            },
        );
        r = drive(&r, "dwarf-a", BeadEventKind::Release);
        r = drive(
            &r,
            "operator",
            BeadEventKind::Reply {
                message_id: "m1".into(),
            },
        );
        assert!(r.holds.is_empty());
        r = drive(&r, "dwarf-a", builder_claim(Some("builder"), false));
        r = drive(&r, "dwarf-a", submit());
        r = drive(&r, "gate", red(GateRedReason::SuitesFailed, Some("units")));
        r = drive(&r, "dwarf-a", builder_claim(Some("builder"), false));
        r = drive(
            &r,
            "sentinel",
            BeadEventKind::Disposition {
                status: DispositionStatus::Lapsed,
                note: "prose".into(),
            },
        );
        r = drive(&r, "sentinel", BeadEventKind::HolderDead);
        r = drive(&r, "queue", builder_claim(None, false));
        r = drive(&r, "queue", BeadEventKind::Release);
        assert_eq!((r.builder_claims, r.sessions), (4, 5));
        let ends: Vec<(&str, Option<&str>)> = r
            .session_ends
            .iter()
            .map(|e| (e.left.as_str(), e.back.as_deref()))
            .collect();
        assert_eq!(
            ends,
            vec![
                ("Submit by dwarf-a", Some("GateRed:no-rebase by sift")),
                ("Release+ask by dwarf-a", None),
                (
                    "Submit by dwarf-a",
                    Some("GateRed:suites-failed@units by gate")
                ),
                ("HolderDead/lapsed by sentinel", None),
            ]
        );
        assert_eq!(
            r.session_ends.iter().map(|e| e.claim).collect::<Vec<_>>(),
            vec![1, 2, 3, 4]
        );
    }

    #[test_id(t8a7ukb)]
    #[test]
    fn a_reopen_records_its_cause_as_why_the_builders_submit_came_back() {
        let tip = "1111111111111111111111111111111111111111";
        let mut r = LifecycleRow::filed("sp-x");
        r = drive(&r, "dwarf-a", builder_claim(Some("builder"), false));
        r = drive(&r, "dwarf-a", BeadEventKind::Submit { tip: tip.into() });
        let reopened = BeadEventKind::Reopened {
            tip: tip.into(),
            cause: "rebase-conflict".into(),
            bars_tip: false,
        };
        r = drive(&r, "queue", reopened);
        assert_eq!(
            r.session_ends[0].back.as_deref(),
            Some("Reopened:rebase-conflict by queue")
        );
    }

    #[test_id(tm3k9qe)]
    #[test]
    fn a_row_keeps_only_the_newest_eight_builder_session_ends() {
        let mut r = LifecycleRow::filed("sp-x");
        for _ in 0..10 {
            r = drive(&r, "dwarf-a", builder_claim(Some("builder"), false));
            r = drive(&r, "dwarf-a", BeadEventKind::Release);
        }
        assert_eq!(r.builder_claims, 10);
        assert_eq!(r.session_ends.len(), SESSION_ENDS_KEPT);
        assert_eq!(r.session_ends.first().map(|e| e.claim), Some(3));
        assert_eq!(r.session_ends.last().map(|e| e.claim), Some(10));
    }

    #[test_id(tq8d2fn)]
    #[test]
    fn a_record_stored_before_builder_history_reads_as_zero_and_empty() {
        let mut v = serde_json::to_value(LifecycleRow::filed("sp-x")).unwrap();
        let o = v.as_object_mut().unwrap();
        o.remove("builder_claims");
        o.remove("session_ends");
        let r: LifecycleRow = serde_json::from_value(v).unwrap();
        assert_eq!((r.builder_claims, r.session_ends.len()), (0, 0));
    }

    #[test_id(tzkzrig)]
    #[test]
    fn a_session_with_no_recorded_start_or_a_backwards_clock_adds_no_builder_time() {
        let submit = |r: &LifecycleRow, at: Option<i64>| {
            let mut e = ev(
                BeadState::Working,
                r.version,
                BeadEventKind::Submit {
                    tip: "1111111111111111111111111111111111111111".into(),
                },
            );
            e.actor = "h".into();
            e.at = at;
            apply(r, &e).row
        };
        let mut r = row(BeadState::Working);
        r.holder = Some("h".into());
        r.worked_s = 50;
        assert_eq!(submit(&r, Some(10)).worked_s, 50, "no since");
        r.since = Some(100);
        assert_eq!(submit(&r, None).worked_s, 50, "no event time");
        assert_eq!(
            submit(&r, Some(40)).worked_s,
            50,
            "a backwards clock clamps to zero"
        );
    }

    #[test_id(tuh9w2k)]
    #[test]
    fn lifting_a_manual_hold_stamps_when_it_was_lifted() {
        let mut r = row(BeadState::Ready);
        r.holds.insert(HoldKind::Manual);
        let mut e = ev(
            BeadState::Ready,
            r.version,
            BeadEventKind::Unhold {
                kind: HoldKind::Manual,
                break_glass: BreakGlass::default(),
            },
        );
        e.at = Some(91);
        let out = apply(&r, &e);
        assert!(out.applied, "{:?}", out.refusal);
        assert_eq!(out.row.unheld_at, Some(91));
    }

    #[test_id(tjnf7cv)]
    #[test]
    fn a_landing_wait_starts_at_submitted_and_keeps_that_start_until_the_row_stops_waiting() {
        let at = |r: &LifecycleRow, at: i64, kind: BeadEventKind| {
            let mut e = ev(r.state, r.version, kind);
            e.at = Some(at);
            let out = apply(r, &e);
            assert!(out.applied, "{:?}", out.refusal);
            out.row
        };
        let mut r = row(BeadState::Working);
        r.tip = Some(TIP.into());
        r.holder = Some("test".into());
        let submitted = at(&r, 10, BeadEventKind::Submit { tip: TIP.into() });
        let certified = at(
            &submitted,
            20,
            BeadEventKind::GatePass {
                tip: TIP.into(),
                gate_key: "k".into(),
            },
        );
        let delivering = at(&certified, 30, BeadEventKind::Deliver);
        let requeued = at(
            &delivering,
            40,
            BeadEventKind::Requeued {
                tip: TIP.into(),
                red: false,
                cause: None,
            },
        );
        for r in [&submitted, &certified, &delivering, &requeued] {
            assert_eq!(r.waiting_since, Some(10), "{:?}", r.state);
        }
        let back = at(
            &delivering,
            50,
            BeadEventKind::Returned {
                reason: ReturnedReason::BatchEjectedRed,
            },
        );
        assert_eq!((back.state, back.waiting_since), (BeadState::Rework, None));

        let mut legacy = row(BeadState::Submitted);
        legacy.tip = Some(TIP.into());
        legacy.since = Some(5);
        let moved = at(
            &legacy,
            60,
            BeadEventKind::GatePass {
                tip: TIP.into(),
                gate_key: "k".into(),
            },
        );
        assert_eq!(moved.waiting_since, Some(5));
    }

    #[test_id(t63ftvu)]
    #[test]
    fn since_is_stamped_on_every_state_change_and_not_on_a_move_within_a_state() {
        let mut r = row(BeadState::InDelivery);
        r.tip = Some("t".into());
        r.gate_key = Some("k".into());
        let mut e = ev(
            BeadState::InDelivery,
            r.version,
            BeadEventKind::Requeued {
                tip: "t".into(),
                red: false,
                cause: None,
            },
        );
        e.at = Some(77);
        let out = apply(&r, &e);
        assert_eq!(
            (out.row.state, out.row.since),
            (BeadState::Certified, Some(77))
        );

        let mut e = ev(
            BeadState::InDelivery,
            r.version,
            BeadEventKind::Delivered {
                merge_sha: "m".into(),
                proof: "p".into(),
            },
        );
        e.at = Some(88);
        let out = apply(&r, &e);
        assert_eq!(
            (out.row.state, out.row.since),
            (BeadState::Landed, Some(88))
        );

        let mut r = row(BeadState::InDelivery);
        r.tip = Some("t".into());
        let mut e = ev(
            BeadState::InDelivery,
            r.version,
            BeadEventKind::Requeued {
                tip: "other".into(),
                red: false,
                cause: None,
            },
        );
        e.at = Some(99);
        let out = apply(&r, &e);
        assert_eq!(
            (out.row.state, out.row.since),
            (BeadState::Submitted, Some(99))
        );

        let mut r = row(BeadState::Working);
        r.since = Some(5);
        let mut e = ev(
            BeadState::Working,
            r.version,
            BeadEventKind::Renew { lease_until: 2 },
        );
        e.at = Some(123);
        let out = apply(&r, &e);
        assert_eq!(
            (out.row.state, out.row.since),
            (BeadState::Working, Some(5))
        );
    }

    #[test_id(tajnhsm)]
    #[test]
    fn legal_edges_are_the_machines_own_moves() {
        let edges = legal_edges();
        let has = |f: BeadState, e: &str, t: BeadState| {
            edges
                .iter()
                .any(|x| x.from == f && x.event == e && x.to == t)
        };
        assert!(has(BeadState::Ready, "Claim", BeadState::Working));
        assert!(has(BeadState::Submitted, "GatePass", BeadState::Certified));
        assert!(has(BeadState::InDelivery, "Requeued", BeadState::Certified));
        assert!(has(BeadState::InDelivery, "Requeued", BeadState::Submitted));
        assert!(has(BeadState::InDelivery, "Returned", BeadState::Rework));
        assert!(
            !has(BeadState::Ready, "Renew", BeadState::Ready),
            "a move that stays put is not an edge"
        );
        assert!(
            edges.iter().all(|e| !e.from.is_terminal()
                || (e.from == BeadState::Landed && matches!(e.event, "Reverted" | "Unlanded"))),
            "the exits from a terminal state are a revert and the return of a false landing"
        );
        assert!(has(BeadState::Landed, "Reverted", BeadState::Rework));
        assert!(has(BeadState::Landed, "Unlanded", BeadState::Ready));
        assert!(edges.iter().all(|e| e.from != e.to));
        assert!(has(BeadState::Open, "Promote", BeadState::Ready));
        assert!(has(BeadState::Working, "Submit", BeadState::Submitted));
        assert!(has(BeadState::Ready, "Resubmit", BeadState::Submitted));
        assert!(has(BeadState::Certified, "Restack", BeadState::Submitted));
        assert!(has(BeadState::Certified, "Submit", BeadState::Submitted));
    }

    #[test_id(tw0s03o)]
    #[test]
    fn promote_takes_an_open_record_to_ready_and_no_other_state_anywhere() {
        let out = apply(
            &row(BeadState::Open),
            &ev(BeadState::Open, 0, BeadEventKind::Promote),
        );
        assert!(out.applied);
        assert_eq!((out.row.state, out.row.version), (BeadState::Ready, 1));
        for &state in &ALL_STATES {
            let out = apply(&row(state), &ev(state, 0, BeadEventKind::Promote));
            assert!(!out.applied, "{state:?} took a Promote");
            assert_eq!(out.row.state, state);
        }
    }

    #[test_id(tlf5pk9)]
    #[test]
    fn event_names_hold_every_variant_once_under_its_serde_tag() {
        let names = event_names();
        assert_eq!(
            names.iter().collect::<BTreeSet<_>>().len(),
            names.len(),
            "{names:?}"
        );
        for kind in edge_probes() {
            assert!(names.contains(&kind_name(&kind)));
        }
        for kind in [
            BeadEventKind::Reply {
                message_id: "m".into(),
            },
            BeadEventKind::AskWithdrawn,
        ] {
            assert!(names.contains(&kind_name(&kind)));
        }
    }

    #[test_id(tjch6s6)]
    #[test]
    fn every_probe_is_named_as_its_serde_tag() {
        for kind in edge_probes() {
            let tag = serde_json::to_value(&kind).unwrap();
            let tag = tag
                .as_str()
                .map(str::to_string)
                .or_else(|| tag.as_object().and_then(|o| o.keys().next().cloned()))
                .unwrap();
            assert_eq!(kind_name(&kind), tag);
        }
    }

    #[test_id(th7hy9o)]
    #[test]
    fn every_state_event_pair_has_an_explicit_outcome() {
        for &state in &ALL_STATES {
            for kind in sample_kinds() {
                let mut r = row(state);
                r.tip = Some("1111111111111111111111111111111111111111".into());
                let e = ev(state, r.version, kind);
                // Must not panic, and must return a well-formed outcome either way.
                let out = apply(&r, &e);
                if out.applied {
                    assert_eq!(
                        out.row.version,
                        r.version + 1,
                        "{state:?} applied but version did not advance"
                    );
                } else {
                    assert_eq!(out.row, r, "a refusal must not mutate the row");
                    assert!(out.refusal.is_some());
                }
            }
        }
    }

    fn bg(tip: &str) -> BreakGlass {
        BreakGlass {
            reason: "hand-mended".into(),
            evidence: "npm test 101/0".into(),
            evidence_tip: tip.into(),
        }
    }

    #[test_id(to2h0xk)]
    #[test]
    fn a_terminal_transition_clears_every_hold() {
        let sets = [
            vec![HoldKind::Manual],
            vec![HoldKind::Wait, HoldKind::Manual],
            vec![HoldKind::Poison],
        ];
        let drop = || BeadEventKind::Drop {
            reason: DropReason::Unwanted,
        };
        let cob = || BeadEventKind::ContentOnBase { proof: "p".into() };
        let cases: Vec<(BeadState, BeadEventKind)> = vec![
            (BeadState::Ready, drop()),
            (BeadState::Working, drop()),
            (BeadState::Rework, drop()),
            (
                BeadState::Ready,
                BeadEventKind::Supersede { by: "sp-99".into() },
            ),
            (BeadState::Ready, cob()),
            (BeadState::Certified, cob()),
            (
                BeadState::InDelivery,
                BeadEventKind::Delivered {
                    merge_sha: "s".into(),
                    proof: "p".into(),
                },
            ),
        ];
        for holds in &sets {
            for (state, kind) in &cases {
                let mut r = row(*state);
                r.holds = holds.iter().copied().collect();
                let out = apply(&r, &ev(*state, 0, kind.clone()));
                assert!(
                    out.applied && out.row.holds.is_empty(),
                    "{state:?} {kind:?} {holds:?}: {:?} {:?}",
                    out.refusal,
                    out.row.holds
                );
            }
        }
    }

    #[test_id(t48a2ju)]
    #[test]
    fn a_result_owed_hold_stands_while_working_and_goes_when_the_row_leaves_working() {
        let mut r = row(BeadState::Working);
        r.holds.insert(HoldKind::ResultOwed);
        let renewed = apply(&r, &ev(BeadState::Working, 0, BeadEventKind::Release));
        assert!(renewed.applied, "{:?}", renewed.refusal);
        assert_ne!(renewed.row.state, BeadState::Working);
        assert!(!renewed.row.holds.contains(&HoldKind::ResultOwed));
        assert_eq!(
            HoldKind::from_str("result-owed"),
            Some(HoldKind::ResultOwed)
        );
    }

    #[test_id(ts27urm)]
    #[test]
    fn holds_survive_a_non_terminal_move_and_an_ask_still_refuses_drop() {
        let mut r = row(BeadState::Ready);
        r.holds.insert(HoldKind::Manual);
        let out = apply(&r, &ev(BeadState::Ready, 0, BeadEventKind::Express));
        assert!(out.applied, "{:?}", out.refusal);
        assert!(out.row.holds.contains(&HoldKind::Manual));

        let mut a = row(BeadState::Ready);
        a.holds.insert(HoldKind::Ask);
        let out = apply(
            &a,
            &ev(
                BeadState::Ready,
                0,
                BeadEventKind::Drop {
                    reason: DropReason::Unwanted,
                },
            ),
        );
        assert!(
            !out.applied && matches!(out.refusal, Some(Refusal::AwaitingReply { .. })),
            "{:?}",
            out.refusal
        );
    }

    #[test_id(tqcucvp)]
    #[test]
    fn a_manually_held_rework_row_is_resubmitted_to_submitted_and_no_other_is() {
        let tip = "2222222222222222222222222222222222222222";
        let kind = || BeadEventKind::Resubmit {
            tip: tip.into(),
            break_glass: bg(tip),
        };
        let mut held = row(BeadState::Rework);
        held.holds.insert(HoldKind::Manual);
        held.gate_key = Some("k".into());
        let out = apply(&held, &ev(BeadState::Rework, 0, kind()));
        assert!(out.applied, "{:?}", out.refusal);
        assert_eq!(
            (
                out.row.state,
                out.row.tip.as_deref(),
                out.row.gate_key.clone()
            ),
            (BeadState::Submitted, Some(tip), None)
        );
        let stamp = out.row.reason.unwrap_or_default();
        assert!(
            stamp.contains("break_glass=true")
                && stamp.contains("npm test 101/0")
                && stamp.contains(tip),
            "{stamp}"
        );

        let unheld = row(BeadState::Rework);
        let out = apply(&unheld, &ev(BeadState::Rework, 0, kind()));
        assert!(
            !out.applied && out.refusal == Some(Refusal::NotManuallyHeld),
            "{:?}",
            out.refusal
        );

        for state in ALL_STATES.into_iter().filter(|s| {
            !matches!(
                s,
                BeadState::Rework | BeadState::Ready | BeadState::Submitted
            )
        }) {
            let mut r = row(state);
            r.holds.insert(HoldKind::Manual);
            assert!(!apply(&r, &ev(state, 0, kind())).applied, "{state:?}");
        }
        let mut live = row(BeadState::Working);
        live.holder = Some("dwarf-7".into());
        assert!(
            !apply(&live, &ev(BeadState::Working, 0, kind())).applied,
            "a live holder is never raced"
        );

        let ready = apply(&row(BeadState::Ready), &ev(BeadState::Ready, 0, kind()));
        assert!(ready.applied, "{:?}", ready.refusal);
        assert_eq!(
            (
                ready.row.state,
                ready.row.tip.as_deref(),
                ready.row.gate_key.clone()
            ),
            (BeadState::Submitted, Some(tip), None)
        );
        let mut waiting = row(BeadState::Ready);
        waiting.holds.insert(HoldKind::Wait);
        assert!(
            !apply(&waiting, &ev(BeadState::Ready, 0, kind())).applied,
            "a READY bead waiting on a prerequisite is not re-tipped"
        );

        let bad = apply(
            &held,
            &ev(
                BeadState::Rework,
                0,
                BeadEventKind::Resubmit {
                    tip: "abc".into(),
                    break_glass: bg("abc"),
                },
            ),
        );
        assert!(matches!(bad.refusal, Some(Refusal::MalformedTip { .. })));
    }

    #[test_id(tdbhr3d)]
    #[test]
    fn a_submitted_row_is_retipped_by_a_resubmit_that_carries_its_provenance() {
        let old = "1111111111111111111111111111111111111111";
        let tip = "2222222222222222222222222222222222222222";
        let mut sub = row(BeadState::Submitted);
        sub.tip = Some(old.into());
        sub.gate_key = Some("k".into());
        let kind = |g: BreakGlass| BeadEventKind::Resubmit {
            tip: tip.into(),
            break_glass: g,
        };

        let out = apply(&sub, &ev(BeadState::Submitted, 0, kind(bg(tip))));
        assert!(out.applied, "{:?}", out.refusal);
        assert_eq!(
            (
                out.row.state,
                out.row.tip.as_deref(),
                out.row.gate_key.clone()
            ),
            (BeadState::Submitted, Some(tip), None)
        );
        let stamp = out.row.reason.clone().unwrap_or_default();
        assert!(
            stamp.contains("break_glass=true")
                && stamp.contains("npm test 101/0")
                && stamp.contains(tip),
            "{stamp}"
        );

        let stale = apply(
            &out.row,
            &ev(
                BeadState::Submitted,
                out.row.version,
                BeadEventKind::GatePass {
                    tip: old.into(),
                    gate_key: "k".into(),
                },
            ),
        );
        assert!(
            !stale.applied && matches!(stale.refusal, Some(Refusal::TipMismatch { .. })),
            "{:?}",
            stale.refusal
        );

        let bare = apply(
            &sub,
            &ev(BeadState::Submitted, 0, kind(BreakGlass::default())),
        );
        assert!(
            matches!(&bare.refusal, Some(Refusal::BreakGlassIncomplete { missing }) if missing.contains("reason")),
            "{:?}",
            bare.refusal
        );

        let again = apply(
            &out.row,
            &ev(BeadState::Submitted, out.row.version, kind(bg(tip))),
        );
        assert!(again.applied, "{:?}", again.refusal);
        assert_eq!(
            (again.row.tip.clone(), again.row.reason.clone()),
            (out.row.tip.clone(), out.row.reason.clone())
        );
    }

    #[test_id(to9qbmx)]
    #[test]
    fn a_resubmit_at_the_ejected_red_tip_withdraws_the_red() {
        let t = "2222222222222222222222222222222222222222";
        let u = "3333333333333333333333333333333333333333";
        let mut held = row(BeadState::Rework);
        held.holds.insert(HoldKind::Manual);
        held.tip = Some(t.into());
        held.ejected_red_tip = Some(t.into());
        let kind = |tip: &str| BeadEventKind::Resubmit {
            tip: tip.into(),
            break_glass: bg(tip),
        };

        let out = apply(&held, &ev(BeadState::Rework, 0, kind(t)));
        assert!(out.applied, "{:?}", out.refusal);
        assert_eq!(
            (out.row.ejected_red_tip.clone(), out.row.state),
            (None, BeadState::Submitted)
        );
        let stamp = out.row.reason.unwrap_or_default();
        assert!(
            stamp.contains("break_glass=true") && stamp.contains(t),
            "{stamp}"
        );

        let out = apply(&held, &ev(BeadState::Rework, 0, kind(u)));
        assert!(out.applied, "{:?}", out.refusal);
        assert_eq!(out.row.ejected_red_tip.as_deref(), Some(t));

        let bare = BeadEventKind::Resubmit {
            tip: t.into(),
            break_glass: BreakGlass::default(),
        };
        let out = apply(&held, &ev(BeadState::Rework, 0, bare));
        assert!(
            matches!(out.refusal, Some(Refusal::BreakGlassIncomplete { .. })),
            "{:?}",
            out.refusal
        );
    }

    #[test_id(tthaijh)]
    #[test]
    fn a_resubmit_without_its_provenance_is_refused_naming_the_missing_field() {
        let tip = "2222222222222222222222222222222222222222";
        let mut held = row(BeadState::Rework);
        held.holds.insert(HoldKind::Manual);
        let cases: [(BreakGlass, &str, &str); 4] = [
            (
                BreakGlass {
                    reason: String::new(),
                    ..bg(tip)
                },
                "concierge",
                "reason",
            ),
            (
                BreakGlass {
                    evidence: " ".into(),
                    ..bg(tip)
                },
                "concierge",
                "evidence (",
            ),
            (
                bg("3333333333333333333333333333333333333333"),
                "concierge",
                "evidence tip",
            ),
            (bg(tip), "", "actor"),
        ];
        for r in [row(BeadState::Ready), held] {
            for (g, actor, field) in &cases {
                let mut e = ev(
                    r.state,
                    0,
                    BeadEventKind::Resubmit {
                        tip: tip.into(),
                        break_glass: g.clone(),
                    },
                );
                e.actor = actor.to_string();
                let out = apply(&r, &e);
                assert!(
                    !out.applied
                        && matches!(&out.refusal, Some(Refusal::BreakGlassIncomplete { missing }) if missing.contains(field)),
                    "{:?} {field}: {:?}",
                    r.state,
                    out.refusal
                );
            }
        }
    }

    #[test_id(tiv1x7r)]
    #[test]
    fn unholding_a_gate_hold_by_hand_is_break_glass_and_other_unholds_are_not() {
        let tip = "2222222222222222222222222222222222222222";
        let mut gate = row(BeadState::Rework);
        gate.holds.insert(HoldKind::Manual);
        gate.tip = Some(tip.into());
        gate.ejected_red_tip = Some(tip.into());
        let unhold = |g: BreakGlass| BeadEventKind::Unhold {
            kind: HoldKind::Manual,
            break_glass: g,
        };
        let held_for = |cause| {
            let mut r = gate.clone();
            r.manual_hold = Some(ManualHold {
                at: None,
                cause,
                detail: None,
            });
            r
        };
        let cases: [(BreakGlass, &str, &str); 4] = [
            (
                BreakGlass {
                    reason: String::new(),
                    ..bg(tip)
                },
                "concierge",
                "reason",
            ),
            (
                BreakGlass {
                    evidence: " ".into(),
                    ..bg(tip)
                },
                "concierge",
                "evidence (",
            ),
            (
                bg("3333333333333333333333333333333333333333"),
                "concierge",
                "evidence tip",
            ),
            (bg(tip), "", "actor"),
        ];
        for gate in [
            gate.clone(),
            held_for(HoldCause::ManualHold),
            held_for(HoldCause::Verification),
        ] {
            for (g, actor, field) in &cases {
                let mut e = ev(BeadState::Rework, 0, unhold(g.clone()));
                e.actor = actor.to_string();
                let out = apply(&gate, &e);
                assert!(
                    !out.applied
                        && matches!(&out.refusal, Some(Refusal::BreakGlassIncomplete { missing }) if missing.contains(field)),
                    "{field}: {:?}",
                    out.refusal
                );
            }
            let bare = apply(
                &gate,
                &ev(BeadState::Rework, 0, unhold(BreakGlass::default())),
            );
            assert!(
                !bare.applied,
                "an automated unhold of a gate hold is refused"
            );

            let out = apply(&gate, &ev(BeadState::Rework, 0, unhold(bg(tip))));
            assert!(out.applied, "{:?}", out.refusal);
            assert!(out.row.holds.is_empty());
            let stamp = out.row.reason.unwrap_or_default();
            assert!(
                stamp.contains("break_glass=true")
                    && stamp.contains("npm test 101/0")
                    && stamp.contains(tip),
                "{stamp}"
            );
        }

        let out = apply(
            &held_for(HoldCause::Sequencing),
            &ev(BeadState::Rework, 0, unhold(BreakGlass::default())),
        );
        assert!(out.applied, "{:?}", out.refusal);
        assert!(out.row.holds.is_empty() && out.row.manual_hold.is_none());
        assert!(
            !out.row
                .reason
                .unwrap_or_default()
                .contains("break_glass=true"),
            "ending a sequencing hold bypasses no check"
        );

        let mut other_tip = gate.clone();
        other_tip.ejected_red_tip = Some("3333333333333333333333333333333333333333".into());
        assert!(
            apply(
                &other_tip,
                &ev(BeadState::Rework, 0, unhold(BreakGlass::default()))
            )
            .applied,
            "a hold on a tip no round ejected is not a gate hold"
        );
        let mut ready = row(BeadState::Ready);
        ready.holds.insert(HoldKind::Manual);
        assert!(
            apply(
                &ready,
                &ev(BeadState::Ready, 0, unhold(BreakGlass::default()))
            )
            .applied
        );
        let wire = serde_json::to_string(&unhold(BreakGlass::default())).unwrap();
        assert_eq!(wire, r#"{"Unhold":{"kind":"Manual"}}"#);
    }

    #[test_id(tfrj74s)]
    #[test]
    fn a_sequencing_hold_placed_over_a_standing_hold_does_not_drop_its_need_for_evidence() {
        let tip = "2222222222222222222222222222222222222222";
        let standing = [
            (Some(HoldCause::Verification), HoldCause::Verification),
            (Some(HoldCause::ManualHold), HoldCause::ManualHold),
            (Some(HoldCause::SupersedeRequest), HoldCause::ManualHold),
            (None, HoldCause::ManualHold),
        ];
        for (before, after) in standing {
            let mut r = row(BeadState::Rework);
            r.holds.insert(HoldKind::Manual);
            r.tip = Some(tip.into());
            r.ejected_red_tip = Some(tip.into());
            r.manual_hold = before.map(|cause| ManualHold {
                at: None,
                cause,
                detail: None,
            });
            let hold = BeadEventKind::Hold {
                kind: HoldKind::Manual,
                cause: HoldCause::Sequencing,
                detail: Some("waits for the fix".into()),
            };
            let held = apply(&r, &ev(BeadState::Rework, 0, hold));
            assert!(held.applied, "{:?}", held.refusal);
            assert_eq!(
                held.row.manual_hold.as_ref().map(|h| h.cause),
                Some(after),
                "{before:?}"
            );
            let bare = BeadEventKind::Unhold {
                kind: HoldKind::Manual,
                break_glass: BreakGlass::default(),
            };
            let out = apply(&held.row, &ev(BeadState::Rework, 1, bare));
            assert!(
                matches!(out.refusal, Some(Refusal::BreakGlassIncomplete { .. })),
                "{before:?}: {:?}",
                out.refusal
            );
        }
    }

    #[test_id(tl9pi3u)]
    #[test]
    fn express_is_orthogonal_to_state_and_reversible() {
        for state in [
            BeadState::Ready,
            BeadState::Working,
            BeadState::Submitted,
            BeadState::Certified,
            BeadState::InDelivery,
            BeadState::Rework,
        ] {
            let r = row(state);
            let on = apply(&r, &ev(state, 0, BeadEventKind::Express));
            assert!(
                on.applied && on.row.express && on.row.state == state,
                "{state:?}"
            );
            let off = apply(&on.row, &ev(state, 1, BeadEventKind::Unexpress));
            assert!(
                off.applied && !off.row.express && off.row.state == state,
                "{state:?}"
            );
        }
    }

    #[test_id(t5kg97i)]
    #[test]
    fn a_sift_pass_is_recorded_only_at_the_current_tip_of_a_submitted_or_certified_row() {
        for state in ALL_STATES {
            let mut r = row(state);
            r.tip = Some("1111111111111111111111111111111111111111".into());
            let on = apply(
                &r,
                &ev(
                    state,
                    0,
                    BeadEventKind::Sifted {
                        tip: "1111111111111111111111111111111111111111".into(),
                    },
                ),
            );
            let live = matches!(state, BeadState::Submitted | BeadState::Certified);
            assert_eq!(on.applied, live, "{state:?}");
            if live {
                assert_eq!(
                    on.row.sifted_tip.as_deref(),
                    Some("1111111111111111111111111111111111111111")
                );
                assert_eq!(on.row.state, state);
                assert!(
                    !apply(
                        &r,
                        &ev(state, 0, BeadEventKind::Sifted { tip: "old".into() })
                    )
                    .applied,
                    "a pass at a moved tip is refused"
                );
            }
        }
    }

    #[test_id(t86p9e8)]
    #[test]
    fn a_stacked_row_follows_a_withdrawn_prerequisite_to_rework_naming_it() {
        for state in [BeadState::Submitted, BeadState::Certified] {
            let out = apply(
                &row(state),
                &ev(
                    state,
                    0,
                    BeadEventKind::BaseWithdrawn {
                        prereq: "sp-base".into(),
                        tip: TIP.into(),
                    },
                ),
            );
            assert!(out.applied, "{state:?}: {:?}", out.refusal);
            assert_eq!(
                (out.row.state, out.row.reason.as_deref()),
                (
                    BeadState::Rework,
                    Some(format!("base_withdrawn: sp-base {TIP}").as_str())
                )
            );
        }
        for state in ALL_STATES
            .into_iter()
            .filter(|s| !matches!(s, BeadState::Submitted | BeadState::Certified))
        {
            let out = apply(
                &row(state),
                &ev(
                    state,
                    0,
                    BeadEventKind::BaseWithdrawn {
                        prereq: "sp-base".into(),
                        tip: TIP.into(),
                    },
                ),
            );
            assert!(!out.applied, "{state:?} has no waiting tip to withdraw");
        }
    }

    #[test_id(tjxgb8v)]
    #[test]
    fn a_stack_names_no_prerequisite_that_was_sent_back_at_the_same_tip() {
        let stack = Stack::from([("sp-base".to_string(), TIP.to_string())]);
        let mut prereq = row(BeadState::Submitted);
        prereq.bead_id = "sp-base".into();
        prereq.tip = Some(TIP.into());
        assert!(stale_stack_entries(&stack, &[prereq.clone()]).is_empty());
        for state in [
            BeadState::Rework,
            BeadState::Working,
            BeadState::Dropped,
            BeadState::Superseded,
        ] {
            prereq.state = state;
            assert_eq!(
                stale_stack_entries(&stack, &[prereq.clone()]).len(),
                1,
                "{state:?}"
            );
        }
        for state in [
            BeadState::Certified,
            BeadState::InDelivery,
            BeadState::Landed,
        ] {
            prereq.state = state;
            assert!(
                stale_stack_entries(&stack, &[prereq.clone()]).is_empty(),
                "{state:?}"
            );
        }
    }

    #[test_id(toupcij)]
    #[test]
    fn a_working_row_adopts_a_stack_and_no_other_state_does() {
        let stack = Stack::from([(
            "sp-base".to_string(),
            "3333333333333333333333333333333333333333".to_string(),
        )]);
        let kind = |depth: u32, max: u32, stack: Stack| BeadEventKind::StackOn {
            stack,
            stack_depth: depth,
            stack_max_depth: max,
        };
        let working = row(BeadState::Working);
        let out = apply(
            &working,
            &ev(BeadState::Working, 0, kind(1, 4, stack.clone())),
        );
        assert!(out.applied, "{:?}", out.refusal);
        assert_eq!(
            (
                out.row.state,
                out.row.stack.clone(),
                out.row.stack_depth,
                out.row.version
            ),
            (BeadState::Working, stack.clone(), 1, 1)
        );
        let deep = apply(
            &working,
            &ev(BeadState::Working, 0, kind(5, 4, stack.clone())),
        );
        assert!(
            matches!(
                deep.refusal,
                Some(Refusal::DepthExceeded { depth: 5, max: 4 })
            ),
            "{:?}",
            deep.refusal
        );
        assert!(
            !apply(
                &working,
                &ev(BeadState::Working, 0, kind(1, 4, Stack::new()))
            )
            .applied,
            "an empty stack is no edge"
        );
        assert!(
            !apply(
                &working,
                &ev(
                    BeadState::Working,
                    0,
                    kind(
                        1,
                        4,
                        Stack::from([("sp-test".to_string(), "t".to_string())])
                    )
                )
            )
            .applied,
            "a bead cannot stack on itself"
        );
        for state in ALL_STATES.into_iter().filter(|s| *s != BeadState::Working) {
            assert!(
                !apply(&row(state), &ev(state, 0, kind(1, 4, stack.clone()))).applied,
                "{state:?} must not adopt a stack"
            );
        }
    }

    #[test_id(tyjsldv)]
    #[test]
    fn unstack_only_removes_recorded_prerequisites_and_only_from_a_working_row() {
        let held = ("sp-a".to_string(), "a1".to_string());
        let both = Stack::from([held.clone(), ("sp-b".to_string(), "b1".to_string())]);
        let one = Stack::from([held]);
        for state in ALL_STATES {
            let mut r = row(state);
            r.stack = both.clone();
            r.stack_depth = 1;
            let go = |stack: &Stack, stack_depth| {
                apply(
                    &r,
                    &ev(
                        state,
                        0,
                        BeadEventKind::Unstack {
                            stack: stack.clone(),
                            stack_depth,
                        },
                    ),
                )
            };
            if state != BeadState::Working {
                assert!(!go(&one, 1).applied, "{state:?} must keep its stack");
                continue;
            }
            for (left, depth) in [(&one, 1), (&Stack::new(), 0)] {
                let out = go(left, depth);
                assert_eq!(
                    (
                        out.applied,
                        out.row.state,
                        &out.row.stack,
                        out.row.stack_depth,
                        out.row.version
                    ),
                    (true, state, left, depth, 1)
                );
            }
            assert!(!go(&both, 1).applied, "removing nothing is no edge");
            assert!(
                !go(&Stack::from([("sp-a".to_string(), "a2".to_string())]), 1).applied,
                "a tip cannot move"
            );
            assert!(
                !go(&Stack::from([("sp-c".to_string(), "c1".to_string())]), 1).applied,
                "a prerequisite cannot be added"
            );
            assert!(
                !go(&one, 0).applied && !go(&Stack::new(), 1).applied,
                "depth 0 means no stack"
            );
        }
    }

    #[test_id(tej76r8)]
    #[test]
    fn a_rejection_is_legal_only_from_working_and_keeps_the_tip_and_diagnostics() {
        let rejected = || BeadEventKind::Rejected {
            tip: OTHER_TIP.into(),
            check: "lint".into(),
            message: Some("3 errors".into()),
            output_ref: Some("logs/lint.txt".into()),
        };
        for state in ALL_STATES {
            let mut r = row(state);
            r.stack = Stack::from([("sp-a".to_string(), "a1".to_string())]);
            r.stack_depth = 1;
            r.holder = Some("dwarf".into());
            let out = apply(&r, &ev(state, 0, rejected()));
            if state != BeadState::Working {
                assert!(!out.applied, "{state:?} must refuse a rejection");
                continue;
            }
            assert!(out.applied);
            let (new, want) = (out.row, rejected());
            let BeadEventKind::Rejected {
                tip,
                check,
                message,
                output_ref,
            } = want
            else {
                unreachable!()
            };
            assert_eq!(new.state, BeadState::Rework);
            assert_eq!(
                new.rejected,
                Some(Rejection {
                    tip: tip.clone(),
                    check,
                    message,
                    output_ref
                })
            );
            assert_eq!(new.ejected_red_tip, Some(tip));
            assert_eq!(
                (new.holder, new.stack, new.stack_depth),
                (None, Stack::new(), 0)
            );
        }
    }

    #[test_id(t2qclfu)]
    #[test]
    fn a_restack_records_the_edge_and_the_new_tip_on_a_submitted_or_certified_row() {
        let new_tip = "2222222222222222222222222222222222222222";
        let stack = Stack::from([(
            "sp-base".to_string(),
            "3333333333333333333333333333333333333333".to_string(),
        )]);
        for state in ALL_STATES {
            let mut r = row(state);
            r.tip = Some("1111111111111111111111111111111111111111".into());
            r.gate_key = Some("k".into());
            r.sifted_tip = r.tip.clone();
            let kind = || BeadEventKind::Restack {
                tip: new_tip.into(),
                stack: stack.clone(),
                stack_depth: 1,
            };
            let out = apply(&r, &ev(state, 0, kind()));
            let live = matches!(state, BeadState::Submitted | BeadState::Certified);
            assert_eq!(out.applied, live, "{state:?}");
            if live {
                assert_eq!(out.row.state, BeadState::Submitted);
                assert_eq!(out.row.tip.as_deref(), Some(new_tip));
                assert_eq!(out.row.stack, stack);
                assert_eq!(out.row.stack_depth, 1);
                assert!(out.row.gate_key.is_none() && out.row.sifted_tip.is_none());
            }
        }
        let mut r = row(BeadState::Submitted);
        r.tip = Some("1111111111111111111111111111111111111111".into());
        let bad = |tip: &str, stack: Stack, depth: u32| {
            apply(
                &r,
                &ev(
                    BeadState::Submitted,
                    0,
                    BeadEventKind::Restack {
                        tip: tip.into(),
                        stack,
                        stack_depth: depth,
                    },
                ),
            )
        };
        assert!(
            !bad(new_tip, Stack::new(), 1).applied,
            "an empty stack is no edge"
        );
        assert!(
            !bad(new_tip, stack.clone(), 0).applied,
            "a stacked row has depth >= 1"
        );
        assert!(
            !bad("short", stack.clone(), 1).applied,
            "a malformed tip is refused"
        );
        assert!(
            !bad(
                new_tip,
                Stack::from([(r.bead_id.clone(), "t".to_string())]),
                1
            )
            .applied,
            "a bead cannot stack on itself"
        );
    }

    #[test_id(tjpbifx)]
    #[test]
    fn terminal_states_absorb_every_event() {
        for &state in &[
            BeadState::Landed,
            BeadState::Superseded,
            BeadState::Dropped,
            BeadState::Done,
        ] {
            for kind in sample_kinds() {
                let r = row(state);
                let e = ev(state, 0, kind);
                let out = apply(&r, &e);
                assert!(
                    !out.applied,
                    "{state:?} must have no outgoing transition, got {:?}",
                    out
                );
                assert_eq!(out.row, r);
            }
        }
    }

    #[test_id(tf3wncw)]
    #[test]
    fn claim_from_ready_enters_working() {
        let r = row(BeadState::Ready);
        let e = ev(
            BeadState::Ready,
            0,
            BeadEventKind::Claim {
                holder: "dwarf-1".into(),
                lease_until: 100,
                stack: Stack::new(),
                stack_depth: 0,
                stack_max_depth: 4,
                persona: None,
                directed: None,
                account: None,
                launch: None,
            },
        );
        let out = apply(&r, &e);
        assert!(out.applied);
        assert_eq!(out.row.state, BeadState::Working);
        assert_eq!(out.row.holder.as_deref(), Some("dwarf-1"));
        assert_eq!(out.row.version, 1);
    }

    #[test_id(t4vc033)]
    #[test]
    fn a_directed_claim_names_who_directed_why_and_the_dwarf_it_replaced() {
        let by = Direction {
            by: "concierge".into(),
            reason: "loop fix".into(),
            previous_holder: Some("dwarf-old".into()),
        };
        let k = BeadEventKind::Claim {
            holder: "dwarf-new".into(),
            lease_until: 100,
            stack: Stack::new(),
            stack_depth: 0,
            stack_max_depth: 4,
            persona: Some("builder".into()),
            directed: Some(by),
            account: None,
            launch: None,
        };
        let wire = serde_json::to_value(&k).unwrap();
        assert_eq!(
            wire["Claim"]["directed"],
            serde_json::json!({"by": "concierge", "reason": "loop fix", "previous_holder": "dwarf-old"})
        );
        assert_eq!(serde_json::from_value::<BeadEventKind>(wire).unwrap(), k);
        let out = apply(&LifecycleRow::filed("sp-x"), &ev(BeadState::Ready, 0, k));
        assert!(out.applied && out.row.holder.as_deref() == Some("dwarf-new"));
        let legacy: BeadEventKind =
            serde_json::from_str(r#"{"Claim":{"holder":"h","lease_until":1}}"#).unwrap();
        assert!(matches!(
            legacy,
            BeadEventKind::Claim { directed: None, .. }
        ));
    }

    #[test_id(t0infhj)]
    #[test]
    fn a_claim_records_its_persona_beside_the_holder_and_a_legacy_claim_has_none() {
        let claim = |persona: Option<&str>| {
            let k = BeadEventKind::Claim {
                holder: "dwarf-austri".into(),
                lease_until: 100,
                stack: Stack::new(),
                stack_depth: 0,
                stack_max_depth: 4,
                persona: persona.map(String::from),
                directed: None,
                account: None,
                launch: None,
            };
            apply(&LifecycleRow::filed("sp-x"), &ev(BeadState::Ready, 0, k)).row
        };
        let (builder, ops) = (claim(Some("builder")), claim(Some("ops")));
        assert_eq!(
            (builder.holder.as_deref(), builder.persona.as_deref()),
            (Some("dwarf-austri"), Some("builder"))
        );
        assert_eq!(
            (ops.holder.as_deref(), ops.persona.as_deref()),
            (Some("dwarf-austri"), Some("ops"))
        );
        assert_eq!(claim(None).persona, None);
        let legacy: BeadEventKind =
            serde_json::from_str(r#"{"Claim":{"holder":"dwarf-austri","lease_until":1}}"#).unwrap();
        assert!(matches!(legacy, BeadEventKind::Claim { persona: None, .. }));
        let released = apply(
            &builder,
            &ev(BeadState::Working, builder.version, BeadEventKind::Release),
        );
        assert!(released.applied && released.row.persona.is_none());
    }

    #[test_id(t6nbv77)]
    #[test]
    fn a_claim_records_the_account_it_signed_in_on_and_a_legacy_claim_has_none() {
        let with: BeadEventKind =
            serde_json::from_str(r#"{"Claim":{"holder":"h","lease_until":1,"account":"x/acct"}}"#)
                .unwrap();
        assert!(matches!(&with, BeadEventKind::Claim { account: Some(a), .. } if a == "x/acct"));
        let legacy: BeadEventKind =
            serde_json::from_str(r#"{"Claim":{"holder":"h","lease_until":1}}"#).unwrap();
        assert!(matches!(legacy, BeadEventKind::Claim { account: None, .. }));
    }

    #[test_id(t80qj7g)]
    #[test]
    fn release_and_holder_dead_both_return_to_ready() {
        for kind in [BeadEventKind::Release, BeadEventKind::HolderDead] {
            let mut r = row(BeadState::Working);
            r.holder = Some("dwarf-1".into());
            let e = ev(BeadState::Working, 0, kind);
            let out = apply(&r, &e);
            assert!(out.applied);
            assert_eq!(out.row.state, BeadState::Ready);
            assert_eq!(out.row.holder, None);
        }
    }

    #[test_id(tckhbjc)]
    #[test]
    fn holder_dead_clears_a_legacy_submitted_rows_holder_and_keeps_its_state() {
        let mut r = row(BeadState::Submitted);
        r.tip = Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into());
        r.holder = Some("dwarf-1".into());
        r.persona = Some("builder".into());
        r.lease_until = Some(9);
        let out = apply(&r, &ev(BeadState::Submitted, 0, BeadEventKind::HolderDead));
        assert!(out.applied);
        assert_eq!(
            (
                out.row.state,
                out.row.holder,
                out.row.persona,
                out.row.lease_until
            ),
            (BeadState::Submitted, None, None, None)
        );
        assert_eq!(out.row.tip, r.tip);
    }

    #[test_id(todaa71)]
    #[test]
    fn a_round_delivers_a_submitted_tip_without_a_per_bead_gate() {
        // law-a-round-is-feature-first-then-catch-all: the round's full suite is the certification.
        let mut r = row(BeadState::Submitted);
        r.tip = Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into());
        let out = apply(&r, &ev(BeadState::Submitted, 0, BeadEventKind::Deliver));
        assert!(out.applied, "{:?}", out.refusal);
        assert_eq!(out.row.state, BeadState::InDelivery);
        assert_eq!(
            out.row.tip.as_deref(),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            "the submitted tip is the one delivered"
        );
        assert_eq!(out.row.version, r.version + 1);
        // Still refused from a state a round never takes.
        assert!(
            !apply(
                &row(BeadState::Rework),
                &ev(BeadState::Rework, 0, BeadEventKind::Deliver)
            )
            .applied
        );
    }

    #[test_id(t12w2jc)]
    #[test]
    fn a_submit_releases_the_holder_so_no_dead_holder_outlives_the_session() {
        let mut r = row(BeadState::Working);
        r.holder = Some("dwarf-1@1.2".into());
        r.persona = Some("builder".into());
        r.lease_until = Some(9_999_999_999);
        let out = apply(
            &r,
            &ev(
                BeadState::Working,
                0,
                BeadEventKind::Submit {
                    tip: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
                },
            ),
        );
        assert_eq!(out.row.state, BeadState::Submitted);
        assert_eq!(
            (out.row.holder, out.row.persona, out.row.lease_until),
            (None, None, None)
        );
    }

    #[test_id(twxzxqr)]
    #[test]
    fn submit_then_gate_pass_certifies_the_same_tip() {
        let mut r = row(BeadState::Working);
        r.holder = Some("dwarf-1".into());
        let out = apply(
            &r,
            &ev(
                BeadState::Working,
                0,
                BeadEventKind::Submit {
                    tip: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
                },
            ),
        );
        assert!(out.applied);
        r = out.row;
        assert_eq!(r.state, BeadState::Submitted);
        assert_eq!(
            r.tip.as_deref(),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );

        let out = apply(
            &r,
            &ev(
                BeadState::Submitted,
                r.version,
                BeadEventKind::GatePass {
                    tip: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
                    gate_key: "k1".into(),
                },
            ),
        );
        assert!(out.applied);
        assert_eq!(out.row.state, BeadState::Certified);
        assert_eq!(out.row.gate_key.as_deref(), Some("k1"));
    }

    #[test_id(t7n0yo1)]
    #[test]
    fn gate_pass_on_a_stale_tip_is_refused_and_does_not_mutate() {
        let mut r = row(BeadState::Submitted);
        r.tip = Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into());
        let e = ev(
            BeadState::Submitted,
            r.version,
            BeadEventKind::GatePass {
                tip: "9999999999999999999999999999999999999999".into(),
                gate_key: "k".into(),
            },
        );
        let out = apply(&r, &e);
        assert!(!out.applied);
        assert_eq!(out.row, r);
        assert!(matches!(out.refusal, Some(Refusal::TipMismatch { .. })));
    }

    #[test_id(t42w5sp)]
    #[test]
    fn requeued_with_matching_tip_returns_to_certified() {
        let mut r = row(BeadState::InDelivery);
        r.tip = Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into());
        r.gate_key = Some("k1".into());
        let out = apply(
            &r,
            &ev(
                BeadState::InDelivery,
                r.version,
                BeadEventKind::Requeued {
                    tip: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
                    red: false,
                    cause: None,
                },
            ),
        );
        assert!(out.applied);
        assert_eq!(out.row.state, BeadState::Certified);
    }

    #[test_id(tnou0sz)]
    #[test]
    fn a_certified_member_resubmitted_at_its_mended_tip_is_submitted_there_and_withdraws_its_stack()
    {
        let (old, mended) = ("1".repeat(40), "2".repeat(40));
        let mut r = row(BeadState::Certified);
        r.tip = Some(old.clone());
        r.gate_key = Some("k1".into());
        let out = apply(
            &r,
            &ev(
                BeadState::Certified,
                r.version,
                BeadEventKind::Submit {
                    tip: mended.clone(),
                },
            ),
        );
        assert!(out.applied);
        assert_eq!(out.row.state, BeadState::Submitted);
        assert_eq!(out.row.tip.as_deref(), Some(mended.as_str()));
        assert_eq!(out.row.gate_key, None);

        let mut stacked = row(BeadState::Certified);
        stacked.tip = Some("3".repeat(40));
        stacked.stack.insert("sp-a".into(), old.clone());
        let out = apply(
            &stacked,
            &ev(
                BeadState::Certified,
                stacked.version,
                BeadEventKind::BaseWithdrawn {
                    prereq: "sp-a".into(),
                    tip: old.clone(),
                },
            ),
        );
        assert_eq!(out.row.state, BeadState::Rework);
        assert_eq!(
            out.row.reason.as_deref(),
            Some(format!("base_withdrawn: sp-a {old}").as_str())
        );
    }

    #[test_id(tqam8mt)]
    #[test]
    fn absolving_a_rounds_red_leaves_an_ejected_red_at_another_tip_standing() {
        let (t, other) = (
            "1111111111111111111111111111111111111111",
            "2222222222222222222222222222222222222222",
        );
        let mut r = row(BeadState::Certified);
        r.tip = Some(t.into());
        r.round_red_tip = Some(t.into());
        r.ejected_red_tip = Some(other.into());
        let bg = BreakGlass {
            reason: "infra".into(),
            evidence: "e".into(),
            evidence_tip: t.into(),
        };
        let out = apply(
            &r,
            &ev(
                r.state,
                r.version,
                BeadEventKind::Absolve {
                    tip: t.into(),
                    break_glass: bg,
                },
            ),
        );
        assert!(out.applied);
        assert_eq!(
            (
                out.row.round_red_tip.as_deref(),
                out.row.ejected_red_tip.as_deref()
            ),
            (None, Some(other))
        );
    }

    #[test_id(tuau8hw)]
    #[test]
    fn a_requeue_returns_each_member_to_the_state_it_was_delivered_from() {
        for (from, back) in [
            (BeadState::Submitted, BeadState::Submitted),
            (BeadState::Certified, BeadState::Certified),
        ] {
            let mut r = row(from);
            r.tip = Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into());
            if from == BeadState::Certified {
                r.gate_key = Some("k1".into());
            }
            let delivered = apply(&r, &ev(from, r.version, BeadEventKind::Deliver));
            assert!(delivered.applied);
            let d = delivered.row;
            let out = apply(
                &d,
                &ev(
                    BeadState::InDelivery,
                    d.version,
                    BeadEventKind::Requeued {
                        tip: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
                        red: false,
                        cause: None,
                    },
                ),
            );
            assert!(out.applied);
            assert_eq!(out.row.state, back);
            assert_eq!(out.row.reason, None);
        }
    }

    #[test_id(tb5o5tn)]
    #[test]
    fn a_requeue_without_a_gate_key_never_yields_certified() {
        let mut r = row(BeadState::InDelivery);
        r.tip = Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into());
        r.reason = Some("base_withdrawn: p t".into());
        let out = apply(
            &r,
            &ev(
                BeadState::InDelivery,
                r.version,
                BeadEventKind::Requeued {
                    tip: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
                    red: false,
                    cause: None,
                },
            ),
        );
        assert!(out.applied);
        assert_eq!(out.row.state, BeadState::Submitted);
    }

    #[test_id(t7pqugg)]
    #[test]
    fn requeued_with_a_different_tip_voids_certification_to_submitted() {
        let mut r = row(BeadState::InDelivery);
        r.tip = Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into());
        r.gate_key = Some("k1".into());
        let out = apply(
            &r,
            &ev(
                BeadState::InDelivery,
                r.version,
                BeadEventKind::Requeued {
                    tip: "other".into(),
                    red: false,
                    cause: None,
                },
            ),
        );
        assert!(out.applied);
        assert_eq!(out.row.state, BeadState::Submitted);
        // The row's own tip is authoritative; a mismatched requeue does not overwrite it.
        assert_eq!(
            out.row.tip.as_deref(),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
    }

    #[test_id(tcij78s)]
    #[test]
    fn expect_mismatch_never_mutates() {
        let r = row(BeadState::Ready);
        let e = ev(
            BeadState::Working,
            0,
            BeadEventKind::Claim {
                holder: "h".into(),
                lease_until: 1,
                stack: Stack::new(),
                stack_depth: 0,
                stack_max_depth: 4,
                persona: None,
                directed: None,
                account: None,
                launch: None,
            },
        );
        let out = apply(&r, &e);
        assert!(!out.applied);
        assert_eq!(out.row, r);
        assert!(matches!(out.refusal, Some(Refusal::ExpectMismatch { .. })));
    }

    #[test_id(t9d9ily)]
    #[test]
    fn stale_version_never_mutates() {
        let mut r = row(BeadState::Ready);
        r.version = 5;
        let e = ev(
            BeadState::Ready,
            4,
            BeadEventKind::Claim {
                holder: "h".into(),
                lease_until: 1,
                stack: Stack::new(),
                stack_depth: 0,
                stack_max_depth: 4,
                persona: None,
                directed: None,
                account: None,
                launch: None,
            },
        );
        let out = apply(&r, &e);
        assert!(!out.applied);
        assert_eq!(out.row, r);
        assert!(matches!(out.refusal, Some(Refusal::StaleVersion { .. })));
    }

    #[test_id(tkflzem)]
    #[test]
    fn hold_and_unhold_suspend_without_losing_state() {
        let r = row(BeadState::Submitted);
        let out = apply(
            &r,
            &ev(
                BeadState::Submitted,
                0,
                BeadEventKind::Hold {
                    kind: HoldKind::Ask,
                    cause: HoldCause::OperatorQuestion,
                    detail: None,
                },
            ),
        );
        assert!(out.applied);
        assert_eq!(out.row.state, BeadState::Submitted);
        assert!(out.row.holds.contains(&HoldKind::Ask));

        let out2 = apply(
            &out.row,
            &ev(
                BeadState::Submitted,
                out.row.version,
                BeadEventKind::Unhold {
                    kind: HoldKind::Wait,
                    break_glass: BreakGlass::default(),
                },
            ),
        );
        assert!(out2.applied);
        assert_eq!(out2.row.state, BeadState::Submitted);
        assert!(out2.row.holds.contains(&HoldKind::Ask));
    }

    #[test_id(tq4w7nz)]
    #[test]
    fn the_gates_no_verdict_wait_leaves_the_certifies_nothing_mark_in_force() {
        let mut submitted = row(BeadState::Submitted);
        submitted.tip = Some(TIP.into());
        let go = |r: &LifecycleRow, kind: BeadEventKind| apply(r, &ev(r.state, r.version, kind));
        let marked = go(&submitted, BeadEventKind::GateNothing { tip: TIP.into() }).row;
        let infra = go(&marked, BeadEventKind::GateInfra { tip: TIP.into() }).row;
        let held = go(
            &infra,
            BeadEventKind::Hold {
                kind: HoldKind::Wait,
                cause: HoldCause::UnlandedBlocker,
                detail: Some(format!("gate: no verdict twice on {TIP} (build-stall)")),
            },
        );
        assert!(held.applied && held.row.holds.contains(&HoldKind::Wait));
        assert!(certifies_nothing(
            held.row.state,
            held.row.reason.as_deref()
        ));
    }

    #[test_id(t6j948r)]
    #[test]
    fn a_verdict_on_the_held_tip_lifts_the_gates_no_verdict_wait() {
        let held = || {
            let mut r = row(BeadState::Submitted);
            r.tip = Some(TIP.into());
            let wait = BeadEventKind::Hold {
                kind: HoldKind::Wait,
                cause: HoldCause::UnlandedBlocker,
                detail: Some(format!("gate: no verdict twice on {TIP} (build-stall)")),
            };
            let out = apply(&r, &ev(BeadState::Submitted, 0, wait));
            assert!(out.applied && out.row.holds.contains(&HoldKind::Wait));
            out.row
        };
        let go = |r: &LifecycleRow, k| apply(r, &ev(BeadState::Submitted, r.version, k));

        let pass = go(
            &held(),
            BeadEventKind::GatePass {
                tip: TIP.into(),
                gate_key: "k".into(),
            },
        );
        assert!(pass.applied);
        assert_eq!(pass.row.state, BeadState::Certified);
        assert!(!pass.row.holds.contains(&HoldKind::Wait));

        let red = go(
            &held(),
            BeadEventKind::GateRed {
                tip: TIP.into(),
                reason: GateRedReason::SuitesFailed,
                step: None,
                message: None,
                deny: None,
                run_started: None,
            },
        );
        assert!(red.applied);
        assert_eq!(red.row.state, BeadState::Rework);
        assert!(!red.row.holds.contains(&HoldKind::Wait));

        let other = go(
            &held(),
            BeadEventKind::GatePass {
                tip: OTHER_TIP.into(),
                gate_key: "k".into(),
            },
        );
        assert!(matches!(other.refusal, Some(Refusal::TipMismatch { .. })));
        assert!(other.row.holds.contains(&HoldKind::Wait));

        let infra = go(&held(), BeadEventKind::GateInfra { tip: TIP.into() });
        assert!(infra.row.holds.contains(&HoldKind::Wait));

        let mut both = held();
        both.holds.insert(HoldKind::Ask);
        let pass = go(
            &both,
            BeadEventKind::GatePass {
                tip: TIP.into(),
                gate_key: "k".into(),
            },
        );
        assert!(
            pass.row.holds.contains(&HoldKind::Ask) && !pass.row.holds.contains(&HoldKind::Wait)
        );
    }

    #[test_id(to0m9vv)]
    #[test]
    fn a_gate_that_certifies_nothing_marks_the_submitted_row_about_its_current_tip_only() {
        let mut submitted = row(BeadState::Submitted);
        submitted.tip = Some(TIP.into());
        let go = |r: &LifecycleRow, kind: BeadEventKind| apply(r, &ev(r.state, r.version, kind));

        let other = go(
            &submitted,
            BeadEventKind::GateNothing {
                tip: OTHER_TIP.into(),
            },
        );
        assert!(
            matches!(other.refusal, Some(Refusal::TipMismatch { .. })),
            "{:?}",
            other.refusal
        );
        assert_eq!(other.row.reason, None);

        let marked = go(&submitted, BeadEventKind::GateNothing { tip: TIP.into() });
        assert!(marked.applied, "{:?}", marked.refusal);
        assert_eq!(
            (
                marked.row.state,
                marked.row.reason.as_deref(),
                marked.row.version
            ),
            (
                BeadState::Submitted,
                Some(CERTIFIES_NOTHING_MARK),
                submitted.version + 1
            )
        );
        assert_eq!(marked.row.gate_key, None);
        assert!(certifies_nothing(
            marked.row.state,
            marked.row.reason.as_deref()
        ));

        let mut certified = submitted.clone();
        certified.state = BeadState::Certified;
        let refused = go(&certified, BeadEventKind::GateNothing { tip: TIP.into() });
        assert!(
            matches!(refused.refusal, Some(Refusal::IllegalTransition { .. })),
            "{:?}",
            refused.refusal
        );
        assert!(!certifies_nothing(
            BeadState::Certified,
            Some(CERTIFIES_NOTHING_MARK)
        ));

        let same = go(&marked.row, BeadEventKind::Submit { tip: TIP.into() });
        assert_eq!(same.row.reason.as_deref(), Some(CERTIFIES_NOTHING_MARK));
        let moved = go(
            &marked.row,
            BeadEventKind::Submit {
                tip: OTHER_TIP.into(),
            },
        );
        assert_eq!(
            (moved.row.tip.as_deref(), moved.row.reason.as_deref()),
            (Some(OTHER_TIP), None)
        );

        let restacked = go(
            &marked.row,
            BeadEventKind::Restack {
                tip: OTHER_TIP.into(),
                stack: Stack::from([("sp-base".to_string(), "t0".to_string())]),
                stack_depth: 1,
            },
        );
        assert_eq!(
            (
                restacked.row.tip.as_deref(),
                restacked.row.reason.as_deref()
            ),
            (Some(OTHER_TIP), None)
        );
        let passed = go(
            &marked.row,
            BeadEventKind::GatePass {
                tip: TIP.into(),
                gate_key: "k".into(),
            },
        );
        let moved_after_pass = go(
            &passed.row,
            BeadEventKind::Submit {
                tip: OTHER_TIP.into(),
            },
        );
        assert_eq!(
            (
                moved_after_pass.row.state,
                moved_after_pass.row.reason.as_deref()
            ),
            (BeadState::Submitted, None),
            "a pass retires the mark"
        );

        let delivered = go(&marked.row, BeadEventKind::Deliver);
        assert_eq!(
            (delivered.row.state, delivered.row.reason.as_deref()),
            (BeadState::InDelivery, Some(DELIVERED_CERTIFIES_NOTHING))
        );
        assert!(provisional(
            delivered.row.state,
            delivered.row.reason.as_deref()
        ));
    }

    #[test_id(t1id6s3)]
    #[test]
    fn a_certifies_nothing_member_requeued_at_its_tip_keeps_its_mark() {
        let mut submitted = row(BeadState::Submitted);
        submitted.tip = Some(TIP.into());
        let go = |r: &LifecycleRow, kind: BeadEventKind| apply(r, &ev(r.state, r.version, kind));
        let marked = go(&submitted, BeadEventKind::GateNothing { tip: TIP.into() });
        let delivered = go(&marked.row, BeadEventKind::Deliver).row;
        assert!(provisional(delivered.state, delivered.reason.as_deref()));

        for red in [false, true] {
            let back = go(
                &delivered,
                BeadEventKind::Requeued {
                    tip: TIP.into(),
                    red,
                    cause: None,
                },
            );
            assert!(back.applied, "{:?}", back.refusal);
            assert_eq!(back.row.state, BeadState::Submitted);
            assert!(
                certifies_nothing(back.row.state, back.row.reason.as_deref()),
                "red={red}: {:?}",
                back.row.reason
            );
            assert_eq!(back.row.round_red_tip.as_deref(), red.then_some(TIP));
        }

        let mut stale_key = delivered.clone();
        stale_key.gate_key = Some("k".into());
        let back = go(
            &stale_key,
            BeadEventKind::Requeued {
                tip: TIP.into(),
                red: false,
                cause: None,
            },
        );
        assert_eq!(
            (back.row.state, back.row.reason.as_deref()),
            (BeadState::Submitted, Some(CERTIFIES_NOTHING_MARK)),
            "an earlier certification's key must not certify it"
        );

        let moved = go(
            &delivered,
            BeadEventKind::Requeued {
                tip: OTHER_TIP.into(),
                red: false,
                cause: None,
            },
        );
        assert_eq!(
            (moved.row.state, moved.row.reason.as_deref()),
            (BeadState::Submitted, None)
        );

        let mut ejected = delivered.clone();
        ejected.ejected_red_tip = Some(TIP.into());
        let barred = go(
            &ejected,
            BeadEventKind::Requeued {
                tip: TIP.into(),
                red: false,
                cause: None,
            },
        );
        assert_eq!(
            (barred.row.state, barred.row.reason.as_deref()),
            (BeadState::Rework, None)
        );
    }

    fn gate_row() -> LifecycleRow {
        let mut r = row(BeadState::Working);
        r.holds.insert(HoldKind::Ask);
        r
    }

    #[test_id(theb3is)]
    #[test]
    fn a_gate_bead_is_refused_every_close_on_marker_text_alone() {
        let r = gate_row();
        for kind in [
            BeadEventKind::Done {
                delivers: "d".into(),
            },
            BeadEventKind::Drop {
                reason: DropReason::Unwanted,
            },
            BeadEventKind::Supersede { by: "sp-2".into() },
            BeadEventKind::ContentOnBase { proof: "p".into() },
            BeadEventKind::Unhold {
                kind: HoldKind::Ask,
                break_glass: BreakGlass::default(),
            },
        ] {
            let out = apply(&r, &ev(BeadState::Working, 0, kind.clone()));
            assert!(!out.applied, "{kind:?}");
            assert_eq!(out.row, r);
            match out.refusal {
                Some(Refusal::AwaitingReply { exit, .. }) => {
                    assert!(exit.contains("reply"), "{exit}")
                }
                other => panic!("{kind:?}: {other:?}"),
            }
        }
    }

    #[test_id(tpug4d0)]
    #[test]
    fn a_gate_bead_closes_after_a_reply_event_carrying_a_message_id() {
        let r = gate_row();
        let replied = apply(
            &r,
            &ev(
                BeadState::Working,
                0,
                BeadEventKind::Reply {
                    message_id: "m-1".into(),
                },
            ),
        );
        assert!(replied.applied);
        assert!(!replied.row.holds.contains(&HoldKind::Ask));
        assert_eq!(replied.row.reason.as_deref(), Some("reply: m-1"));
        let closed = apply(
            &replied.row,
            &ev(
                BeadState::Working,
                replied.row.version,
                BeadEventKind::Done {
                    delivers: "d".into(),
                },
            ),
        );
        assert!(closed.applied);
        assert_eq!(closed.row.state, BeadState::Done);
    }

    #[test_id(tgushay)]
    #[test]
    fn a_withdrawn_ask_lifts_by_its_own_event_and_needs_an_ask() {
        let out = apply(
            &gate_row(),
            &ev(BeadState::Working, 0, BeadEventKind::AskWithdrawn),
        );
        assert!(out.applied);
        assert!(!out.row.holds.contains(&HoldKind::Ask));
        assert_eq!(out.row.reason.as_deref(), Some("ask withdrawn"));
        assert!(
            !apply(
                &row(BeadState::Working),
                &ev(BeadState::Working, 0, BeadEventKind::AskWithdrawn)
            )
            .applied
        );
    }

    #[test_id(t6rt6e2)]
    #[test]
    fn a_reply_needs_an_ask_and_a_message_id() {
        let none = apply(
            &row(BeadState::Working),
            &ev(
                BeadState::Working,
                0,
                BeadEventKind::Reply {
                    message_id: "m-1".into(),
                },
            ),
        );
        assert!(!none.applied);
        let blank = apply(
            &gate_row(),
            &ev(
                BeadState::Working,
                0,
                BeadEventKind::Reply {
                    message_id: String::new(),
                },
            ),
        );
        assert!(!blank.applied);
    }

    #[test_id(tcurayg)]
    #[test]
    fn hold_is_refused_on_a_terminal_row() {
        let r = row(BeadState::Landed);
        let out = apply(
            &r,
            &ev(
                BeadState::Landed,
                0,
                BeadEventKind::Hold {
                    kind: HoldKind::Poison,
                    cause: HoldCause::AttemptsExhausted,
                    detail: None,
                },
            ),
        );
        assert!(!out.applied);
        assert!(matches!(out.refusal, Some(Refusal::Terminal { .. })));
    }

    #[test_id(tjgp6cj)]
    #[test]
    fn content_on_base_lands_from_any_non_terminal_state() {
        for &state in &[
            BeadState::Ready,
            BeadState::Working,
            BeadState::Submitted,
            BeadState::Certified,
            BeadState::InDelivery,
            BeadState::Rework,
        ] {
            let r = row(state);
            let out = apply(
                &r,
                &ev(
                    state,
                    0,
                    BeadEventKind::ContentOnBase {
                        proof: "merge-tree-noop".into(),
                    },
                ),
            );
            assert!(out.applied, "{state:?} should land on content_on_base");
            assert_eq!(out.row.state, BeadState::Landed);
        }
    }

    #[test_id(texkodr)]
    #[test]
    fn supersede_and_drop_are_available_from_any_non_terminal_state() {
        for &state in &[BeadState::Ready, BeadState::Working, BeadState::Rework] {
            let r = row(state);
            let out = apply(
                &r,
                &ev(state, 0, BeadEventKind::Supersede { by: "sp-99".into() }),
            );
            assert!(out.applied);
            assert_eq!(out.row.state, BeadState::Superseded);

            let r = row(state);
            let out = apply(
                &r,
                &ev(
                    state,
                    0,
                    BeadEventKind::Drop {
                        reason: DropReason::Unwanted,
                    },
                ),
            );
            assert!(out.applied);
            assert_eq!(out.row.state, BeadState::Dropped);
        }
    }

    #[test_id(t2mqof6)]
    #[test]
    fn in_delivery_is_left_only_by_a_delivery_exit_event() {
        // The three delivery exit events are delivered/returned/requeued. The orthogonal
        // any-non-terminal-state events (content_on_base/supersede/drop) are the design's
        // own deliberate bypass — e.g. the Hel proving content already landed by a
        // squash merge the delivery machine never reconciled — so they are legitimate ways
        // to leave IN_DELIVERY too, just not *delivery* exits. Everything else must leave
        // the row in IN_DELIVERY or be refused outright (property test, design §7).
        let delivery_exits = [
            BeadEventKind::Delivered {
                merge_sha: "s".into(),
                proof: "p".into(),
            },
            BeadEventKind::Returned {
                reason: ReturnedReason::PushRejected,
            },
            BeadEventKind::Requeued {
                tip: "1111111111111111111111111111111111111111".into(),
                red: false,
                cause: None,
            },
        ];
        let other_legal_exits = [
            BeadEventKind::ContentOnBase { proof: "p".into() },
            BeadEventKind::Supersede { by: "sp-2".into() },
            BeadEventKind::Drop {
                reason: DropReason::Unwanted,
            },
        ];
        for kind in sample_kinds() {
            let mut r = row(BeadState::InDelivery);
            r.tip = Some("1111111111111111111111111111111111111111".into());
            let out = apply(&r, &ev(BeadState::InDelivery, r.version, kind.clone()));
            let is_delivery_exit = delivery_exits
                .iter()
                .any(|k| std::mem::discriminant(k) == std::mem::discriminant(&kind));
            let is_other_legal_exit = other_legal_exits
                .iter()
                .any(|k| std::mem::discriminant(k) == std::mem::discriminant(&kind));
            if is_delivery_exit || is_other_legal_exit {
                assert!(
                    out.applied,
                    "{kind:?} should be a legal exit from IN_DELIVERY"
                );
                assert_ne!(out.row.state, BeadState::InDelivery);
            } else {
                assert!(
                    !out.applied || out.row.state == BeadState::InDelivery,
                    "{kind:?} moved out of IN_DELIVERY without being an exit event"
                );
            }
        }
    }

    #[test_id(t6c7twm)]
    #[test]
    fn resubmitting_a_moved_tip_voids_certification_to_submitted() {
        let mut r = row(BeadState::Certified);
        r.tip = Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into());
        r.gate_key = Some("k1".into());
        let out = apply(
            &r,
            &ev(
                BeadState::Certified,
                r.version,
                BeadEventKind::Submit {
                    tip: "dddddddddddddddddddddddddddddddddddddddd".into(),
                },
            ),
        );
        assert!(out.applied);
        assert_eq!(out.row.state, BeadState::Submitted);
        assert_eq!(
            out.row.tip.as_deref(),
            Some("dddddddddddddddddddddddddddddddddddddddd")
        );
        assert_eq!(
            out.row.gate_key, None,
            "a voided certification carries no gate key forward"
        );
    }

    #[test_id(t5bfm3o)]
    #[test]
    fn resubmitting_the_same_tip_leaves_certification_standing() {
        let mut r = row(BeadState::Certified);
        r.tip = Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into());
        r.gate_key = Some("k1".into());
        let out = apply(
            &r,
            &ev(
                BeadState::Certified,
                r.version,
                BeadEventKind::Submit {
                    tip: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
                },
            ),
        );
        assert!(out.applied);
        assert_eq!(out.row.state, BeadState::Certified);
        assert_eq!(
            out.row.gate_key.as_deref(),
            Some("k1"),
            "an unchanged tip is not a change to void"
        );
    }

    #[test_id(t39x8mx)]
    #[test]
    fn a_moved_tip_resubmitted_while_submitted_replaces_the_pending_tip() {
        let mut r = row(BeadState::Submitted);
        r.tip = Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into());
        let out = apply(
            &r,
            &ev(
                BeadState::Submitted,
                r.version,
                BeadEventKind::Submit {
                    tip: "dddddddddddddddddddddddddddddddddddddddd".into(),
                },
            ),
        );
        assert!(out.applied);
        assert_eq!(
            (out.row.state, out.row.tip.as_deref()),
            (
                BeadState::Submitted,
                Some("dddddddddddddddddddddddddddddddddddddddd")
            )
        );
        // ...and a verdict on the new tip now applies, where one on the old tip is refused.
        let pass = apply(
            &out.row,
            &ev(
                BeadState::Submitted,
                out.row.version,
                BeadEventKind::GatePass {
                    tip: "dddddddddddddddddddddddddddddddddddddddd".into(),
                    gate_key: "k".into(),
                },
            ),
        );
        assert_eq!(pass.row.state, BeadState::Certified);
        let stale = apply(
            &out.row,
            &ev(
                BeadState::Submitted,
                out.row.version,
                BeadEventKind::GatePass {
                    tip: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
                    gate_key: "k".into(),
                },
            ),
        );
        assert!(
            !stale.applied,
            "a verdict on the replaced tip is TipMismatch"
        );
    }

    #[test_id(t8fgodm)]
    #[test]
    fn resubmitting_the_same_tip_while_submitted_is_a_no_op() {
        let mut r = row(BeadState::Submitted);
        r.tip = Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into());
        let out = apply(
            &r,
            &ev(
                BeadState::Submitted,
                r.version,
                BeadEventKind::Submit {
                    tip: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
                },
            ),
        );
        assert!(out.applied);
        assert_eq!(
            (out.row.state, out.row.tip.as_deref()),
            (
                BeadState::Submitted,
                Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
            )
        );
    }

    #[test_id(tmlahkb)]
    #[test]
    fn version_is_monotonic_across_a_chain_of_applied_events() {
        let mut r = row(BeadState::Ready);
        let mut last = r.version;
        let chain: Vec<(BeadState, BeadEventKind)> = vec![
            (
                BeadState::Ready,
                BeadEventKind::Claim {
                    holder: "h".into(),
                    lease_until: 1,
                    stack: Stack::new(),
                    stack_depth: 0,
                    stack_max_depth: 4,
                    persona: None,
                    directed: None,
                    account: None,
                    launch: None,
                },
            ),
            (
                BeadState::Working,
                BeadEventKind::Submit {
                    tip: "1111111111111111111111111111111111111111".into(),
                },
            ),
            (
                BeadState::Submitted,
                BeadEventKind::GatePass {
                    tip: "1111111111111111111111111111111111111111".into(),
                    gate_key: "k".into(),
                },
            ),
            (BeadState::Certified, BeadEventKind::Deliver),
            (
                BeadState::InDelivery,
                BeadEventKind::Delivered {
                    merge_sha: "s".into(),
                    proof: "p".into(),
                },
            ),
        ];
        for (expect, kind) in chain {
            let out = apply(&r, &ev(expect, r.version, kind));
            assert!(out.applied);
            assert!(out.row.version > last);
            last = out.row.version;
            r = out.row;
        }
        assert_eq!(r.state, BeadState::Landed);
    }

    // ── typed reasons (design reconciler-time-series-2026-09-27 §2a, row 2b) ──────────
    // The reconciler's rework-by-cause query must not invent its own reason list, so the
    // machine's own `returned`/`gate_red`/`hold`/`drop` reasons are closed enums, not free
    // text. These tests enumerate every variant of each reason enum against the transition
    // table, and prove an unrecognized reason is refused as evidence rather than silently
    // accepted — which today's code (`reason: String`) cannot do at all: any string, known
    // or not, applies.

    const ALL_GATE_RED_REASONS: [GateRedReason; 8] = [
        GateRedReason::SuitesFailed,
        GateRedReason::Syntax,
        GateRedReason::PolicyViolation,
        GateRedReason::NoRebase,
        GateRedReason::Timeout,
        GateRedReason::Confine,
        GateRedReason::PhantomBeadId,
        GateRedReason::ImageBuild,
    ];
    const ALL_RETURNED_REASONS: [ReturnedReason; 7] = [
        ReturnedReason::PrClosedUnmerged,
        ReturnedReason::PrChangesRequested,
        ReturnedReason::PushRejected,
        ReturnedReason::BatchEjected,
        ReturnedReason::BatchEjectedRed,
        ReturnedReason::BatchConflict,
        ReturnedReason::BaseWithdrawn,
    ];
    #[test_id(t9zqbzq)]
    #[test]
    fn submit_at_a_tip_a_round_ejected_red_is_refused_and_a_new_tip_is_accepted() {
        let mut r = row(BeadState::Working);
        r.tip = Some("eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee".into());
        r.state = BeadState::InDelivery;
        let ejected = apply(
            &r,
            &ev(
                BeadState::InDelivery,
                r.version,
                BeadEventKind::Returned {
                    reason: ReturnedReason::BatchEjectedRed,
                },
            ),
        );
        assert_eq!(
            (ejected.row.state, ejected.row.ejected_red_tip.as_deref()),
            (
                BeadState::Rework,
                Some("eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee")
            )
        );
        let claimed = apply(
            &ejected.row,
            &ev(
                BeadState::Rework,
                ejected.row.version,
                BeadEventKind::Claim {
                    holder: "h".into(),
                    lease_until: 9,
                    stack: Stack::new(),
                    stack_depth: 0,
                    stack_max_depth: 4,
                    persona: None,
                    directed: None,
                    account: None,
                    launch: None,
                },
            ),
        );
        assert_eq!(claimed.row.state, BeadState::Working);

        let again = apply(
            &claimed.row,
            &ev(
                BeadState::Working,
                claimed.row.version,
                BeadEventKind::Submit {
                    tip: "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee".into(),
                },
            ),
        );
        assert!(!again.applied);
        assert_eq!(
            again.refusal,
            Some(Refusal::EjectedRedTip {
                tip: "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee".into()
            })
        );
        assert_eq!(again.row, claimed.row, "a refusal leaves the row untouched");

        let fresh = apply(
            &claimed.row,
            &ev(
                BeadState::Working,
                claimed.row.version,
                BeadEventKind::Submit {
                    tip: "5555555555555555555555555555555555555555".into(),
                },
            ),
        );
        assert!(fresh.applied);
        assert_eq!(
            (fresh.row.state, fresh.row.tip.as_deref()),
            (
                BeadState::Submitted,
                Some("5555555555555555555555555555555555555555")
            )
        );
    }

    #[test_id(ts906x2)]
    #[test]
    fn every_path_into_rework_clears_the_dead_holder_and_lease() {
        let held = |state| {
            let mut r = row(state);
            r.tip = Some("1111111111111111111111111111111111111111".into());
            r.holder = Some("dwarf-x@1.2".into());
            r.persona = Some("mender".into());
            r.lease_until = Some(9_999_999_999);
            r
        };
        let cases = [
            (
                BeadState::InDelivery,
                BeadEventKind::Returned {
                    reason: ReturnedReason::BatchEjected,
                },
            ),
            (
                BeadState::InDelivery,
                BeadEventKind::Returned {
                    reason: ReturnedReason::BatchEjectedRed,
                },
            ),
            (
                BeadState::Submitted,
                BeadEventKind::GateRed {
                    tip: "1111111111111111111111111111111111111111".into(),
                    reason: GateRedReason::NoRebase,
                    step: None,
                    message: None,
                    deny: None,
                    run_started: None,
                },
            ),
            (
                BeadState::Certified,
                BeadEventKind::GateRed {
                    tip: "1111111111111111111111111111111111111111".into(),
                    reason: GateRedReason::NoRebase,
                    step: None,
                    message: None,
                    deny: None,
                    run_started: None,
                },
            ),
        ];
        for (state, kind) in cases {
            let r = held(state);
            let out = apply(&r, &ev(state, r.version, kind));
            assert_eq!(out.row.state, BeadState::Rework);
            assert_eq!(
                (out.row.holder, out.row.persona, out.row.lease_until),
                (None, None, None)
            );
        }
    }

    #[test_id(ttb2kcu)]
    #[test]
    fn a_red_gate_or_pr_check_eject_bars_the_tip_and_a_rebase_conflict_does_not() {
        let go = |state, kind| {
            let mut r = row(state);
            r.tip = Some("1111111111111111111111111111111111111111".into());
            apply(&r, &ev(state, r.version, kind)).row.ejected_red_tip
        };
        let red = |reason| BeadEventKind::GateRed {
            tip: "1111111111111111111111111111111111111111".into(),
            reason,
            step: None,
            message: None,
            deny: None,
            run_started: None,
        };
        for state in [BeadState::Submitted, BeadState::Certified] {
            assert_eq!(
                go(state, red(GateRedReason::SuitesFailed)).as_deref(),
                Some("1111111111111111111111111111111111111111"),
                "{state:?}"
            );
            assert_eq!(go(state, red(GateRedReason::NoRebase)), None, "{state:?}");
            assert_eq!(go(state, red(GateRedReason::Timeout)), None, "{state:?}");
        }
        let pr = BeadEventKind::Returned {
            reason: ReturnedReason::PrChangesRequested,
        };
        assert_eq!(
            go(BeadState::InDelivery, pr).as_deref(),
            Some("1111111111111111111111111111111111111111")
        );
    }

    #[test_id(trzol21)]
    #[test]
    fn a_known_red_tip_is_neither_delivered_nor_requeued_to_submitted() {
        let t = "1111111111111111111111111111111111111111";
        let mut r = row(BeadState::Submitted);
        r.tip = Some(t.into());
        r.ejected_red_tip = Some(t.into());
        let d = apply(
            &r,
            &ev(BeadState::Submitted, r.version, BeadEventKind::Deliver),
        );
        assert_eq!(d.refusal, Some(Refusal::EjectedRedTip { tip: t.into() }));
        let mut q = row(BeadState::InDelivery);
        q.tip = Some(t.into());
        q.ejected_red_tip = Some(t.into());
        let out = apply(
            &q,
            &ev(
                BeadState::InDelivery,
                q.version,
                BeadEventKind::Requeued {
                    tip: t.into(),
                    red: false,
                    cause: None,
                },
            ),
        );
        assert_eq!(out.row.state, BeadState::Rework);
        q.ejected_red_tip = None;
        let out = apply(
            &q,
            &ev(
                BeadState::InDelivery,
                q.version,
                BeadEventKind::Requeued {
                    tip: t.into(),
                    red: false,
                    cause: None,
                },
            ),
        );
        assert_eq!(out.row.state, BeadState::Submitted);
    }

    #[test_id(tlo98og)]
    #[test]
    fn absolving_a_red_tip_needs_evidence_and_readmits_the_tip() {
        let t = "1111111111111111111111111111111111111111";
        let glass = |evidence: &str, tip: &str| BreakGlass {
            reason: "infra red".into(),
            evidence: evidence.into(),
            evidence_tip: tip.into(),
        };
        let go = |r: &LifecycleRow, g: BreakGlass| {
            let mut e = ev(
                r.state,
                r.version,
                BeadEventKind::Absolve {
                    tip: t.into(),
                    break_glass: g,
                },
            );
            e.actor = "concierge".into();
            apply(r, &e)
        };
        for state in [BeadState::Rework, BeadState::Certified] {
            let mut r = row(state);
            r.tip = Some(t.into());
            r.ejected_red_tip = Some(t.into());
            assert!(
                matches!(
                    go(&r, glass("", t)).refusal,
                    Some(Refusal::BreakGlassIncomplete { .. })
                ),
                "{state:?}"
            );
            assert!(
                matches!(
                    go(
                        &r,
                        glass("rerun green", "2222222222222222222222222222222222222222")
                    )
                    .refusal,
                    Some(Refusal::BreakGlassIncomplete { .. })
                ),
                "{state:?}"
            );
            let ok = go(&r, glass("sccache timeout before any suite", t));
            assert!(ok.applied && ok.row.ejected_red_tip.is_none(), "{state:?}");
            assert_eq!(
                ok.row.state,
                if state == BeadState::Rework {
                    BeadState::Submitted
                } else {
                    state
                }
            );
        }
        let mut clean = row(BeadState::Certified);
        clean.tip = Some(t.into());
        assert!(
            !go(&clean, glass("e", t)).applied,
            "nothing recorded, nothing to absolve"
        );
    }

    #[test_id(thrw2ko)]
    #[test]
    fn a_withdrawn_red_is_recorded_again_only_by_a_gate_run_that_started_after_the_withdrawal() {
        let t = "1111111111111111111111111111111111111111";
        let mut red = row(BeadState::Rework);
        red.tip = Some(t.into());
        red.ejected_red_tip = Some(t.into());
        let mut absolve = ev(
            red.state,
            red.version,
            BeadEventKind::Absolve {
                tip: t.into(),
                break_glass: BreakGlass {
                    reason: "host load".into(),
                    evidence: "rerun green".into(),
                    evidence_tip: t.into(),
                },
            },
        );
        absolve.actor = "concierge".into();
        absolve.at = Some(100);
        let cleared = apply(&red, &absolve).row;
        let record = |run_started| {
            apply(
                &cleared,
                &ev(
                    cleared.state,
                    cleared.version,
                    BeadEventKind::GateRed {
                        tip: t.into(),
                        reason: GateRedReason::SuitesFailed,
                        step: None,
                        message: None,
                        deny: None,
                        run_started,
                    },
                ),
            )
        };
        for old in [0, 99, 100] {
            let out = record(Some(old));
            assert_eq!(
                out.refusal,
                Some(Refusal::RedWithdrawn {
                    tip: t.into(),
                    at: 100
                }),
                "{old}"
            );
            assert_eq!(out.row, cleared);
        }
        assert!(record(Some(101)).applied);
        assert!(record(None).applied, "a red no gate run produced");
    }

    #[test_id(tnn95t1)]
    #[test]
    fn a_pr_red_bead_resubmitted_at_the_same_tip_is_refused() {
        let mut r = row(BeadState::Submitted);
        r.tip = Some("1111111111111111111111111111111111111111".into());
        let red = apply(
            &r,
            &ev(
                BeadState::Submitted,
                r.version,
                BeadEventKind::GateRed {
                    tip: "1111111111111111111111111111111111111111".into(),
                    reason: GateRedReason::SuitesFailed,
                    step: None,
                    message: None,
                    deny: None,
                    run_started: None,
                },
            ),
        );
        let claimed = apply(
            &red.row,
            &ev(
                BeadState::Rework,
                red.row.version,
                BeadEventKind::Claim {
                    holder: "h".into(),
                    lease_until: 9,
                    stack: Stack::new(),
                    stack_depth: 0,
                    stack_max_depth: 4,
                    persona: None,
                    directed: None,
                    account: None,
                    launch: None,
                },
            ),
        );
        let again = apply(
            &claimed.row,
            &ev(
                BeadState::Working,
                claimed.row.version,
                BeadEventKind::Submit {
                    tip: "1111111111111111111111111111111111111111".into(),
                },
            ),
        );
        assert_eq!(
            again.refusal,
            Some(Refusal::EjectedRedTip {
                tip: "1111111111111111111111111111111111111111".into()
            })
        );
    }

    #[test_id(tq21ukh)]
    #[test]
    fn an_ejection_that_was_not_red_does_not_bar_the_tip() {
        let mut r = row(BeadState::InDelivery);
        r.tip = Some("1111111111111111111111111111111111111111".into());
        let ejected = apply(
            &r,
            &ev(
                BeadState::InDelivery,
                r.version,
                BeadEventKind::Returned {
                    reason: ReturnedReason::BatchEjected,
                },
            ),
        );
        assert_eq!(ejected.row.ejected_red_tip, None);
    }

    const ALL_DROP_REASONS: [DropReason; 3] = [
        DropReason::ClosedNoBranch,
        DropReason::Unwanted,
        DropReason::Cleared,
    ];
    const ALL_HOLD_CAUSES: [HoldCause; 6] = [
        HoldCause::AttemptsExhausted,
        HoldCause::OperatorQuestion,
        HoldCause::UnlandedBlocker,
        HoldCause::NoProgressBackoff,
        HoldCause::SupersedeRequest,
        HoldCause::ManualHold,
    ];

    #[test_id(tomvpsv)]
    #[test]
    fn every_gate_red_reason_moves_submitted_to_rework_and_is_recorded() {
        for reason in ALL_GATE_RED_REASONS {
            let mut r = row(BeadState::Submitted);
            r.tip = Some("1111111111111111111111111111111111111111".into());
            let out = apply(
                &r,
                &ev(
                    BeadState::Submitted,
                    0,
                    BeadEventKind::GateRed {
                        tip: "1111111111111111111111111111111111111111".into(),
                        reason,
                        step: None,
                        message: None,
                        deny: None,
                        run_started: None,
                    },
                ),
            );
            assert!(out.applied, "{reason:?} should move SUBMITTED to REWORK");
            assert_eq!(out.row.state, BeadState::Rework);
            assert_eq!(out.row.reason.as_deref(), Some(reason.as_str()));
        }
    }

    #[test_id(tqdg8ar)]
    #[test]
    fn a_certified_bead_that_no_longer_merges_returns_to_rework_on_its_own_tip() {
        let mut r = row(BeadState::Certified);
        r.tip = Some("1111111111111111111111111111111111111111".into());
        r.gate_key = Some("k".into());
        let red = BeadEventKind::GateRed {
            tip: "1111111111111111111111111111111111111111".into(),
            reason: GateRedReason::NoRebase,
            step: None,
            message: None,
            deny: None,
            run_started: None,
        };
        let out = apply(&r, &ev(BeadState::Certified, r.version, red));
        assert!(out.applied);
        assert_eq!(
            (
                out.row.state,
                out.row.reason.as_deref(),
                out.row.gate_key.as_deref()
            ),
            (BeadState::Rework, Some("no-rebase"), None)
        );
        let stale = BeadEventKind::GateRed {
            tip: "0000000000000000000000000000000000000000".into(),
            reason: GateRedReason::NoRebase,
            step: None,
            message: None,
            deny: None,
            run_started: None,
        };
        let out = apply(&r, &ev(BeadState::Certified, r.version, stale));
        assert!(matches!(out.refusal, Some(Refusal::TipMismatch { .. })));
    }

    #[test_id(tksggp1)]
    #[test]
    fn every_returned_reason_moves_in_delivery_to_rework_and_is_recorded() {
        for reason in ALL_RETURNED_REASONS {
            let mut r = row(BeadState::InDelivery);
            r.tip = Some("1111111111111111111111111111111111111111".into());
            let out = apply(
                &r,
                &ev(BeadState::InDelivery, 0, BeadEventKind::Returned { reason }),
            );
            assert!(out.applied, "{reason:?} should move IN_DELIVERY to REWORK");
            assert_eq!(out.row.state, BeadState::Rework);
            assert_eq!(out.row.reason.as_deref(), Some(reason.as_str()));
        }
    }

    #[test_id(t7il4m0)]
    #[test]
    fn every_drop_reason_drops_a_ready_bead_and_is_recorded() {
        for reason in ALL_DROP_REASONS {
            let r = row(BeadState::Ready);
            let out = apply(&r, &ev(BeadState::Ready, 0, BeadEventKind::Drop { reason }));
            assert!(out.applied, "{reason:?} should drop a READY bead");
            assert_eq!(out.row.state, BeadState::Dropped);
            assert_eq!(out.row.reason.as_deref(), Some(reason.as_str()));
        }
    }

    #[test_id(tvm9bhd)]
    #[test]
    fn a_retired_item_is_dropped_with_its_text_unless_it_is_in_delivery() {
        for state in [BeadState::Ready, BeadState::Rework, BeadState::Working] {
            let out = apply(
                &row(state),
                &ev(
                    state,
                    0,
                    BeadEventKind::Retire {
                        why: "ended".into(),
                    },
                ),
            );
            assert!(out.applied, "{state:?}");
            assert_eq!(out.row.state, BeadState::Dropped);
            assert_eq!(out.row.reason.as_deref(), Some("ended"));
        }
        for state in [
            BeadState::Submitted,
            BeadState::Certified,
            BeadState::Dropped,
        ] {
            let out = apply(
                &row(state),
                &ev(
                    state,
                    0,
                    BeadEventKind::Retire {
                        why: "ended".into(),
                    },
                ),
            );
            assert!(!out.applied, "{state:?}");
        }
    }

    #[test_id(tfivixs)]
    #[test]
    fn every_hold_cause_holds_a_ready_bead_and_is_recorded() {
        for cause in ALL_HOLD_CAUSES {
            let r = row(BeadState::Ready);
            let out = apply(
                &r,
                &ev(
                    BeadState::Ready,
                    0,
                    BeadEventKind::Hold {
                        kind: HoldKind::Manual,
                        cause,
                        detail: Some("parked by hand".into()),
                    },
                ),
            );
            assert!(out.applied, "{cause:?} should hold a READY bead");
            assert!(out.row.holds.contains(&HoldKind::Manual));
            assert_eq!(out.row.reason.as_deref(), Some("parked by hand"));
        }
    }

    #[test_id(tahes9v)]
    #[test]
    fn a_manual_hold_needs_a_reason_that_is_not_a_bead_id_or_a_snooze() {
        let manual = |detail: Option<&str>| {
            apply(
                &row(BeadState::Ready),
                &ev(
                    BeadState::Ready,
                    0,
                    BeadEventKind::Hold {
                        kind: HoldKind::Manual,
                        cause: HoldCause::ManualHold,
                        detail: detail.map(String::from),
                    },
                ),
            )
        };
        for bad in [
            None,
            Some(""),
            Some("  "),
            Some("sp-abc12"),
            Some(" sp-abc12.3 "),
            Some("snooze-until:99"),
        ] {
            let out = manual(bad);
            assert!(!out.applied, "{bad:?} must be refused");
            assert!(
                matches!(out.refusal, Some(Refusal::ManualHoldReason { .. })),
                "{bad:?}"
            );
            assert!(out.row.holds.is_empty());
        }
        let Some(Refusal::ManualHoldReason { exit, .. }) = manual(Some("sp-abc12")).refusal else {
            panic!()
        };
        assert!(exit.contains("bead.sh dep add"), "{exit}");
        assert!(manual(Some("waiting on sp-abc12 and the vendor")).applied);
        assert!(manual(Some("repeat offender, parked by the Concierge")).applied);
    }

    #[test_id(t6lklky)]
    #[test]
    fn a_claim_ends_a_wait_hold_and_a_later_hold_stays() {
        let claim = || BeadEventKind::Claim {
            holder: "dwarf".into(),
            lease_until: 9,
            stack: Default::default(),
            stack_depth: 0,
            stack_max_depth: 0,
            persona: None,
            directed: None,
            account: None,
            launch: None,
        };
        for state in [BeadState::Ready, BeadState::Rework] {
            let mut r = row(state);
            r.holds.insert(HoldKind::Wait);
            r.holds.insert(HoldKind::Ask);
            let out = apply(&r, &ev(state, 0, claim()));
            assert!(out.applied, "{state:?}: {:?}", out.refusal);
            assert!(
                !out.row.holds.contains(&HoldKind::Wait),
                "{state:?} claim keeps the wait"
            );
            assert!(
                out.row.holds.contains(&HoldKind::Ask),
                "{state:?} claim drops only the wait"
            );
            let held = apply(
                &out.row,
                &ev(
                    BeadState::Working,
                    out.row.version,
                    BeadEventKind::Hold {
                        kind: HoldKind::Wait,
                        cause: HoldCause::UnlandedBlocker,
                        detail: Some("snooze-until:99".into()),
                    },
                ),
            );
            assert!(
                held.applied && held.row.holds.contains(&HoldKind::Wait),
                "{state:?}: a hold after the claim stays"
            );
        }
    }

    #[test_id(t0afy00)]
    #[test]
    fn a_wait_hold_may_carry_a_bead_id_or_a_snooze_and_a_legacy_operator_event_still_replays() {
        for d in ["sp-abc12", "snooze-until:99"] {
            let out = apply(
                &row(BeadState::Ready),
                &ev(
                    BeadState::Ready,
                    0,
                    BeadEventKind::Hold {
                        kind: HoldKind::Wait,
                        cause: HoldCause::UnlandedBlocker,
                        detail: Some(d.into()),
                    },
                ),
            );
            assert!(out.applied, "{d}");
        }
        let old: BeadEventKind = serde_json::from_str(
            r#"{"Hold":{"kind":"Operator","cause":"manual-hold","detail":"x"}}"#,
        )
        .unwrap();
        assert!(matches!(
            old,
            BeadEventKind::Hold {
                kind: HoldKind::Manual,
                ..
            }
        ));
        assert_eq!(HoldKind::from_str("manual"), Some(HoldKind::Manual));
        assert_eq!(HoldKind::from_str("operator"), None);
    }

    #[test_id(t2gtwd4)]
    #[test]
    fn a_manual_hold_records_its_raise_and_a_manual_unhold_clears_it() {
        let hold = |cause, detail: &str, at: i64| BeadEvent {
            at: Some(at),
            ..ev(
                BeadState::Ready,
                at as u64 / 10 - 1,
                BeadEventKind::Hold {
                    kind: HoldKind::Manual,
                    cause,
                    detail: Some(detail.into()),
                },
            )
        };
        let first = apply(
            &row(BeadState::Ready),
            &hold(HoldCause::ManualHold, "parked by hand", 10),
        );
        assert_eq!(
            first.row.manual_hold,
            Some(ManualHold {
                at: Some(10),
                cause: HoldCause::ManualHold,
                detail: Some("parked by hand".into())
            })
        );
        let second = apply(
            &first.row,
            &hold(HoldCause::SupersedeRequest, "sp-9999", 20),
        );
        assert_eq!(
            second.row.manual_hold,
            Some(ManualHold {
                at: Some(20),
                cause: HoldCause::SupersedeRequest,
                detail: Some("sp-9999".into())
            })
        );
        let other = |kind, cause| {
            apply(
                &second.row,
                &ev(
                    BeadState::Ready,
                    2,
                    BeadEventKind::Hold {
                        kind,
                        cause,
                        detail: None,
                    },
                ),
            )
        };
        for (kind, cause) in [
            (HoldKind::Wait, HoldCause::UnlandedBlocker),
            (HoldKind::Poison, HoldCause::AttemptsExhausted),
            (HoldKind::Ask, HoldCause::OperatorQuestion),
        ] {
            assert_eq!(
                other(kind, cause).row.manual_hold,
                second.row.manual_hold,
                "{kind:?}"
            );
        }
        let off = apply(
            &second.row,
            &ev(
                BeadState::Ready,
                2,
                BeadEventKind::Unhold {
                    kind: HoldKind::Manual,
                    break_glass: Default::default(),
                },
            ),
        );
        assert!(off.applied);
        assert_eq!(off.row.manual_hold, None);
        let dropped = apply(
            &second.row,
            &ev(
                BeadState::Ready,
                2,
                BeadEventKind::Drop {
                    reason: DropReason::Unwanted,
                },
            ),
        );
        assert!(
            dropped.applied && dropped.row.holds.is_empty(),
            "{dropped:?}"
        );
        assert_eq!(
            dropped.row.manual_hold, None,
            "a terminal row keeps no raise with no hold behind it"
        );
    }

    fn step(r: &LifecycleRow, kind: BeadEventKind) -> LifecycleRow {
        let out = send(r, kind);
        assert!(out.applied, "{:?}", out.refusal);
        out.row
    }

    fn held_manually(r: &LifecycleRow, cause: HoldCause, detail: Option<&str>) -> LifecycleRow {
        step(
            r,
            BeadEventKind::Hold {
                kind: HoldKind::Manual,
                cause,
                detail: detail.map(String::from),
            },
        )
    }

    fn unheld(r: &LifecycleRow, break_glass: BreakGlass) -> LifecycleRow {
        step(
            r,
            BeadEventKind::Unhold {
                kind: HoldKind::Manual,
                break_glass,
            },
        )
    }

    #[test_id(t0k8348)]
    #[test]
    fn a_lifted_manual_holds_text_does_not_stay_as_the_reason_through_claim_and_submit() {
        let text = "after sp-abc lands";
        let held = held_manually(&row(BeadState::Ready), HoldCause::Sequencing, Some(text));
        let off = unheld(&held, BreakGlass::default());
        assert_eq!(off.reason, None);
        let claimed = step(&off, claim());
        assert_ne!(claimed.reason.as_deref(), Some(text));
        let submitted = step(&claimed, BeadEventKind::Submit { tip: TIP.into() });
        assert_ne!(submitted.reason.as_deref(), Some(text));
    }

    #[test_id(t8bq6vq)]
    #[test]
    fn a_lifted_hold_with_no_detail_clears_the_cause_token_it_wrote() {
        let held = held_manually(&row(BeadState::Ready), HoldCause::SupersedeRequest, None);
        assert_eq!(held.reason.as_deref(), Some("supersede-request"));
        assert_eq!(unheld(&held, BreakGlass::default()).reason, None);
    }

    #[test_id(tbvqla2)]
    #[test]
    fn a_reason_written_while_a_manual_hold_stands_survives_the_unhold() {
        let held = held_manually(
            &row(BeadState::Ready),
            HoldCause::Sequencing,
            Some("after sp-abc lands"),
        );
        let waiting = step(
            &held,
            BeadEventKind::Hold {
                kind: HoldKind::Wait,
                cause: HoldCause::UnlandedBlocker,
                detail: Some("blocked on the base".into()),
            },
        );
        let off = unheld(&waiting, BreakGlass::default());
        assert_eq!(off.reason.as_deref(), Some("blocked on the base"));
    }

    #[test_id(te70ymw)]
    #[test]
    fn unholding_an_ejected_red_tip_leaves_the_break_glass_stamp_as_the_reason() {
        let mut red = row(BeadState::Rework);
        red.tip = Some(TIP.into());
        red.ejected_red_tip = Some(TIP.into());
        let held = held_manually(&red, HoldCause::Verification, Some("checked by hand"));
        let off = unheld(&held, bg(TIP));
        let want = bg(TIP).stamp(&ev(BeadState::Rework, 0, BeadEventKind::Release).actor, TIP);
        assert_eq!(off.reason, Some(want));
    }

    #[test_id(t60nl8i)]
    #[test]
    fn an_ask_hold_records_its_raise_and_a_reply_a_withdrawal_or_a_terminal_move_clears_it() {
        let hold = |r: &LifecycleRow, kind, at: i64| BeadEvent {
            at: Some(at),
            ..ev(
                BeadState::Ready,
                r.version,
                BeadEventKind::Hold {
                    kind,
                    cause: HoldCause::OperatorQuestion,
                    detail: Some("why".into()),
                },
            )
        };
        let first = apply(
            &row(BeadState::Ready),
            &hold(&row(BeadState::Ready), HoldKind::Ask, 10),
        );
        assert_eq!(first.row.ask_since, Some(10));
        let second = apply(&first.row, &hold(&first.row, HoldKind::Ask, 20));
        assert_eq!(second.row.ask_since, Some(20));
        let undated = apply(
            &row(BeadState::Ready),
            &ev(
                BeadState::Ready,
                0,
                BeadEventKind::Hold {
                    kind: HoldKind::Ask,
                    cause: HoldCause::OperatorQuestion,
                    detail: None,
                },
            ),
        );
        assert_eq!(
            undated.row.ask_since,
            Some(0),
            "an Ask hold with no time is still ask-held with a raise, as its audit says"
        );
        for kind in [HoldKind::Wait, HoldKind::Manual, HoldKind::Poison] {
            assert_eq!(
                apply(&second.row, &hold(&second.row, kind, 30))
                    .row
                    .ask_since,
                Some(20),
                "{kind:?}"
            );
        }
        let replied = apply(
            &second.row,
            &ev(
                BeadState::Ready,
                second.row.version,
                BeadEventKind::Reply {
                    message_id: "m-1".into(),
                },
            ),
        );
        assert!(replied.applied, "{replied:?}");
        assert_eq!(replied.row.ask_since, None);
        let withdrawn = apply(
            &second.row,
            &ev(
                BeadState::Ready,
                second.row.version,
                BeadEventKind::AskWithdrawn,
            ),
        );
        assert!(withdrawn.applied, "{withdrawn:?}");
        assert_eq!(withdrawn.row.ask_since, None);
        let mut stale = second.row.clone();
        stale.holds.clear();
        let dropped = apply(
            &stale,
            &ev(
                BeadState::Ready,
                stale.version,
                BeadEventKind::Drop {
                    reason: DropReason::Unwanted,
                },
            ),
        );
        assert!(dropped.applied, "{dropped:?}");
        assert_eq!(dropped.row.ask_since, None, "a terminal row keeps no raise");
    }

    #[test_id(tnteyxy)]
    #[test]
    fn hold_detail_overrides_the_causes_own_name_in_the_row() {
        // work.rs's superseded-by asks the operator to confirm against a specific successor
        // id, which the row's `reason` must still show — the category alone (`cause.as_str()`)
        // would lose it. `detail` carries it alongside `cause`, never inside it.
        let r = row(BeadState::Ready);
        let out = apply(
            &r,
            &ev(
                BeadState::Ready,
                0,
                BeadEventKind::Hold {
                    kind: HoldKind::Manual,
                    cause: HoldCause::SupersedeRequest,
                    detail: Some("sp-9999".into()),
                },
            ),
        );
        assert!(out.applied);
        assert_eq!(out.row.reason.as_deref(), Some("sp-9999"));
    }

    // ── stacked dependents (design stacked-dependents-2026-09-28 §1) ──────────────────

    fn claim_ev(
        expect: BeadState,
        version: Version,
        stack: Stack,
        stack_depth: u32,
        stack_max_depth: u32,
    ) -> BeadEvent {
        ev(
            expect,
            version,
            BeadEventKind::Claim {
                holder: "dwarf-1".into(),
                lease_until: 100,
                stack,
                stack_depth,
                stack_max_depth,
                persona: None,
                directed: None,
                account: None,
                launch: None,
            },
        )
    }

    #[test_id(t4kvw7s)]
    #[test]
    fn claim_records_the_proposed_stack_and_depth() {
        let r = row(BeadState::Ready);
        let mut stack = Stack::new();
        stack.insert(
            "sp-a".into(),
            "8888888888888888888888888888888888888888".into(),
        );
        let out = apply(&r, &claim_ev(BeadState::Ready, 0, stack.clone(), 1, 4));
        assert!(out.applied);
        assert_eq!(out.row.stack, stack);
        assert_eq!(out.row.stack_depth, 1);
    }

    fn stack_of(tip: &str) -> Stack {
        let mut stack = Stack::new();
        stack.insert("sp-a".into(), tip.into());
        stack
    }

    fn stacked_red_row() -> LifecycleRow {
        let claimed = apply(
            &row(BeadState::Ready),
            &claim_ev(
                BeadState::Ready,
                0,
                stack_of("8888888888888888888888888888888888888888"),
                1,
                4,
            ),
        )
        .row;
        let submitted = apply(
            &claimed,
            &ev(
                BeadState::Working,
                claimed.version,
                BeadEventKind::Submit {
                    tip: "1111111111111111111111111111111111111111".into(),
                },
            ),
        )
        .row;
        let red = apply(
            &submitted,
            &ev(
                BeadState::Submitted,
                submitted.version,
                BeadEventKind::GateRed {
                    tip: "1111111111111111111111111111111111111111".into(),
                    reason: GateRedReason::SuitesFailed,
                    step: None,
                    message: None,
                    deny: None,
                    run_started: None,
                },
            ),
        );
        assert!(red.applied);
        red.row
    }

    #[test_id(tfxxw9c)]
    #[test]
    fn a_stacked_claim_after_gate_red_is_refused_while_the_base_is_unchanged() {
        let r = stacked_red_row();
        assert_eq!(r.state, BeadState::Rework);
        let out = apply(
            &r,
            &claim_ev(
                BeadState::Rework,
                r.version,
                stack_of("8888888888888888888888888888888888888888"),
                1,
                4,
            ),
        );
        assert!(!out.applied);
        assert_eq!(out.row, r);
        assert!(
            matches!(out.refusal, Some(Refusal::StackUnchanged { ref prereqs }) if prereqs == &["sp-a".to_string()])
        );
    }

    #[test_id(tsi4wup)]
    #[test]
    fn a_stacked_claim_after_gate_red_is_allowed_once_the_base_moves() {
        let r = stacked_red_row();
        assert!(
            apply(
                &r,
                &claim_ev(BeadState::Rework, r.version, stack_of("tip-b"), 1, 4)
            )
            .applied
        );
        assert!(
            apply(
                &r,
                &claim_ev(BeadState::Rework, r.version, Stack::new(), 0, 4)
            )
            .applied
        );
    }

    #[test_id(twpoxf0)]
    #[test]
    fn an_unstacked_or_non_gate_red_rework_claim_is_unaffected() {
        let mut r = stacked_red_row();
        r.stack = Stack::new();
        assert!(
            apply(
                &r,
                &claim_ev(BeadState::Rework, r.version, Stack::new(), 0, 4)
            )
            .applied
        );
        let mut r = stacked_red_row();
        r.reason = Some("base_withdrawn: sp-a tip-a".into());
        assert!(
            apply(
                &r,
                &claim_ev(
                    BeadState::Rework,
                    r.version,
                    stack_of("8888888888888888888888888888888888888888"),
                    1,
                    4
                )
            )
            .applied
        );
    }

    #[test_id(txic1th)]
    #[test]
    fn of_two_racing_claims_exactly_one_holds() {
        let r = row(BeadState::Ready);
        let first = apply(
            &r,
            &claim_ev(BeadState::Ready, r.version, Stack::new(), 0, 4),
        );
        assert!(first.applied);
        let second = apply(
            &first.row,
            &claim_ev(BeadState::Ready, r.version, Stack::new(), 0, 4),
        );
        assert!(!second.applied);
        assert!(matches!(
            second.refusal,
            Some(Refusal::ExpectMismatch { .. } | Refusal::StaleVersion { .. })
        ));
        assert_eq!(second.row.holder, first.row.holder);
    }

    #[test_id(tq6x51y)]
    #[test]
    fn depth_at_the_ceiling_is_allowed_one_past_it_is_refused() {
        let r = row(BeadState::Ready);
        let out = apply(&r, &claim_ev(BeadState::Ready, 0, Stack::new(), 4, 4));
        assert!(out.applied, "depth == max must be allowed");

        let r = row(BeadState::Ready);
        let out = apply(&r, &claim_ev(BeadState::Ready, 0, Stack::new(), 5, 4));
        assert!(!out.applied, "depth == max + 1 must be refused");
        assert_eq!(out.row, r, "a refused claim must not mutate the row");
        assert!(matches!(
            out.refusal,
            Some(Refusal::DepthExceeded { depth: 5, max: 4 })
        ));
    }

    #[test_id(tzsaol7)]
    #[test]
    fn stack_max_depth_zero_reproduces_todays_behaviour_no_stacking_allowed() {
        let r = row(BeadState::Ready);
        let out = apply(&r, &claim_ev(BeadState::Ready, 0, Stack::new(), 0, 0));
        assert!(
            out.applied,
            "an unstacked claim (depth 0) is still legal at the zero ceiling"
        );

        let r = row(BeadState::Ready);
        let mut stack = Stack::new();
        stack.insert(
            "sp-a".into(),
            "8888888888888888888888888888888888888888".into(),
        );
        let out = apply(&r, &claim_ev(BeadState::Ready, 0, stack, 1, 0));
        assert!(
            !out.applied,
            "any depth above zero is refused when stack_max_depth is 0"
        );
    }

    #[test_id(tcy73hy)]
    #[test]
    fn a_config_ceiling_above_four_would_be_refused_by_the_schema_this_crate_only_enforces_the_number_given(
    ) {
        // The hard ceiling of 4 is spira-config's own schema job (ceiling 4, per Ryan
        // 2026-09-28); this crate enforces whatever `stack_max_depth` the event carries,
        // exactly as it enforces `lease_until` without knowing where it came from.
        let r = row(BeadState::Ready);
        let out = apply(&r, &claim_ev(BeadState::Ready, 0, Stack::new(), 5, 5));
        assert!(out.applied, "this crate trusts the ceiling it is given");
    }

    #[test_id(tcjibwv)]
    #[test]
    fn stale_stack_entries_reports_a_prerequisite_whose_tip_moved() {
        let mut stack = Stack::new();
        stack.insert(
            "sp-a".into(),
            "4444444444444444444444444444444444444444".into(),
        );
        stack.insert(
            "sp-b".into(),
            "7777777777777777777777777777777777777777".into(),
        );

        let mut prereq_a = row(BeadState::Certified);
        prereq_a.bead_id = "sp-a".into();
        prereq_a.tip = Some("3333333333333333333333333333333333333333".into());
        let mut prereq_b = row(BeadState::Certified);
        prereq_b.bead_id = "sp-b".into();
        prereq_b.tip = Some("7777777777777777777777777777777777777777".into());

        let stale = stale_stack_entries(&stack, &[prereq_a, prereq_b]);
        assert_eq!(stale.len(), 1);
        assert_eq!(stale[0].prereq, "sp-a");
        assert_eq!(
            stale[0].given_tip,
            "4444444444444444444444444444444444444444"
        );
        assert_eq!(
            stale[0].current_tip.as_deref(),
            Some("3333333333333333333333333333333333333333")
        );
    }

    #[test_id(t9ff3xo)]
    #[test]
    fn stale_stack_entries_is_empty_when_every_tip_still_matches() {
        let mut stack = Stack::new();
        stack.insert(
            "sp-a".into(),
            "8888888888888888888888888888888888888888".into(),
        );
        let mut prereq_a = row(BeadState::Certified);
        prereq_a.bead_id = "sp-a".into();
        prereq_a.tip = Some("8888888888888888888888888888888888888888".into());

        assert!(stale_stack_entries(&stack, &[prereq_a]).is_empty());
    }

    #[test_id(t1dcqse)]
    #[test]
    fn stale_stack_entries_reports_a_prerequisite_with_no_row_at_all() {
        let mut stack = Stack::new();
        stack.insert("sp-gone".into(), "tip-x".into());
        let stale = stale_stack_entries(&stack, &[]);
        assert_eq!(stale.len(), 1);
        assert_eq!(stale[0].current_tip, None);
    }

    fn claimed_row(state: BeadState, prereq: &str, tip: &str) -> LifecycleRow {
        let mut r = row(state);
        r.stack.insert(prereq.into(), tip.into());
        r.stack_depth = 1;
        r.tip = Some("6666666666666666666666666666666666666666".into());
        r
    }

    #[test_id(t8qemdn)]
    #[test]
    fn submit_is_refused_once_the_prerequisite_row_shows_the_stack_is_stale() {
        let r = claimed_row(
            BeadState::Working,
            "sp-a",
            "4444444444444444444444444444444444444444",
        );
        let mut prereq = row(BeadState::Certified);
        prereq.bead_id = "sp-a".into();
        prereq.tip = Some("3333333333333333333333333333333333333333".into());

        let refusal = submit_refusal_for_stale_stack(&r, &[prereq.clone()]);
        assert!(
            matches!(refusal, Some(Refusal::StackStale { .. })),
            "a withdrawn tip must block submit"
        );

        prereq.tip = Some("4444444444444444444444444444444444444444".into());
        assert_eq!(
            submit_refusal_for_stale_stack(&r, &[prereq]),
            None,
            "a fresh stack must not block submit"
        );
    }

    #[test_id(tawm10r)]
    #[test]
    fn a_landed_prerequisite_is_never_stale_but_a_sent_back_one_is() {
        let stack = Stack::from([("sp-a".to_string(), "4".repeat(40))]);
        let mut prereq = row(BeadState::Landed);
        prereq.bead_id = "sp-a".into();
        prereq.tip = Some("3".repeat(40));
        let r = claimed_row(BeadState::Working, "sp-a", &"4".repeat(40));
        assert_eq!(
            claim_refusal_for_stale_stack(&stack, &[prereq.clone()]),
            None
        );
        assert_eq!(submit_refusal_for_stale_stack(&r, &[prereq.clone()]), None);
        for state in [BeadState::Rework, BeadState::Superseded, BeadState::Dropped] {
            prereq.state = state;
            assert!(matches!(
                claim_refusal_for_stale_stack(&stack, &[prereq.clone()]),
                Some(Refusal::StackStale { .. })
            ));
            assert!(matches!(
                submit_refusal_for_stale_stack(&r, &[prereq.clone()]),
                Some(Refusal::StackStale { .. })
            ));
        }
    }

    #[test_id(tzk2413)]
    #[test]
    fn claim_is_refused_when_the_proposed_stack_is_already_stale() {
        let mut stack = Stack::new();
        stack.insert(
            "sp-a".into(),
            "4444444444444444444444444444444444444444".into(),
        );
        let mut prereq = row(BeadState::Certified);
        prereq.bead_id = "sp-a".into();
        prereq.tip = Some("3333333333333333333333333333333333333333".into());

        let refusal = claim_refusal_for_stale_stack(&stack, &[prereq.clone()]);
        assert!(
            matches!(refusal, Some(Refusal::StackStale { .. })),
            "a claim proposing an already-superseded tip must be refused"
        );

        prereq.tip = Some("4444444444444444444444444444444444444444".into());
        assert_eq!(
            claim_refusal_for_stale_stack(&stack, &[prereq]),
            None,
            "a fresh proposal must not be refused"
        );
    }

    #[test_id(tdn0q1s)]
    #[test]
    fn a_red_verdict_at_the_tip_is_recorded_on_an_in_delivery_row_and_marks_it_for_eject() {
        let mut r = claimed_row(
            BeadState::InDelivery,
            "sp-a",
            "1111111111111111111111111111111111111111",
        );
        r.tip = Some("1111111111111111111111111111111111111111".into());
        let red = BeadEventKind::GateRed {
            tip: "1111111111111111111111111111111111111111".into(),
            reason: GateRedReason::SuitesFailed,
            step: None,
            message: None,
            deny: None,
            run_started: None,
        };
        let out = apply(&r, &ev(BeadState::InDelivery, r.version, red));
        assert!(out.applied, "{:?}", out.refusal);
        assert_eq!(out.row.state, BeadState::InDelivery);
        assert_eq!(out.row.reason.as_deref(), Some("gate-red: suites-failed"));
        assert_eq!(out.row.version, r.version + 1);
    }

    #[test_id(t13xv00)]
    #[test]
    fn a_red_verdict_at_a_superseded_tip_changes_nothing_on_an_in_delivery_row() {
        let mut r = claimed_row(
            BeadState::InDelivery,
            "sp-a",
            "2222222222222222222222222222222222222222",
        );
        r.tip = Some("2222222222222222222222222222222222222222".into());
        let red = BeadEventKind::GateRed {
            tip: "1111111111111111111111111111111111111111".into(),
            reason: GateRedReason::SuitesFailed,
            step: None,
            message: None,
            deny: None,
            run_started: None,
        };
        let out = apply(&r, &ev(BeadState::InDelivery, r.version, red));
        assert!(!out.applied);
        assert!(
            matches!(out.refusal, Some(Refusal::TipMismatch { .. })),
            "{:?}",
            out.refusal
        );
        assert_eq!(out.row, r);
    }

    #[test_id(tkadljw)]
    #[test]
    fn release_from_working_clears_the_voided_stack() {
        let r = claimed_row(
            BeadState::Working,
            "sp-a",
            "1111111111111111111111111111111111111111",
        );
        let out = apply(
            &r,
            &ev(BeadState::Working, r.version, BeadEventKind::Release),
        );
        assert!(out.applied);
        assert_eq!(out.row.state, BeadState::Ready);
        assert!(out.row.stack.is_empty());
        assert_eq!(out.row.stack_depth, 0);
    }

    // ── lease renewal (sp-2jf0a) ──────────────────────────────────────────────────────
    // Before renewal, the Claim's lease_until was set once and never renewed, so
    // the stale-lease reaper cleared every session longer than lease + reclaim_grace.

    fn held(holder: &str, lease_until: i64) -> LifecycleRow {
        let mut r = row(BeadState::Working);
        r.holder = Some(holder.into());
        r.lease_until = Some(lease_until);
        r
    }

    fn renew_by(actor: &str, r: &LifecycleRow, lease_until: i64) -> BeadEvent {
        BeadEvent {
            actor: actor.into(),
            ..ev(r.state, r.version, BeadEventKind::Renew { lease_until })
        }
    }

    #[test_id(tucop7g)]
    #[test]
    fn renewal_by_the_holder_keeps_a_long_session_working_with_an_advancing_lease() {
        // A session three leases long, renewed every tick: the row never leaves WORKING,
        // never loses its holder, and lease_until strictly advances each time.
        let mut r = held("dwarf-austri", 600);
        for tick in 1..=30 {
            let until = 600 + tick * 60;
            let out = apply(&r, &renew_by("dwarf-austri", &r, until));
            assert!(out.applied, "tick {tick}: {:?}", out.refusal);
            assert_eq!(out.row.state, BeadState::Working);
            assert_eq!(out.row.holder.as_deref(), Some("dwarf-austri"));
            assert_eq!(out.row.lease_until, Some(until));
            assert_eq!(out.row.version, r.version + 1);
            r = out.row;
        }
        assert!(r.lease_until.unwrap() > 600 * 3);
    }

    #[test_id(tditoml)]
    #[test]
    fn a_non_holders_renewal_is_refused_and_changes_nothing() {
        let r = held("dwarf-austri", 600);
        let out = apply(&r, &renew_by("dwarf-other", &r, 9_999));
        assert!(!out.applied);
        assert_eq!(out.row, r);
        assert!(
            matches!(out.refusal, Some(Refusal::NotHolder { ref actor, .. }) if actor == "dwarf-other"),
            "{:?}",
            out.refusal
        );
    }

    #[test_id(ticpwiv)]
    #[test]
    fn a_renewal_never_shrinks_the_lease() {
        let r = held("dwarf-austri", 600);
        for until in [600, 300] {
            let out = apply(&r, &renew_by("dwarf-austri", &r, until));
            assert!(!out.applied, "lease {until} must not replace 600");
            assert_eq!(out.row, r);
        }
    }

    #[test_id(tjnhf59)]
    #[test]
    fn renewal_is_version_checked_and_working_only() {
        let r = held("dwarf-austri", 600);
        let mut stale = renew_by("dwarf-austri", &r, 700);
        stale.version = r.version + 1;
        assert!(matches!(
            apply(&r, &stale).refusal,
            Some(Refusal::StaleVersion { .. })
        ));
        for &state in &ALL_STATES {
            if state == BeadState::Working {
                continue;
            }
            let mut other = row(state);
            other.holder = Some("dwarf-austri".into());
            assert!(
                !apply(&other, &renew_by("dwarf-austri", &other, 700)).applied,
                "{state:?} accepted a renewal"
            );
        }
    }

    #[test_id(tzfv30t)]
    #[test]
    fn a_dead_holder_that_stops_renewing_is_still_reaped_and_its_late_renewal_refused() {
        // The holder renewed a while, then died: its last lease stands, the reaper's
        // HolderDead returns the row to READY, and a renewal arriving after that is refused.
        let mut r = held("dwarf-austri", 600);
        r = apply(&r, &renew_by("dwarf-austri", &r, 660)).row;
        let reaped = apply(
            &r,
            &BeadEvent {
                actor: "sentinel".into(),
                ..ev(BeadState::Working, r.version, BeadEventKind::HolderDead)
            },
        );
        assert!(reaped.applied);
        assert_eq!(
            (
                reaped.row.state,
                reaped.row.holder.as_deref(),
                reaped.row.lease_until
            ),
            (BeadState::Ready, None, None)
        );
        let late = apply(&reaped.row, &renew_by("dwarf-austri", &reaped.row, 720));
        assert!(!late.applied);
        assert_eq!(late.row.state, BeadState::Ready);
        // And once a successor claims it, the dead holder's renewal cannot touch the new lease.
        let mut succ = reaped.row.clone();
        succ = apply(
            &succ,
            &BeadEvent {
                actor: "dwarf-next".into(),
                ..ev(
                    BeadState::Ready,
                    succ.version,
                    BeadEventKind::Claim {
                        holder: "dwarf-next".into(),
                        lease_until: 900,
                        stack: Stack::new(),
                        stack_depth: 0,
                        stack_max_depth: 4,
                        persona: None,
                        directed: None,
                        account: None,
                        launch: None,
                    },
                )
            },
        )
        .row;
        let out = apply(&succ, &renew_by("dwarf-austri", &succ, 5_000));
        assert!(!out.applied);
        assert_eq!(out.row.lease_until, Some(900));
    }

    fn rework_claimed(holder: &str) -> LifecycleRow {
        let mut r = LifecycleRow::filed("sp-test");
        r.state = BeadState::InDelivery;
        let back = apply(
            &r,
            &ev(
                BeadState::InDelivery,
                r.version,
                BeadEventKind::Returned {
                    reason: ReturnedReason::BatchEjectedRed,
                },
            ),
        );
        assert_eq!(back.row.state, BeadState::Rework);
        let k = BeadEventKind::Claim {
            holder: holder.into(),
            lease_until: 600,
            stack: Stack::new(),
            stack_depth: 0,
            stack_max_depth: 4,
            persona: None,
            directed: None,
            account: None,
            launch: None,
        };
        apply(
            &back.row,
            &BeadEvent {
                actor: holder.into(),
                ..ev(BeadState::Rework, back.row.version, k)
            },
        )
        .row
    }

    fn assignment(profile: &str) -> LaunchAssignment {
        LaunchAssignment {
            profile: profile.into(),
            executor: "local".into(),
            agent: format!("{profile}-agent"),
            model: format!("{profile}-model"),
            policy_version: "v1".into(),
        }
    }

    fn claim_assigning(row: &LifecycleRow, holder: &str, l: LaunchAssignment) -> LifecycleRow {
        let k = BeadEventKind::Claim {
            holder: holder.into(),
            lease_until: 600,
            stack: Stack::new(),
            stack_depth: 0,
            stack_max_depth: 4,
            persona: None,
            directed: None,
            account: None,
            launch: Some(Box::new(l)),
        };
        let out = apply(
            row,
            &BeadEvent {
                actor: holder.into(),
                ..ev(row.state, row.version, k)
            },
        );
        assert!(out.applied);
        out.row
    }

    #[test_id(tl9assg)]
    #[test]
    fn the_first_claims_launch_assignment_stands_through_release_and_every_later_claim() {
        let first = claim_assigning(&LifecycleRow::filed("sp-test"), "dwarf-a", assignment("A"));
        assert_eq!(first.launch, Some(assignment("A")));
        let released = apply(
            &first,
            &ev(BeadState::Working, first.version, BeadEventKind::Release),
        )
        .row;
        assert_eq!(released.launch, Some(assignment("A")), "a release keeps it");
        let again = claim_assigning(&released, "dwarf-b", assignment("B"));
        assert_eq!(
            again.launch,
            Some(assignment("A")),
            "a later claim's assignment is not taken"
        );
        let json = serde_json::to_value(LifecycleRow::filed("sp-test")).unwrap();
        assert!(json.get("launch").is_none(), "a row with none prints none");
    }

    #[test_id(tatx97n)]
    #[test]
    fn an_unclaim_returns_a_bead_to_the_state_it_was_claimed_from() {
        for kind in [BeadEventKind::HolderDead, BeadEventKind::Release] {
            let from_rework = rework_claimed("dwarf-a");
            assert_eq!(
                (from_rework.state, from_rework.claimed_from),
                (BeadState::Working, Some(BeadState::Rework))
            );
            let out = apply(
                &from_rework,
                &BeadEvent {
                    actor: "sentinel".into(),
                    ..ev(BeadState::Working, from_rework.version, kind.clone())
                },
            );
            assert!(out.applied);
            assert_eq!(
                (out.row.state, out.row.claimed_from, out.row.holder),
                (BeadState::Rework, None, None)
            );

            let from_ready = claimed("dwarf-b");
            assert_eq!(from_ready.claimed_from, Some(BeadState::Ready));
            let out = apply(
                &from_ready,
                &BeadEvent {
                    actor: "sentinel".into(),
                    ..ev(BeadState::Working, from_ready.version, kind)
                },
            );
            assert_eq!(
                (out.row.state, out.row.claimed_from),
                (BeadState::Ready, None)
            );
        }
    }

    #[test_id(tw5naoh)]
    #[test]
    fn a_row_claimed_before_the_field_existed_is_released_to_ready() {
        let mut r = claimed("dwarf-a");
        r.claimed_from = None;
        let out = apply(
            &r,
            &ev(BeadState::Working, r.version, BeadEventKind::Release),
        );
        assert_eq!(out.row.state, BeadState::Ready);
    }

    #[test_id(tesbqvu)]
    #[test]
    fn leaving_working_by_submit_clears_claimed_from() {
        let r = rework_claimed("dwarf-a");
        let out = apply(
            &r,
            &ev(
                BeadState::Working,
                r.version,
                BeadEventKind::Submit {
                    tip: "1111111111111111111111111111111111111111".into(),
                },
            ),
        );
        assert_eq!(
            (out.row.state, out.row.claimed_from),
            (BeadState::Submitted, None)
        );
    }

    fn claimed(holder: &str) -> LifecycleRow {
        let ev = BeadEvent {
            actor: holder.into(),
            ..ev(
                BeadState::Ready,
                0,
                BeadEventKind::Claim {
                    holder: holder.into(),
                    lease_until: 600,
                    stack: Stack::new(),
                    stack_depth: 0,
                    stack_max_depth: 4,
                    persona: None,
                    directed: None,
                    account: None,
                    launch: None,
                },
            )
        };
        apply(&LifecycleRow::filed("sp-test"), &ev).row
    }

    fn phase_ev(actor: &str, r: &LifecycleRow, phase: DwarfPhase) -> BeadEvent {
        BeadEvent {
            actor: actor.into(),
            ..ev(r.state, r.version, BeadEventKind::Phase { phase })
        }
    }

    #[test_id(t9erf58)]
    #[test]
    fn a_claim_starts_the_row_in_the_claimed_phase() {
        let r = claimed("dwarf-a");
        assert_eq!(r.phase, Some(DwarfPhase::Claimed));
        assert_eq!(LifecycleRow::filed("sp-x").phase, None);
    }

    #[test_id(t21j2bz)]
    #[test]
    fn every_forward_phase_applies_and_is_recorded() {
        let mut r = claimed("dwarf-a");
        for (i, phase) in DwarfPhase::ALL.into_iter().enumerate().skip(1) {
            let out = apply(&r, &phase_ev("dwarf-a", &r, phase));
            assert!(out.applied, "{phase:?}: {:?}", out.refusal);
            assert_eq!(
                out.row.phase,
                Some(phase),
                "the read returns exactly the recorded phase"
            );
            assert_eq!(out.row.version, r.version + 1);
            assert_eq!(out.row.state, BeadState::Working);
            assert_eq!(DwarfPhase::ALL[i], phase);
            r = out.row;
        }
    }

    #[test_id(tvmn1x4)]
    #[test]
    fn only_phases_a_working_row_can_still_reach_exist() {
        assert_eq!(
            DwarfPhase::ALL.map(DwarfPhase::as_str),
            ["claimed", "building", "session", "teardown"]
        );
        assert_eq!(DwarfPhase::from_str("fast_tier"), None);
        assert_eq!(DwarfPhase::from_str("submitting"), None);
    }

    #[test_id(tyz77m7)]
    #[test]
    fn a_phase_may_skip_ahead() {
        let r = claimed("dwarf-a");
        let out = apply(&r, &phase_ev("dwarf-a", &r, DwarfPhase::Teardown));
        assert!(out.applied);
        assert_eq!(out.row.phase, Some(DwarfPhase::Teardown));
    }

    #[test_id(tz4ajg6)]
    #[test]
    fn a_repeated_or_backward_phase_is_refused_naming_the_state() {
        let mut r = claimed("dwarf-a");
        r = apply(&r, &phase_ev("dwarf-a", &r, DwarfPhase::Session)).row;
        for phase in [
            DwarfPhase::Session,
            DwarfPhase::Building,
            DwarfPhase::Claimed,
        ] {
            let out = apply(&r, &phase_ev("dwarf-a", &r, phase));
            assert!(!out.applied);
            assert_eq!(out.row, r);
            match out.refusal {
                Some(Refusal::IllegalTransition { state, .. }) => {
                    assert_eq!(state, "WORKING/session")
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[test_id(ttuupc3)]
    #[test]
    fn a_phase_from_anyone_but_the_holder_is_refused() {
        let r = claimed("dwarf-a");
        let out = apply(&r, &phase_ev("dwarf-b", &r, DwarfPhase::Building));
        assert!(!out.applied);
        assert!(matches!(out.refusal, Some(Refusal::NotHolder { .. })));
        assert_eq!(out.row, r, "the refused move leaves the phase where it was");
    }

    #[test_id(tlls7yr)]
    #[test]
    fn a_phase_outside_working_is_refused_naming_the_state() {
        for &state in &ALL_STATES {
            if state == BeadState::Working {
                continue;
            }
            let mut r = row(state);
            r.holder = Some("dwarf-a".into());
            let out = apply(&r, &phase_ev("dwarf-a", &r, DwarfPhase::Building));
            assert!(!out.applied, "{state:?}");
            match out.refusal {
                Some(Refusal::IllegalTransition { state: s, .. }) => assert_eq!(s, state.as_str()),
                Some(Refusal::Terminal { state: s }) => assert_eq!(s, state.as_str()),
                other => panic!("{state:?}: {other:?}"),
            }
            assert_eq!(out.row.phase, None);
        }
    }

    #[test_id(tgv45lj)]
    #[test]
    fn leaving_working_clears_the_phase_and_the_disposition() {
        let mut r = claimed("dwarf-a");
        r = apply(&r, &phase_ev("dwarf-a", &r, DwarfPhase::Session)).row;
        r = apply(
            &r,
            &ev(
                BeadState::Working,
                r.version,
                BeadEventKind::Disposition {
                    status: DispositionStatus::Slain,
                    note: "why".into(),
                },
            ),
        )
        .row;
        assert_eq!(r.disposition, Some(DispositionStatus::Slain));
        for kind in [
            BeadEventKind::Release,
            BeadEventKind::HolderDead,
            BeadEventKind::Submit {
                tip: "1111111111111111111111111111111111111111".into(),
            },
        ] {
            let out = apply(&r, &ev(BeadState::Working, r.version, kind));
            assert!(out.applied);
            assert_eq!(
                (out.row.phase, out.row.disposition, out.row.disposition_note),
                (None, None, None)
            );
        }
    }

    #[test_id(t4mwir7)]
    #[test]
    fn a_reclaim_starts_a_fresh_phase_and_no_disposition() {
        let mut r = claimed("dwarf-a");
        r = apply(
            &r,
            &ev(
                BeadState::Working,
                r.version,
                BeadEventKind::Disposition {
                    status: DispositionStatus::Lapsed,
                    note: "q".into(),
                },
            ),
        )
        .row;
        r = apply(
            &r,
            &ev(BeadState::Working, r.version, BeadEventKind::Release),
        )
        .row;
        let out = apply(
            &r,
            &BeadEvent {
                actor: "dwarf-b".into(),
                ..ev(
                    BeadState::Ready,
                    r.version,
                    BeadEventKind::Claim {
                        holder: "dwarf-b".into(),
                        lease_until: 900,
                        stack: Stack::new(),
                        stack_depth: 0,
                        stack_max_depth: 4,
                        persona: None,
                        directed: None,
                        account: None,
                        launch: None,
                    },
                )
            },
        );
        assert!(out.applied);
        assert_eq!(
            (out.row.phase, out.row.disposition),
            (Some(DwarfPhase::Claimed), None)
        );
    }

    #[test_id(trx7hro)]
    #[test]
    fn every_disposition_applies_and_is_recorded_with_its_note() {
        for status in DispositionStatus::ALL {
            let r = claimed("dwarf-a");
            let out = apply(
                &r,
                &ev(
                    BeadState::Working,
                    r.version,
                    BeadEventKind::Disposition {
                        status,
                        note: "the cutter's words".into(),
                    },
                ),
            );
            assert!(out.applied, "{status:?}");
            assert_eq!(out.row.disposition, Some(status));
            assert_eq!(
                out.row.disposition_note.as_deref(),
                Some("the cutter's words")
            );
            assert_eq!(out.row.version, r.version + 1);
            assert_eq!(
                out.row.phase, r.phase,
                "a disposition does not move the phase"
            );
        }
    }

    #[test_id(t65krmw)]
    #[test]
    fn a_weaker_or_repeated_disposition_never_overwrites_a_stronger_one() {
        let r = claimed("dwarf-a");
        let slain = apply(
            &r,
            &ev(
                BeadState::Working,
                r.version,
                BeadEventKind::Disposition {
                    status: DispositionStatus::Slain,
                    note: "op".into(),
                },
            ),
        )
        .row;
        for status in DispositionStatus::ALL {
            let out = apply(
                &slain,
                &ev(
                    BeadState::Working,
                    slain.version,
                    BeadEventKind::Disposition {
                        status,
                        note: "later".into(),
                    },
                ),
            );
            assert!(!out.applied, "{status:?}");
            assert_eq!(out.row, slain);
            match out.refusal {
                Some(Refusal::IllegalTransition { state, .. }) => {
                    assert_eq!(state, "WORKING/claimed")
                }
                other => panic!("{other:?}"),
            }
        }
        let lapsed = apply(
            &r,
            &ev(
                BeadState::Working,
                r.version,
                BeadEventKind::Disposition {
                    status: DispositionStatus::Lapsed,
                    note: "q".into(),
                },
            ),
        )
        .row;
        let stronger = apply(
            &lapsed,
            &ev(
                BeadState::Working,
                lapsed.version,
                BeadEventKind::Disposition {
                    status: DispositionStatus::Slain,
                    note: "op".into(),
                },
            ),
        );
        assert!(stronger.applied);
        assert_eq!(stronger.row.disposition_note.as_deref(), Some("op"));
    }

    #[test_id(tdzodm9)]
    #[test]
    fn a_disposition_outside_working_is_refused_naming_the_state() {
        for &state in &ALL_STATES {
            if state == BeadState::Working {
                continue;
            }
            let r = row(state);
            let out = apply(
                &r,
                &ev(
                    state,
                    r.version,
                    BeadEventKind::Disposition {
                        status: DispositionStatus::Slain,
                        note: String::new(),
                    },
                ),
            );
            assert!(!out.applied, "{state:?}");
            match out.refusal {
                Some(Refusal::IllegalTransition { state: s, .. }) => assert_eq!(s, state.as_str()),
                Some(Refusal::Terminal { state: s }) => assert_eq!(s, state.as_str()),
                other => panic!("{state:?}: {other:?}"),
            }
        }
    }

    #[test_id(tatv9it)]
    #[test]
    fn phase_and_disposition_names_round_trip() {
        for p in DwarfPhase::ALL {
            assert_eq!(DwarfPhase::from_str(p.as_str()), Some(p));
        }
        for d in DispositionStatus::ALL {
            assert_eq!(DispositionStatus::from_str(d.as_str()), Some(d));
        }
        assert_eq!(DwarfPhase::from_str("nope"), None);
        for unreachable in ["fast_tier", "submitting"] {
            assert_eq!(
                DwarfPhase::from_str(unreachable),
                None,
                "the model's submit leaves WORKING first: {unreachable} cannot be recorded"
            );
        }
    }

    #[test_id(tiwzzt4)]
    #[test]
    fn a_replay_of_the_log_reproduces_the_phase_and_disposition() {
        let r0 = LifecycleRow::filed("sp-replay");
        let log = vec![
            BeadEvent {
                actor: "dwarf-a".into(),
                ..ev(
                    BeadState::Ready,
                    0,
                    BeadEventKind::Claim {
                        holder: "dwarf-a".into(),
                        lease_until: 9,
                        stack: Stack::new(),
                        stack_depth: 0,
                        stack_max_depth: 4,
                        persona: None,
                        directed: None,
                        account: None,
                        launch: None,
                    },
                )
            },
            BeadEvent {
                actor: "dwarf-a".into(),
                ..ev(
                    BeadState::Working,
                    1,
                    BeadEventKind::Phase {
                        phase: DwarfPhase::Session,
                    },
                )
            },
            ev(
                BeadState::Working,
                2,
                BeadEventKind::Disposition {
                    status: DispositionStatus::Thrash,
                    note: "t".into(),
                },
            ),
        ];
        let mut live = r0;
        for e in &log {
            live = apply(&live, e).row;
        }
        assert_eq!(crate::replay::fold_bead("sp-replay", &log), live);
        assert_eq!(
            (live.phase, live.disposition),
            (Some(DwarfPhase::Session), Some(DispositionStatus::Thrash))
        );
    }
    #[test_id(t02bulj)]
    #[test]
    fn submit_of_a_tip_that_is_not_a_full_sha_is_refused_in_every_state() {
        let upper = "A".repeat(40);
        for bad in [
            "t1",
            "",
            "abc123",
            "HEAD",
            &"a".repeat(39),
            &"a".repeat(41),
            &"g".repeat(40),
            upper.as_str(),
        ] {
            for state in [
                BeadState::Working,
                BeadState::Rework,
                BeadState::Submitted,
                BeadState::Certified,
            ] {
                let r = row(state);
                let out = apply(
                    &r,
                    &ev(state, r.version, BeadEventKind::Submit { tip: bad.into() }),
                );
                assert!(!out.applied, "{bad:?} in {state:?}");
                assert_eq!(out.refusal, Some(Refusal::MalformedTip { tip: bad.into() }));
            }
        }
        let r = row(BeadState::Working);
        assert!(
            apply(
                &r,
                &ev(
                    BeadState::Working,
                    r.version,
                    BeadEventKind::Submit {
                        tip: "a".repeat(40)
                    }
                )
            )
            .applied
        );
    }

    #[test_id(ts3tomo)]
    #[test]
    fn delivered_with_a_live_holder_closes_landed_and_leaves_the_holder_a_terminal_row() {
        for from in [BeadState::Working, BeadState::Rework] {
            let mut r = claimed_row(from, "sp-a", "1111111111111111111111111111111111111111");
            r.holder = Some("dwarf-1".into());
            let out = apply(
                &r,
                &ev(
                    from,
                    r.version,
                    BeadEventKind::Delivered {
                        merge_sha: "m1".into(),
                        proof: "p".into(),
                    },
                ),
            );
            assert!(out.applied, "{from:?}: {:?}", out.refusal);
            assert_eq!(out.row.state, BeadState::Landed, "{from:?}");
            assert_eq!(out.row.reason.as_deref(), Some("m1"));
            let again = apply(
                &out.row,
                &ev(BeadState::Landed, out.row.version, BeadEventKind::Release),
            );
            assert!(
                !again.applied,
                "{from:?}: the holder's release finds a terminal row"
            );
        }
    }

    #[test_id(tryv58b)]
    #[test]
    fn a_round_red_requeue_marks_its_tip_known_red_and_leaves_it_resubmittable() {
        let t = "1111111111111111111111111111111111111111";
        let mut q = row(BeadState::InDelivery);
        q.tip = Some(t.into());
        q.gate_key = Some("k".into());
        let requeue = |red: bool| {
            apply(
                &q,
                &ev(
                    BeadState::InDelivery,
                    q.version,
                    BeadEventKind::Requeued {
                        tip: t.into(),
                        red,
                        cause: None,
                    },
                ),
            )
        };
        assert!(!known_red(&requeue(false).row));
        let red = requeue(true).row;
        assert_eq!(
            (
                red.state,
                red.round_red_tip.as_deref(),
                red.ejected_red_tip.as_deref()
            ),
            (BeadState::Certified, Some(t), None)
        );
        assert!(known_red(&red));
        let mut moved = red.clone();
        moved.tip = Some("2222222222222222222222222222222222222222".into());
        assert!(!known_red(&moved), "a new tip is not the red one");
        let mut submitted = red.clone();
        submitted.state = BeadState::Submitted;
        assert!(
            apply(
                &submitted,
                &ev(
                    BeadState::Submitted,
                    submitted.version,
                    BeadEventKind::Deliver
                )
            )
            .applied,
            "a round may retry the same tip"
        );
    }

    #[test_id(tvnfcoz)]
    #[test]
    fn absolve_at_a_tip_carrying_only_a_rounds_red_clears_it_and_readmits_the_row() {
        let t = "1111111111111111111111111111111111111111";
        let mut q = row(BeadState::InDelivery);
        q.tip = Some(t.into());
        q.gate_key = Some("k".into());
        let cause = "round b-1 pass 2: tkfuiq1";
        let red = apply(
            &q,
            &ev(
                BeadState::InDelivery,
                q.version,
                BeadEventKind::Requeued {
                    tip: t.into(),
                    red: true,
                    cause: Some(cause.into()),
                },
            ),
        )
        .row;
        assert_eq!(red.round_red_cause.as_deref(), Some(cause));
        let absolve = |tip: &str| {
            apply(
                &red,
                &ev(
                    red.state,
                    red.version,
                    BeadEventKind::Absolve {
                        tip: tip.into(),
                        break_glass: BreakGlass {
                            reason: "infra".into(),
                            evidence: "e".into(),
                            evidence_tip: tip.into(),
                        },
                    },
                ),
            )
        };
        assert!(
            !absolve("2222222222222222222222222222222222222222").applied,
            "only the red tip is withdrawn"
        );
        let out = absolve(t);
        assert!(out.applied, "{:?}", out.refusal);
        assert_eq!(
            (&out.row.round_red_tip, &out.row.round_red_cause),
            (&None, &None)
        );
        assert!(!known_red(&out.row));
        assert_eq!(out.row.state, BeadState::Certified);
    }

    #[test_id(t7fw1bi)]
    #[test]
    fn a_gate_red_mark_on_a_delivered_row_is_known_red_unless_the_reason_does_not_bar_the_tip() {
        let mut r = row(BeadState::InDelivery);
        r.tip = Some("t".into());
        for (reason, red) in [
            (
                Some(format!(
                    "{GATE_RED_MARK}{}",
                    GateRedReason::SuitesFailed.as_str()
                )),
                true,
            ),
            (
                Some(format!(
                    "{GATE_RED_MARK}{}",
                    GateRedReason::Timeout.as_str()
                )),
                false,
            ),
            (None, false),
            (Some(FROM_SUBMITTED.to_string()), false),
        ] {
            r.reason = reason.clone();
            assert_eq!(known_red(&r), red, "{reason:?}");
        }
    }

    fn takeover_ev(r: &LifecycleRow, by: &str, owner: &str) -> BeadEvent {
        ev(
            r.state,
            r.version,
            BeadEventKind::Takeover {
                by: by.into(),
                owner: owner.into(),
            },
        )
    }

    fn pool_claim() -> BeadEventKind {
        BeadEventKind::Claim {
            holder: "pool".into(),
            lease_until: 9,
            stack: Stack::new(),
            stack_depth: 0,
            stack_max_depth: 4,
            persona: None,
            directed: None,
            account: None,
            launch: None,
        }
    }

    fn directed_claim() -> BeadEventKind {
        let directed = Some(Direction {
            by: "op".into(),
            reason: "r".into(),
            previous_holder: None,
        });
        BeadEventKind::Claim {
            holder: "dwarf-d".into(),
            lease_until: 9,
            stack: Stack::new(),
            stack_depth: 0,
            stack_max_depth: 4,
            persona: None,
            directed,
            account: None,
            launch: None,
        }
    }

    #[test_id(tr3k9ma)]
    #[test]
    fn a_takeover_refuses_undirected_claims_through_a_release_and_a_holder_death_until_the_directed_claim_applies(
    ) {
        for (from, leave) in [
            (BeadState::Working, BeadEventKind::HolderDead),
            (BeadState::Working, BeadEventKind::Release),
            (BeadState::Ready, BeadEventKind::Express),
            (BeadState::Rework, BeadEventKind::Express),
        ] {
            let mut r = row(from);
            r.holder = (from == BeadState::Working).then(|| "dwarf-old".to_string());
            r.claimed_from = (from == BeadState::Working).then_some(BeadState::Ready);
            r = apply(&r, &takeover_ev(&r, "op", "direct@1.2")).row;
            r = apply(&r, &ev(r.state, r.version, leave)).row;
            assert!(
                r.takeover.is_some(),
                "{from:?}: the takeover survives the stop"
            );
            let refused = apply(&r, &ev(r.state, r.version, pool_claim()));
            assert_eq!(
                refused.refusal,
                Some(Refusal::TakenOver { by: "op".into() }),
                "{from:?}"
            );
            let taken = apply(&r, &ev(r.state, r.version, directed_claim()));
            assert!(
                taken.applied
                    && taken.row.takeover.is_none()
                    && taken.row.state == BeadState::Working,
                "{from:?}"
            );
        }
    }

    #[test_id(tsq72dn)]
    #[test]
    fn a_takeover_is_ended_only_by_its_owner_and_a_newer_one_replaces_it() {
        let mut r = row(BeadState::Ready);
        r = apply(&r, &takeover_ev(&r, "op", "o1")).row;
        let wrong = apply(
            &r,
            &ev(
                r.state,
                r.version,
                BeadEventKind::TakeoverEnd { owner: "o2".into() },
            ),
        );
        assert!(!wrong.applied && wrong.row.takeover.is_some());
        r = apply(&r, &takeover_ev(&r, "op2", "o2")).row;
        assert_eq!(
            r.takeover,
            Some(Takeover {
                by: "op2".into(),
                owner: "o2".into()
            })
        );
        assert!(
            !apply(
                &r,
                &ev(
                    r.state,
                    r.version,
                    BeadEventKind::TakeoverEnd { owner: "o1".into() }
                )
            )
            .applied
        );
        let ended = apply(
            &r,
            &ev(
                r.state,
                r.version,
                BeadEventKind::TakeoverEnd { owner: "o2".into() },
            ),
        );
        assert!(ended.applied && ended.row.takeover.is_none());
        assert!(apply(&ended.row, &ev(r.state, ended.row.version, pool_claim())).applied);
    }

    #[test_id(tx1w5ge)]
    #[test]
    fn any_other_departure_clears_a_takeover_and_a_row_that_cannot_be_claimed_takes_none() {
        let tip = "1111111111111111111111111111111111111111";
        let mut r = row(BeadState::Working);
        r.holder = Some("dwarf-old".into());
        r = apply(&r, &takeover_ev(&r, "op", "o")).row;
        let submitted = apply(
            &r,
            &ev(
                r.state,
                r.version,
                BeadEventKind::Submit { tip: tip.into() },
            ),
        );
        assert!(submitted.applied && submitted.row.takeover.is_none());
        for state in [
            BeadState::Submitted,
            BeadState::Certified,
            BeadState::InDelivery,
            BeadState::Landed,
            BeadState::Done,
        ] {
            assert!(
                !apply(&row(state), &takeover_ev(&row(state), "op", "o")).applied,
                "{state:?}"
            );
        }
    }

    #[test_id(tkb4h8v)]
    #[test]
    fn a_stored_row_without_the_takeover_field_parses() {
        let mut v = serde_json::to_value(row(BeadState::Ready)).unwrap();
        v.as_object_mut().unwrap().remove("takeover");
        assert_eq!(
            serde_json::from_value::<LifecycleRow>(v).unwrap().takeover,
            None
        );
    }
}
