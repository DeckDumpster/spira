//! What `batcher.local` decides: its round state machine, the state it carries, its legs, its
//! policy and the entry points the scheduler calls. It does no input or output; `contract.md`
//! beside it is the contract, and `worker-git` runs its requests.

use std::collections::{BTreeMap, BTreeSet};

use batcher_pure::attribute::Attribution;
use batcher_pure::{core, cut, pace};
use serde::{Deserialize, Serialize};
use task_names::{Act, EventKindTag, Shape};
use unit_model::{Exit, RanOutput, UnitHandle, UnitRan};

mod decide;
mod named;
pub use named::{recut_key, Named};
mod solo;
pub use solo::{Choice, Owing};
pub use decide::*;

pub const NAME: &str = "batcher.local";
pub const STREAM: &str = task_names::BATCHER_LOCAL_STREAM;
pub const TICK: EventKindTag = "batcher.local.tick";
pub const STATE: EventKindTag = "batcher.local.state";
pub const OBSERVE: &str = "batcher.local.observe";
pub const FETCH: &str = "batcher.local.fetch";
pub const ASSEMBLE: &str = "batcher.local.assemble";
pub const ROUND_OPEN: &str = "batcher.local.round_open";
pub const CORPUS: &str = "batcher.local.corpus";
pub const STAGE: &str = "batcher.local.stage";
pub const STAGE_TEST: &str = "batcher.local.stage_test";
pub const NOTE_LEFT_OUT: &str = "batcher.local.note_left_out";
pub const IMAGE_BUILD: &str = "batcher.local.image_build";
pub const IMAGE_CLEAN: &str = "batcher.local.image_clean";
pub const IMAGE_REWORK: &str = "batcher.local.image_rework";
/// The `round open` refusal kind a built testenv image lifts.
pub const IMAGE_ABSENT: &str = "image-absent";
pub const IMAGE_KEY: &str = ".image-";
pub const RELEASE_KEY: &str = ":release";
pub const RELEASE_REFUSED_KEPT: usize = 32;
/// Retries of a refused abandon, after which no more are made.
pub const LAND_ATTEMPTS: usize = 6;
/// The wait after the first such attempt; it doubles after each, so a loaded host has time to clear.
pub const LAND_RETRY_BASE_MS: u64 = 120_000;
/// The longest wait between land attempts: how late a round may land after its host cause is fixed.
pub const LAND_RETRY_CAP_MS: u64 = 600_000;
/// Refusal kinds that can lift with tip and base unchanged, so remembering them would outlive the cause.
pub const LEG_ONLY_REFUSALS: [&str; 4] = ["held", "state", "no-row", "in-force-unread"];
pub const EJECT: &str = "batcher.local.eject";
pub const EJECT_GATE_RED: &str = "batcher.local.eject_red";
pub const WITHDRAW: &str = "batcher.local.withdraw";
/// Ends or sends back a member whose tip the base already holds.
pub const SETTLE_UNCHANGED: &str = "batcher.local.settle_unchanged";
/// Consecutive cuts in which a member conflicts with the round before it is withdrawn.
pub const CONFLICT_EJECT_ROUNDS: u32 = 2;

pub fn conflict_streak(prev: Option<(&str, u32)>, tip: &str) -> u32 {
    match prev {
        Some((t, n)) if t == tip => n + 1,
        _ => 1,
    }
}

pub const REBASE_STALE: &str = "batcher.local.rebase_stale";
pub const CERTIFY: &str = "batcher.local.certify";
pub const LC_CERTIFY: &str = "batcher.local.lc_certify";
pub const LAND: &str = "batcher.local.land";
pub const ABANDON: &str = "batcher.local.abandon";
pub const PROMOTE: &str = "batcher.local.promote";
pub const REDRIVE: &str = "batcher.local.redrive";
pub const FILE: &str = "batcher.local.file";
pub const SUPERSEDE_REDS: &str = "batcher.local.supersede_reds";
pub const CLEAR_LANDED: &str = "batcher.local.clear_landed";
pub const PAUSE: &str = "batcher.local.pause";
pub const PAUSE_ASK: &str = "batcher.local.pause_ask";
pub const PAUSE_ALARM: &str = "batcher.local.pause_alarm";
pub const PAUSE_CLEAR: &str = "batcher.local.pause_clear";
pub const KEEP_CERTIFY_OUTPUT: &str = "batcher.local.keep_certify_output";
pub const STOP_SCOPES: &str = "batcher.local.stop_scopes";

/// How long a stopped leg's scopes have to end before the stop names the ones still alive.
pub const STOP_SCOPES_DEADLINE_MS: u64 = 60_000;
pub const CADENCE_MS: u64 = 30_000;
pub const OBSERVE_DEADLINE_MS: u64 = 10_000;
/// The unit legs (`corpus`, `stage`, `stage_test`, `certify`) are started under this deadline;
/// a corpus or attribution leg runs under `SPIRA_BATCHER_WALL_SECS` ([`Policy::wall_ms`]), the
/// certify leg under `queue round certify`'s own caps; each ends on its `unit.ran`.
pub const UNIT_START_DEADLINE_MS: u64 = 10_000;
/// Past the longest effect this task waits on (`land`, 900 s): an outcome that has not come is lost.
/// A just-opened round is given this long to be driven by whoever opened it before the tick starts its pass.
pub const UNDRIVEN_GRACE_S: u64 = 20;
pub const OUTCOME_WAIT_MS: u64 = 1_200_000;

pub const ACTS: &[(&str, u64)] = &[
    (FETCH, 60_000),
    (ASSEMBLE, 120_000),
    (ROUND_OPEN, 30_000),
    (CORPUS, UNIT_START_DEADLINE_MS),
    (STAGE, UNIT_START_DEADLINE_MS),
    (STAGE_TEST, UNIT_START_DEADLINE_MS),
    (NOTE_LEFT_OUT, 60_000),
    (IMAGE_BUILD, 60_000),
    (IMAGE_CLEAN, 60_000),
    (IMAGE_REWORK, 30_000),
    (EJECT, 30_000),
    (EJECT_GATE_RED, 30_000),
    (WITHDRAW, 30_000),
    (SETTLE_UNCHANGED, 30_000),
    (REBASE_STALE, UNIT_START_DEADLINE_MS),
    (CERTIFY, UNIT_START_DEADLINE_MS),
    (unit_model::UNIT_STOP, UNIT_START_DEADLINE_MS),
    (STOP_SCOPES, STOP_SCOPES_DEADLINE_MS),
    (LC_CERTIFY, 10_000),
    (LAND, 900_000),
    (ABANDON, 30_000),
    (PROMOTE, 30_000),
    (REDRIVE, 60_000),
    (FILE, 30_000),
    (SUPERSEDE_REDS, 30_000),
    (CLEAR_LANDED, 30_000),
    (PAUSE, 5_000),
    (PAUSE_ASK, 15_000),
    (PAUSE_ALARM, 15_000),
    (PAUSE_CLEAR, 15_000),
    (KEEP_CERTIFY_OUTPUT, 5_000),
];
pub const EMITS: &[EventKindTag] =
    &[task_names::PUBLISH_WANTED, task_names::ROUND_LAND_REFUSED];
/// Hand-offs that wake it at once, besides its tick: a submission sifted, a batch settled.
pub const WAKES: &[EventKindTag] = &[task_names::WORK_SUBMITTED, task_names::CUT_WANTED];

pub const EFFECTS: &[&str] = &[
    unit_model::UNIT_FACTS,
    unit_model::UNIT_STOP,
    OBSERVE,
    FETCH,
    ASSEMBLE,
    ROUND_OPEN,
    CORPUS,
    STAGE,
    STAGE_TEST,
    NOTE_LEFT_OUT,
    EJECT,
    EJECT_GATE_RED,
    WITHDRAW,
    SETTLE_UNCHANGED,
    REBASE_STALE,
    CERTIFY,
    LC_CERTIFY,
    LAND,
    ABANDON,
    PROMOTE,
    REDRIVE,
    FILE,
    SUPERSEDE_REDS,
    CLEAR_LANDED,
    PAUSE,
    PAUSE_ASK,
    PAUSE_ALARM,
    PAUSE_CLEAR,
    KEEP_CERTIFY_OUTPUT,
    STOP_SCOPES,
    IMAGE_BUILD,
    IMAGE_CLEAN,
    IMAGE_REWORK,
];
pub const KEYS: &[&str] = &[
    "SPIRA_RUN",
    "SPIRA_DB",
    "SPIRA_QUEUE_DIR",
    "SPIRA_FORGE",
    "SPIRA_HYPERVISOR_MEM_MIB",
    "SPIRA_ROUND_VM_MEM_MIB",
    "SPIRA_CI_RUNNER_MEM_MIB",
    "SPIRA_BATCH_MAXPAR",
    "SPIRA_BATCHER_WALL_SECS",
    "SPIRA_BATCHER_STALL_SECS",
    "SPIRA_BATCHER_MEND_DEADLINE_SECS",
    "SPIRA_GIT_NAME",
    "SPIRA_GIT_EMAIL",
    "SPIRA_LC_TIMEOUT",
    "SPIRA_BATCHER_ORPHAN_REDRIVE_SECS",
    "SPIRA_BATCHER_PAUSE_LIFT_SECS",
    "SPIRA_BATCHER_ROUND_SLACK_SECS",
    "SPIRA_BATCHER_LAND_LOCK_DEADLINE",
    "SPIRA_QUEUE_LOCK_WAIT",
    "SPIRA_BATCHER_ENABLE",
    "SPIRA_ROUNDS_PACING",
    "SPIRA_ROUND_MAX_OPEN",
];
/// The unregistered env reads the contract says to register. The seam
/// (`batcher_cut::env_from_cfg`) still reads them as bare environment with its defaults; the
/// task itself reads none of them.
pub const UNREGISTERED: &[&str] = &[
    "SPIRA_BATCHER_ROUND_SLOTS",
    "SPIRA_BATCHER_POLL_SECS",
    "SPIRA_BATCHER_LAND_LOCK_ATTEMPTS",
    "SPIRA_BATCHER_LAND_LOCK_WAIT",
    "SPIRA_BATCHER_LAND_UNPAUSE",
    "SPIRA_VERDICTS",
    "ROUND_CPU_QUOTA",
];

pub const SHAPE: Shape = Shape {
    name: NAME,
    stream: STREAM,
    tick: TICK,
    state: STATE,
    observe: OBSERVE,
    observe_deadline_ms: OBSERVE_DEADLINE_MS,
};

/// One pool bead: its lifecycle row joined to its plan item.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub id: String,
    pub state: String,
    pub version: u64,
    pub tip: String,
    pub sifted_tip: Option<String>,
    pub title: String,
    pub priority: u8,
    pub deps: Vec<String>,
    /// Stacked prerequisites as `id:tip`, the tip this member's own work was built on.
    pub stack: Vec<String>,
    /// The fix for an open base-red bead (`basefail:<repo>:`): it lands alone (`base_fix_lane`).
    #[serde(default)]
    pub base_fix: bool,
    #[serde(default)]
    pub express: bool,
    #[serde(default)]
    pub certified_at: u64,
}

impl Member {
    /// A member of the pool as the store read gave it, its version unread: a provisional one
    /// stays SUBMITTED, so the cut ranks it after the certified ones.
    pub fn read(m: core::Member, sifted_tip: Option<String>) -> Member {
        Member {
            state: if m.provisional {
                "SUBMITTED"
            } else {
                "CERTIFIED"
            }
            .into(),
            sifted_tip,
            title: m.title,
            priority: m.priority.unwrap_or(u8::MAX),
            deps: m.blocked_by,
            stack: m.stack.iter().map(|(i, t)| format!("{i}:{t}")).collect(),
            base_fix: m.base_fix,
            express: m.express,
            certified_at: m.certified_at,
            id: m.id,
            tip: m.tip,
            ..Member::default()
        }
    }

    /// The pure core's view of this member; `blockers` are the repo's unlanded beads.
    pub fn core(&self, blockers: &[String]) -> core::Member {
        let stack = self
            .stack
            .iter()
            .map(|s| {
                s.split_once(':')
                    .map_or((s.clone(), String::new()), |(i, t)| {
                        (i.to_string(), t.to_string())
                    })
            })
            .collect();
        let blocked_by = self
            .deps
            .iter()
            .filter(|d| blockers.contains(d))
            .cloned()
            .collect();
        core::Member {
            id: self.id.clone(),
            tip: self.tip.clone(),
            title: self.title.clone(),
            priority: Some(self.priority),
            express: self.express,
            base_fix: self.base_fix,
            certified_at: self.certified_at,
            stack,
            blocked_by,
            provisional: self.state == "SUBMITTED",
            entangled: vec![],
        }
    }
}

/// What a carried member list lost to the record: at least one member, every one by the batcher's own eject.
pub fn lost_only_to_batcher(carried: &[(String, String)], open: &Round) -> bool {
    let mut lost = carried
        .iter()
        .map(|(m, _)| m)
        .filter(|m| !open.members.contains(m))
        .peekable();
    lost.peek().is_some()
        && lost.all(|m| {
            open.ejected
                .iter()
                .zip(open.ejected_by.iter())
                .rfind(|(e, _)| *e == m)
                .is_some_and(|(_, by)| by == cut::BATCHER_ACTOR)
        })
}

impl From<String> for Round {
    /// A round known by its head alone: it records no ejection.
    fn from(head: String) -> Round {
        Round {
            head,
            ..Round::default()
        }
    }
}

/// The round projection's open round.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Round {
    pub id: String,
    pub members: Vec<String>,
    /// Each member's tip, in `members` order.
    #[serde(default)]
    pub tips: Vec<String>,
    pub head: String,
    /// The commit the queue built the round on (its record's `base`): the landing ref, or the head
    /// of the round below a stacked one.
    #[serde(default)]
    pub base: String,
    pub worktree: String,
    /// A `round certify` or this task's own machine holds the round.
    pub driven: bool,
    /// The queue marked the round red: a round is never stacked on it.
    #[serde(default)]
    pub red: bool,
    /// The suites the queue recorded red for the round's pass.
    #[serde(default)]
    pub red_suites: Vec<String>,
    /// The beads `queue round eject` took out of the round.
    #[serde(default)]
    pub ejected: Vec<String>,
    /// Who ejected each of `ejected`, in its order.
    #[serde(default)]
    pub ejected_by: Vec<String>,
    /// Seconds since the round opened; the least is the newest, the one the next round stacks on.
    #[serde(default)]
    pub age_secs: u64,
    /// Why `round certify` would refuse this round at once (`round_certifiable`), if it would.
    #[serde(default)]
    pub unfit: Option<String>,
    /// The round's phase as `queue round status` names it; `green` once a pass on its head passed.
    #[serde(default)]
    pub phase: String,
    /// Why a green round's evidence is not a pass of the round checks in force, when the repository
    /// has registered round checks and the pass no longer stands: the round certifies again.
    #[serde(default)]
    pub evidence_stale: Option<String>,
    /// Members whose own gate went red while the round holds them, as `(id, tip, the gate's mark)`.
    #[serde(default)]
    pub gate_red: Vec<(String, String, String)>,
    /// What the host read of the round's red from its kept results and its members' diffs.
    #[serde(default)]
    pub red_record: Option<RedRecord>,
}

/// What a red round's own record says, read by the host: the red named, and for a build red each
/// compile error with the members whose diff changed the definition it names.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedRecord {
    /// The red suites and phases with their red test ids, or the build's first error line.
    pub evidence: String,
    /// The red suites, as `queue round eject --suites` names them.
    #[serde(default)]
    pub suites: Vec<String>,
    /// One entry per compile error of a `workspace-build` red.
    #[serde(default)]
    pub build: Vec<BuildTie>,
    /// What the round's mender reruns answered, as the round's probe answers hold them.
    #[serde(default)]
    pub reruns: Vec<Rerun>,
}

/// One rerun of a suite a mender asked of the round, and its typed answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rerun {
    pub suite: String,
    /// The members the run left out.
    pub without: Vec<String>,
    pub answer: RerunAnswer,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RerunAnswer {
    Green,
    Red { failed: Vec<String> },
    NoVerdict,
}

/// A compile error and the members it is tied to.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildTie {
    /// The error's line with the place it is at.
    pub error: String,
    /// Where the error's `defined here` note points, `<path>:<line>`; empty with no note.
    #[serde(default)]
    pub note: String,
    /// Each member whose diff changed the named definition, with its changed line.
    #[serde(default)]
    pub tied: Vec<(String, String)>,
}

/// One admitted `queue.local` repository.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repo {
    pub pool: Vec<Member>,
    pub blockers: Vec<String>,
    /// `basefail:<repo>:` plan items open against the repo.
    pub basefail: Vec<String>,
    pub open_round: Option<Round>,
    /// The rounds the queue holds open above `open_round`, oldest first.
    #[serde(default)]
    pub open_above: Vec<Round>,
    pub branch_tips: BTreeMap<String, String>,
    pub base_sha: String,
    /// The scoped stop for the repo's `rounds` lane.
    pub stopped: bool,
    /// The scoped stop's own reason (owner and why), when the lane is stopped.
    #[serde(default)]
    pub stop_why: Option<String>,
    /// A hand-landing's cut hold, `owner (reason) until <until>`: no new round is cut while it stands.
    #[serde(default)]
    pub cut_hold: Option<String>,
    /// When that hold lapses, in epoch seconds.
    #[serde(default)]
    pub cut_hold_until: Option<u64>,
    /// The pace's pause file (`run/rounds-pace/<repo>/pause`), its text, when it stands: a red
    /// round wrote it. A text that starts with `hold:` is an operator's deliberate hold.
    #[serde(default)]
    pub paused: Option<String>,
    /// When a red round's pause was set, in epoch seconds; `None` for no pause or a `hold:`.
    #[serde(default)]
    pub paused_since: Option<u64>,
    /// The failing test line of the round's kept results, for a red pause's page.
    #[serde(default)]
    pub pause_evidence: Option<String>,
    /// A hold file was there and could not be read: no hold may be judged gone.
    #[serde(default)]
    pub holds_unread: bool,
    /// The stop is another's than the batcher's: deliberate state its owner knows of.
    #[serde(default)]
    pub persons_stop: bool,
    pub declares_own_testenv: bool,
    /// Why `round certify` would refuse the open round at once (`round_certifiable`), if it would.
    #[serde(default)]
    pub unfit: Option<String>,
    /// The keys of the leg units the unit manager lists as running; `None` when it could not say.
    #[serde(default)]
    pub live_legs: Option<Vec<String>>,
    /// The carried batches that have a pass scope (`systemd-run --scope`) running; `None` when the unit manager could not say.
    #[serde(default)]
    pub scoped_batches: Option<Vec<String>>,
    /// The effects of this task asked for this repo and not yet answered, as the scheduler holds
    /// them; `None` when the handler could not say.
    #[serde(default)]
    pub in_flight: Option<Vec<String>>,
    /// The carried batches the lifecycle reports LANDED or ABANDONED.
    #[serde(default)]
    pub settled: Vec<String>,
    /// The subset of `settled` whose lifecycle state is LANDED.
    #[serde(default)]
    pub landed: Vec<String>,
    /// Beads the pool read kept out of the pool, with why (held, ejected red, tip moved, ...).
    #[serde(default)]
    pub left_out: Vec<cut::LeftOut>,
    /// Blockers whose standing in-force condition is due to be cleared.
    #[serde(default)]
    pub conditions_over: Vec<String>,
    /// The carried image wants whose tag the host's container store holds.
    #[serde(default)]
    pub images_present: Vec<String>,
    /// The image tags that have a build checkout on disk.
    #[serde(default)]
    pub image_trees: Vec<String>,
    /// The overrides a person gave (`batcher recut`) for the repo.
    #[serde(default)]
    pub recuts: Vec<pace::Recut>,
    /// Each member owing a solo trial the observe was asked about: its branch tip now, `None`
    /// when the branch is gone. Absent when it was not asked or the refs could not be read.
    #[serde(default)]
    pub marked_tips: BTreeMap<String, Option<String>>,
}

impl Repo {
    /// Every round the queue holds open, oldest first.
    pub fn open_rounds(&self) -> impl Iterator<Item = &Round> {
        self.open_round.iter().chain(self.open_above.iter())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub repos: BTreeMap<String, Repo>,
    pub now_ms: u64,
    /// The beads test-registry rows name that the lifecycle reports LANDED.
    #[serde(default)]
    pub registry_landed: Vec<String>,
    /// Every bead the observe asked the lifecycle rows of.
    #[serde(default)]
    pub rows_asked: Vec<String>,
    /// The beads whose rows the observe was handed; what it asked beyond them it did not see.
    #[serde(default)]
    pub rows_covered: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum State {
    #[default]
    Idle,
    Held,
    Orphan,
    Assembling,
    Opened,
    Corpus,
    Attributing,
    Mending,
    Certifying,
    Landing,
    Promoting,
    Done,
    /// Certify green with a round still open below: it lands only after that one has.
    Certified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    /// observe: stopped or paused.
    Stopped,
    /// observe: hold lifted (not in the contract's table, which gives `Held` no exit).
    Released,
    OpenRoundDriven,
    OpenRoundUndriven,
    /// A round the queue holds with no driver is green and the lowest open: it lands.
    OpenRoundGreen,
    /// An open round no pass drives whose last pass ended red: attributed as one of this task's own.
    OpenRoundRed,
    /// A round another actor opened and nothing drives: certified as one of this task's own.
    OpenRoundOpened,
    /// `orphan_step` answered Wait, Redrive or Incident (not in the contract's table, which gives
    /// `Orphan` no exit).
    OrphanStepped,
    NoTrigger,
    Cut,
    AssembledEmpty,
    Assembled,
    Opened,
    /// `round_open` refused (not in the contract's table, which gives `Opened` no failure exit).
    OpenFailed,
    /// `round open` refused some named members, by name (sp-822b8l): it is asked again for the
    /// rest (not in the contract's table).
    OpenRefusedSome,
    /// `round open` refused every named member: nothing to open, nothing to abandon.
    OpenRefusedAll,
    LegRed,
    LegGreenMenders,
    LegGreen,
    RerunMending,
    RerunCertifying,
    RerunBlocked,
    /// The attribution reached its probe ceiling: the round is abandoned whole, its red kept for the next round.
    RerunFlipLimit,
    MendingSettled,
    MendTimeout,
    CertifyGreen,
    /// A red certify attributed from that pass's results, every member alike.
    CertifyRedFirst,
    LandedStaged,
    Landed,
    LandRefused,
    /// `round land` refused base-moved (its exit, sp-tjrjca): the round is certified again on
    /// the base it was rebuilt on, at most once per base (not in the contract's table).
    LandBaseMoved,
    PromotedToCertifying,
    /// `round promote` named no round (not in the contract's table): the cut goes on from the pool.
    PromoteFailed,
    Advanced,
    /// A leg event whose `round_key` is not the carried round's.
    ForeignLeg,
    /// The certify leg exited [`round_codes::VM_LOST`]: the pass is incomplete, the round
    /// is not judged, and it is certified again on its head (sp-e30jhh; not in the contract's table).
    CertifyLost,
    /// The VM was lost under more passes than [`LOST_VM_RECERTIFIES`] allows.
    CertifyLostSpent,
    /// A pass on the round's current head passed while the carried leg was started for an earlier
    /// head: the round lands on that pass.
    HeadGreen,
    /// [`Self::HeadGreen`] with a round still open below.
    HeadGreenHeld,
    /// A leg never started or is gone with no `unit.ran`: started once more (not in the contract's table).
    LegRestarted,
    /// The restarted leg is lost too: the round is abandoned (not in the contract's table).
    LegLost,
    /// Certify green while a round below is still open: landing waits for it.
    CertifyHeld,
    /// The rounds below have ended: the held round lands.
    LowerEnded,
    /// The queue recorded the round's pass red and no leg carries it: the attribution runs on the pass's kept results.
    PassRedRecorded,
    /// An eject left the round with no member: the round ended in the store and nothing is left to attribute (not in the contract's table).
    RoundEmptied,
    /// The leg was stopped by its round's abandon (or its attribution said so): the round is not judged.
    LegStopped,
}

pub static TABLE: &[(State, Trigger, State)] = &[
    (State::Idle, Trigger::Stopped, State::Held),
    (State::Held, Trigger::Stopped, State::Held),
    (State::Held, Trigger::Released, State::Idle),
    (State::Idle, Trigger::OpenRoundDriven, State::Idle),
    (State::Idle, Trigger::OpenRoundUndriven, State::Orphan),
    (State::Idle, Trigger::OpenRoundGreen, State::Landing),
    (State::Idle, Trigger::OpenRoundRed, State::Attributing),
    (State::Idle, Trigger::OpenRoundOpened, State::Certifying),
    (State::Orphan, Trigger::OrphanStepped, State::Idle),
    (State::Idle, Trigger::NoTrigger, State::Idle),
    (State::Idle, Trigger::Cut, State::Assembling),
    (State::Assembling, Trigger::AssembledEmpty, State::Idle),
    (State::Assembling, Trigger::Assembled, State::Opened),
    (State::Opened, Trigger::Opened, State::Certifying),
    (State::Opened, Trigger::OpenFailed, State::Done),
    (State::Opened, Trigger::OpenRefusedSome, State::Opened),
    (State::Opened, Trigger::OpenRefusedAll, State::Done),
    (State::Corpus, Trigger::LegRed, State::Attributing),
    (State::Corpus, Trigger::LegGreenMenders, State::Mending),
    (State::Corpus, Trigger::LegGreen, State::Certifying),
    (State::Attributing, Trigger::RerunMending, State::Mending),
    (
        State::Attributing,
        Trigger::RerunCertifying,
        State::Certifying,
    ),
    (State::Corpus, Trigger::RerunCertifying, State::Certifying),
    (
        State::Certifying,
        Trigger::RerunCertifying,
        State::Certifying,
    ),
    (State::Attributing, Trigger::RerunBlocked, State::Done),
    (State::Attributing, Trigger::RerunFlipLimit, State::Done),
    (State::Mending, Trigger::MendingSettled, State::Certifying),
    (State::Mending, Trigger::MendTimeout, State::Certifying),
    (State::Certifying, Trigger::CertifyGreen, State::Landing),
    (
        State::Certifying,
        Trigger::CertifyRedFirst,
        State::Attributing,
    ),
    // CertifyRedFirst again: a red naming a suite no attribution of the round covered.
    (State::Landing, Trigger::LandedStaged, State::Promoting),
    (State::Landing, Trigger::Landed, State::Done),
    (State::Landing, Trigger::LandRefused, State::Done),
    (State::Landing, Trigger::LandBaseMoved, State::Certifying),
    (
        State::Promoting,
        Trigger::PromotedToCertifying,
        State::Certifying,
    ),
    (State::Promoting, Trigger::PromoteFailed, State::Done),
    (State::Done, Trigger::Advanced, State::Idle),
    (State::Certifying, Trigger::CertifyLost, State::Certifying),
    (State::Certifying, Trigger::CertifyLostSpent, State::Done),
    (State::Corpus, Trigger::LegRestarted, State::Corpus),
    (
        State::Attributing,
        Trigger::LegRestarted,
        State::Attributing,
    ),
    (State::Certifying, Trigger::LegRestarted, State::Certifying),
    (State::Corpus, Trigger::LegLost, State::Done),
    (State::Corpus, Trigger::PassRedRecorded, State::Attributing),
    (
        State::Attributing,
        Trigger::PassRedRecorded,
        State::Attributing,
    ),
    (
        State::Certifying,
        Trigger::PassRedRecorded,
        State::Attributing,
    ),
    (State::Corpus, Trigger::RoundEmptied, State::Done),
    (State::Attributing, Trigger::RoundEmptied, State::Done),
    (State::Certifying, Trigger::RoundEmptied, State::Done),
    (State::Corpus, Trigger::LegStopped, State::Done),
    (State::Attributing, Trigger::LegStopped, State::Done),
    (State::Certifying, Trigger::LegStopped, State::Done),
    (State::Attributing, Trigger::LegLost, State::Done),
    (State::Certifying, Trigger::LegLost, State::Done),
    (State::Certifying, Trigger::CertifyHeld, State::Certified),
    (State::Certified, Trigger::LowerEnded, State::Landing),
    (State::Corpus, Trigger::HeadGreen, State::Landing),
    (State::Attributing, Trigger::HeadGreen, State::Landing),
    (State::Certifying, Trigger::HeadGreen, State::Landing),
    (State::Corpus, Trigger::HeadGreenHeld, State::Certified),
    (State::Attributing, Trigger::HeadGreenHeld, State::Certified),
    (State::Certifying, Trigger::HeadGreenHeld, State::Certified),
];

/// The pace state of `batcher-cut/src/pace.rs`, carried rather than kept in `run/rounds-pace`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pace {
    pub infra: u32,
    #[serde(default)]
    pub no_vm: u32,
    /// The open round already paged as stranded (`paged_open`), at most one.
    pub paged: Vec<String>,
    /// The open round seen undriven (`orphan`), at most one.
    pub orphan: Vec<String>,
    pub refusals: Vec<u64>,
    #[serde(default)]
    pub orphan_since_ms: u64,
    #[serde(default)]
    pub redriven: String,
    #[serde(default)]
    pub pause_lifts: u32,
    /// The batch that last advanced `infra`: one round counts once.
    #[serde(default)]
    pub infra_batch: String,
    /// The `paused_since` of the pause last asked about as unattended.
    #[serde(default)]
    pub pause_paged: u64,
}

impl Pace {
    pub fn core(&self) -> pace::State {
        pace::State {
            infra: self.infra,
            no_vm: self.no_vm,
            paged_open: self.paged.first().cloned().unwrap_or_default(),
            orphan: self.orphan.first().cloned().unwrap_or_default(),
            orphan_since: self.orphan_since_ms / 1000,
            redriven: self.redriven.clone(),
            pause_lifts: self.pause_lifts,
        }
    }

    pub fn of(st: &pace::State, prev: &Pace) -> Pace {
        let one = |s: &str| {
            if s.is_empty() {
                vec![]
            } else {
                vec![s.to_string()]
            }
        };
        Pace {
            infra: st.infra,
            no_vm: st.no_vm,
            paged: one(&st.paged_open),
            orphan: one(&st.orphan),
            refusals: prev.refusals.clone(),
            orphan_since_ms: st.orphan_since * 1000,
            redriven: st.redriven.clone(),
            pause_lifts: st.pause_lifts,
            infra_batch: prev.infra_batch.clone(),
            pause_paged: prev.pause_paged,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoCarry {
    pub state: State,
    pub round_key: Option<String>,
    #[serde(default)]
    pub pace: Pace,
    #[serde(default)]
    pub base_moved: Option<(String, u64)>,
    /// Heads whose release failed to build or verify: never landed again.
    #[serde(default)]
    pub release_refused: Vec<String>,
    /// Per member: the tip that last conflicted and how many cuts in a row it did.
    #[serde(default)]
    pub conflict_streaks: BTreeMap<String, (String, u32)>,
    #[serde(default)]
    pub held_keys: Vec<String>,
    /// The (id, cause tag, tip) of each bead the last note effect named as left out of the cut.
    #[serde(default)]
    pub left_noted: Vec<(String, String, String)>,
    /// Per member: the key and tip of the merge conflict last noted on it, so one is noted once.
    #[serde(default)]
    pub conflict_noted: BTreeMap<String, (String, String)>,
    /// Pool members refused for an unlanded prerequisite, with the first one, as of the last pass.
    #[serde(default)]
    pub blocked: BTreeMap<String, String>,
    /// The round the machine is driving: its batch, members, tree and base.
    #[serde(default)]
    pub batch: Option<String>,
    #[serde(default)]
    pub members: Vec<(String, String)>,
    #[serde(default)]
    pub wt: String,
    #[serde(default)]
    pub base: String,
    #[serde(default)]
    pub own_testenv: bool,
    /// Certify passes of this round whose VM was lost under them (sp-e30jhh).
    #[serde(default)]
    pub lost_vms: u32,
    /// This round's unnamed certify red has already been attributed.
    #[serde(default)]
    pub attributed: bool,
    /// The phase and first failing line of the certify pass whose red this round was attributed
    /// for; leads every later reason the round ends with.
    #[serde(default)]
    pub pass_red: String,
    /// The attribution's survivors await certify, which starts once no pass scope of the round is alive.
    #[serde(default)]
    pub certify_held: bool,
    /// An eject the queue held because a pass of the round was running; issued again once none is.
    #[serde(default)]
    pub eject_held: Option<EjectHold>,
    /// The gate-red eject asked for and not yet answered; nothing else drives the round meanwhile.
    #[serde(default)]
    pub eject_gate_red: Option<Leg>,
    /// Certify passes of this round whose VM answered ssh and never started the round.
    #[serde(default)]
    pub no_output_vms: u32,
    /// Passes of this round that faulted in their own setup, before any suite or test phase ran.
    #[serde(default)]
    pub setup_faults: u32,
    /// The unit key of the live leg, when it started, and which run of the corpus it is.
    #[serde(default)]
    pub leg: Option<String>,
    #[serde(default)]
    pub leg_at_ms: u64,
    /// The head the round was last seen at, and the head the live leg was started for.
    #[serde(default)]
    pub head: String,
    #[serde(default)]
    pub leg_head: String,
    /// The head whose move already discarded the leg: a move is handled once.
    #[serde(default)]
    pub discarded_head: String,
    /// The head the discarded pass was for and the beads ejected when the head moved: a later abandon names them.
    #[serde(default)]
    pub moved_from: String,
    #[serde(default)]
    pub moved_ejected: Vec<String>,
    /// The head the attribution rebuilt the round tree at, which the certify that follows is for.
    #[serde(default)]
    pub certify_head: String,
    #[serde(default)]
    pub run: u32,
    /// The head whose recorded red was already re-attributed: it is attributed once per head.
    #[serde(default)]
    pub red_attributed_head: String,
    /// Times the carried leg has been started again because it never ran or vanished.
    #[serde(default)]
    pub leg_restarts: u32,
    /// Consecutive observes that did not list the carried leg's unit.
    #[serde(default)]
    pub leg_missing: u32,
    /// The engine time (ms) of the next look the snapshot's clocks ask for: the undriven grace, a pause's bound, a cut hold's end.
    #[serde(default)]
    pub look_at_ms: u64,
    /// The base the red round was cut on, recorded when its pause is written: a landing past it lifts the pause.
    #[serde(default)]
    pub paused_on: Option<String>,
    /// The round whose outcome last asked for a hold, until that hold is announced.
    #[serde(default)]
    pub pause_cause: Option<PauseCause>,
    /// Attributions that ended with no outcome, kept across the round being forgotten and adopted again.
    #[serde(default)]
    pub no_outcome: Vec<NoOutcome>,
    /// The hold announced on `alarm/round-pause:<repo>` and not yet cleared.
    #[serde(default)]
    pub pause_alarm: Option<PauseAlarm>,
    /// Why this repo's last pass cut nothing while members waited, named
    /// (law-a-failure-carries-its-own-explanation); logged once each time it changes.
    #[serde(default)]
    pub skip_why: Option<String>,
    /// The assemble error of the last cut and the ticks it has now failed the same way running.
    #[serde(default)]
    pub assemble_failed: Option<(String, u32)>,
    /// Members `queue round open` refused, as id → (tip, base, kind): each stays out of the cut
    /// until its tip or the base moves. Kinds in `LEG_ONLY_REFUSALS` are not kept.
    #[serde(default)]
    pub refused: BTreeMap<String, (String, String, String)>,
    /// The testenv images refused members wait on, by tag: each is built once.
    #[serde(default)]
    pub images: BTreeMap<String, ImageWant>,
    /// The base the round was re-certified on after a base-moved land refusal: at most once per
    /// base change.
    #[serde(default)]
    pub recertified_on: Option<String>,
    /// The open rounds of other actors this task has adopted: each is adopted once while it stays open.
    #[serde(default)]
    pub adopted: Vec<String>,
    /// The rounds stacked above this one, oldest first: each carries only its own round's fields,
    /// the rest of the repo's carry being this one's.
    #[serde(default)]
    pub above: Vec<RepoCarry>,
    /// Land attempts, newest last.
    #[serde(default)]
    pub land_attempts: Vec<LandAttempt>,
    /// The round is `Landing` with no `land` asked: the next attempt is not due, or none is left.
    #[serde(default)]
    pub land_deferred: bool,
    /// Abandons that did not end their round, asked again while it stands green.
    #[serde(default)]
    pub owed_abandons: Vec<OwedAbandon>,
    /// The round was cut on the head of a round still open; it is gone when that one is voided.
    #[serde(default)]
    pub stacked: bool,
    /// The landing ref the round was cut against, which `base` is not for a stacked round; a
    /// base-moved re-certify moves it to the ref land reported.
    #[serde(default)]
    pub landing_base: String,
    /// Since when the round has waited, unmoved, on the outcome of an effect it issued.
    #[serde(default)]
    pub waiting: Option<Waiting>,
    /// The gate reds recorded against the round's members, `(id, tip, the gate's mark)`: evidence a pass ends on, never a reason to stop one.
    #[serde(default)]
    pub gate_red: Vec<(String, String, String)>,
    /// The open round's red record as the host last read it.
    #[serde(default)]
    pub red_record: Option<RedRecord>,
    /// The batch the last reconcile dropped because the lifecycle had already settled it.
    #[serde(default)]
    pub reconciled: Option<String>,
    /// Round identities that ended unjudged since the repo's last landing: none is cut again.
    #[serde(default)]
    pub unjudged: Vec<Unjudged>,
    /// Members that owe a solo trial, next to be tried first. A landing does not clear it.
    #[serde(default)]
    pub owing: Vec<Owing>,
    /// The next cut belongs to an owing member.
    #[serde(default)]
    pub owing_turn: bool,
    /// The identity a cut was last refused for, until a round is cut or the repo lands.
    #[serde(default)]
    pub unjudged_refused: Option<String>,
    /// The refusal announced on `alarm/round-unjudged:<repo>` and not yet cleared.
    #[serde(default)]
    pub unjudged_alarm: Option<UnjudgedAlarm>,
    /// The override the cut now being made uses, spent once its round is open.
    #[serde(default)]
    pub recut: Option<pace::Recut>,
    /// Members of a round that passed, at the tips it passed them: cut alone until they land.
    #[serde(default)]
    pub proven: Vec<(String, String)>,
    /// The overrides naming members that are used or refused ([`recut_key`]).
    #[serde(default)]
    pub recut_done: Vec<String>,
}

/// One `round land` of a head.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandAttempt {
    pub batch: String,
    pub head: String,
    pub at_ms: u64,
    pub verdict: LandVerdict,
    pub cause: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LandVerdict {
    Landed,
    /// The base moved under the round: it is certified again.
    BaseMoved,
    /// The outcome never came back.
    Lost,
    /// The head's release failed: the head is never landed again.
    ReleaseRefused,
    /// The release got no verdict for a cause outside the head: landed again.
    Unanswered,
    /// Any other refusal.
    Refused,
}

impl LandVerdict {
    /// `round land` refused the head it was asked for. A moved base is redriven, not refused.
    pub fn refused(self) -> bool {
        match self {
            LandVerdict::ReleaseRefused | LandVerdict::Unanswered | LandVerdict::Refused => true,
            LandVerdict::Landed | LandVerdict::BaseMoved | LandVerdict::Lost => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwedAbandon {
    pub leg: Leg,
    pub tries: usize,
    pub at_ms: u64,
}

/// When the attempt after `tries` failures, the last at `last_ms`, is due; `None` once none is left.
pub fn retry_due_ms(tries: usize, last_ms: u64) -> Option<u64> {
    match tries {
        0 => Some(0),
        n if n >= LAND_ATTEMPTS => None,
        n => Some(last_ms + (LAND_RETRY_BASE_MS << (n - 1))),
    }
}

/// When `batch` at `head` may next be landed: the wait doubles after each unanswered attempt up
/// to [`LAND_RETRY_CAP_MS`], and attempts never run out, as only the host has to change.
pub fn land_due_ms(attempts: &[LandAttempt], batch: &str, head: &str) -> u64 {
    let ours = attempts.iter().filter(|a| {
        a.verdict == LandVerdict::Unanswered && a.batch == batch && a.head == head
    });
    let (tries, last) = ours.fold((0u32, 0), |(n, last), a| (n + 1, a.at_ms.max(last)));
    match tries {
        0 => 0,
        n => last + (LAND_RETRY_BASE_MS << (n - 1).min(16)).min(LAND_RETRY_CAP_MS),
    }
}

/// A round identity (base, members at their tips) that ended `round-unjudged`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unjudged {
    pub base: String,
    /// [`core::round_key`] of the members.
    pub members: String,
    /// The rounds that ended unjudged on it, oldest first.
    pub rounds: Vec<String>,
    /// The last one's reason: its red suites and what their menders answered.
    pub why: String,
    /// Selections that assembled or opened down to this identity.
    #[serde(default)]
    pub selections: Vec<String>,
    #[serde(default)]
    pub spent: Option<pace::Recut>,
}

impl Unjudged {
    pub fn identity(&self) -> String {
        identity(&self.base, &self.members)
    }

    pub fn latest(&self) -> &str {
        self.rounds.last().map_or("", String::as_str)
    }

    /// The unspent override naming the latest round to end unjudged on this identity.
    pub fn allowed<'a>(&self, recuts: &'a [pace::Recut]) -> Option<&'a pace::Recut> {
        recuts.iter().rfind(|r| self.usable(r))
    }

    pub fn usable(&self, r: &pace::Recut) -> bool {
        r.batch == self.latest() && self.spent.as_ref() != Some(r)
    }

    pub fn exit(&self, repo: &str) -> String {
        format!("change a member's tip, the base or the members, or: batcher recut --repo {repo} --batch {} --by concierge --reason \"<what changed>\"", self.latest())
    }
}

/// One announced refusal.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnjudgedAlarm {
    /// The identity and its latest round: a change of either is announced again.
    pub stamp: String,
    pub key: String,
    pub undelivered: bool,
}

/// The identity of a round built on `base` with the members `round_key` names.
pub fn identity(base: &str, round_key: &str) -> String {
    digest(&format!("{base} {round_key}"))
}

pub fn recut_said(r: &pace::Recut) -> String {
    format!("recut by {}: {}", r.by, r.reason)
}

/// The `alarm/<reference>` of `repo`'s refusal to cut an unjudged round again.
pub fn unjudged_reference(repo: &str) -> String {
    format!("round-unjudged:{repo}")
}

/// An attribution that ended with no outcome, by its inputs: another is admitted only by a changed input.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoOutcome {
    pub batch: String,
    pub head: String,
    /// `core::round_key` of the members at their tips.
    pub members: String,
    /// The pause this end wrote was seen standing.
    #[serde(default)]
    pub pause_seen: bool,
    /// The machine lifted the pause: the round is abandoned rather than attributed again.
    #[serde(default)]
    pub lifted: bool,
    /// The refusal to attribute again has been logged.
    #[serde(default)]
    pub said: bool,
}

/// A round and the text its hold was asked to carry: only a hold carrying it is the round's.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PauseCause {
    pub round: String,
    pub why: String,
}

/// One announced hold.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PauseAlarm {
    /// A scoped stop, which is one hold whatever the pause file beside it says.
    pub stopped: bool,
    pub since: u64,
    pub round: Option<String>,
    /// The key of the last raise, which names the one whose failure is owed a retry.
    pub key: String,
    pub undelivered: bool,
}

/// One testenv image refused members need.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageWant {
    /// The member tip the image is built from.
    pub tip: String,
    pub members: Vec<String>,
    /// The key of the build's unit while no result of it has come.
    pub unit: Option<String>,
    pub failed: bool,
    #[serde(default)]
    pub at_ms: u64,
    /// Each member's refused tip: a moved base drops its refusal, and the want must outlive that.
    #[serde(default)]
    pub tips: BTreeMap<String, String>,
    /// The round executor the image is awaited on: nothing is built for it here, and its
    /// members are readmitted once the executor holds the tag.
    #[serde(default)]
    pub executor: Option<String>,
}

/// The unit key of the build of `tag`; [`image_of_key`] reads it back.
pub fn image_unit_key(repo: &str, tag: &str) -> String {
    format!("{repo}{IMAGE_KEY}{tag}")
}

pub fn image_of_key(key: &str) -> Option<(&str, &str)> {
    key.split_once(IMAGE_KEY)
}

/// The wanted tags `held` finds in the place each is wanted; with nothing wanted it is never asked.
pub fn images_held(rc: &RepoCarry, held: &dyn Fn(&str, &ImageWant) -> bool) -> Vec<String> {
    rc.images
        .iter()
        .filter(|(tag, want)| held(tag, want))
        .map(|(tag, _)| tag.clone())
        .collect()
}

pub fn image_leg(repo: &str, tag: &str, want: &ImageWant) -> Leg {
    Leg {
        key: format!("{repo}:image:{tag}"),
        unit: image_unit_key(repo, tag),
        image: tag.to_string(),
        head: want.tip.clone(),
        ..Leg::on(repo)
    }
}

/// The clean that also removes the kept log: asked only for a tag no want names.
pub fn image_clean_with_log(repo: &str, tag: &str) -> Act {
    Leg {
        key: format!("{repo}:image:{tag}:clean"),
        unit: image_unit_key(repo, tag),
        image: tag.to_string(),
        log: image_log_name(repo, tag),
        ..Leg::on(repo)
    }
    .act(IMAGE_CLEAN)
}

pub fn image_clean(repo: &str, tag: &str) -> Act {
    Leg {
        key: format!("{repo}:image:{tag}:clean"),
        unit: image_unit_key(repo, tag),
        image: tag.to_string(),
        ..Leg::on(repo)
    }
    .act(IMAGE_CLEAN)
}

/// Why a testenv image build gave no image; the word is the leg's `cause`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFail {
    Exit,
    Wall,
    Harness,
}

impl ImageFail {
    pub fn word(self) -> &'static str {
        match self {
            ImageFail::Exit => "exit",
            ImageFail::Wall => "wall",
            ImageFail::Harness => "harness",
        }
    }
}

/// The file name of the kept log of the build of `tag`, beside its checkout under `<run>/worktree`.
pub fn image_log_name(repo: &str, tag: &str) -> String {
    format!(".image-{repo}-{tag}.log")
}

/// A held eject, and whether its act is out: the round is waiting on that act's outcome.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EjectHold {
    pub eject: cut::HeldEject,
    #[serde(default)]
    pub issued: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    pub state: State,
    pub since_ms: u64,
}

impl RepoCarry {
    pub fn live(&self) -> bool {
        !matches!(self.state, State::Idle | State::Held)
    }

    /// This carry's own round, without what the repo shares across its rounds.
    pub fn round(&self) -> RepoCarry {
        RepoCarry {
            state: self.state,
            round_key: self.round_key.clone(),
            batch: self.batch.clone(),
            members: self.members.clone(),
            wt: self.wt.clone(),
            base: self.base.clone(),
            own_testenv: self.own_testenv,
            lost_vms: self.lost_vms,
            setup_faults: self.setup_faults,
            attributed: self.attributed,
            pass_red: self.pass_red.clone(),
            certify_held: self.certify_held,
            eject_held: self.eject_held.clone(),
            leg: self.leg.clone(),
            leg_at_ms: self.leg_at_ms,
            head: self.head.clone(),
            leg_head: self.leg_head.clone(),
            discarded_head: self.discarded_head.clone(),
            moved_from: self.moved_from.clone(),
            moved_ejected: self.moved_ejected.clone(),
            certify_head: self.certify_head.clone(),
            run: self.run,
            leg_restarts: self.leg_restarts,
            leg_missing: self.leg_missing,
            recertified_on: self.recertified_on.clone(),
            stacked: self.stacked,
            landing_base: self.landing_base.clone(),
            waiting: self.waiting,
            gate_red: self.gate_red.clone(),
            red_record: self.red_record.clone(),
            recut: self.recut.clone(),
            land_deferred: self.land_deferred,
            ..RepoCarry::default()
        }
    }

    /// What the repo shares, with `round` as the one round the machine is moving.
    pub fn holding(&self, round: &RepoCarry) -> RepoCarry {
        RepoCarry {
            above: vec![],
            ..self.clone()
        }
        .with_round(round)
    }

    pub fn with_round(self, round: &RepoCarry) -> RepoCarry {
        RepoCarry {
            state: round.state,
            round_key: round.round_key.clone(),
            batch: round.batch.clone(),
            members: round.members.clone(),
            wt: round.wt.clone(),
            base: round.base.clone(),
            own_testenv: round.own_testenv,
            lost_vms: round.lost_vms,
            setup_faults: round.setup_faults,
            attributed: round.attributed,
            pass_red: round.pass_red.clone(),
            certify_held: round.certify_held,
            eject_held: round.eject_held.clone(),
            leg: round.leg.clone(),
            leg_at_ms: round.leg_at_ms,
            head: round.head.clone(),
            leg_head: round.leg_head.clone(),
            discarded_head: round.discarded_head.clone(),
            moved_from: round.moved_from.clone(),
            moved_ejected: round.moved_ejected.clone(),
            certify_head: round.certify_head.clone(),
            run: round.run,
            leg_restarts: round.leg_restarts,
            leg_missing: round.leg_missing,
            recertified_on: round.recertified_on.clone(),
            stacked: round.stacked,
            landing_base: round.landing_base.clone(),
            waiting: round.waiting,
            gate_red: round.gate_red.clone(),
            red_record: round.red_record.clone(),
            recut: round.recut.clone(),
            land_deferred: round.land_deferred,
            ..self
        }
    }

    /// The live rounds, lowest first.
    pub fn rounds(&self) -> Vec<RepoCarry> {
        std::iter::once(self.round())
            .chain(self.above.iter().cloned())
            .filter(RepoCarry::live)
            .collect()
    }

    /// `shared` with `rounds` (lowest first) as its rounds, or at `idle` when there are none.
    pub fn rebuilt(shared: &RepoCarry, mut rounds: Vec<RepoCarry>, idle: State) -> RepoCarry {
        let first = if rounds.is_empty() {
            RepoCarry {
                state: idle,
                ..RepoCarry::default()
            }
        } else {
            rounds.remove(0)
        };
        RepoCarry {
            above: rounds,
            ..shared.holding(&first)
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    pub repos: BTreeMap<String, RepoCarry>,
}

impl State {
    /// A round is open and the machine is moving it.
    pub fn drives_a_round(self) -> bool {
        !matches!(
            self,
            State::Idle | State::Held | State::Orphan | State::Done
        )
    }
}

/// Whether the carry `body` has any repo driving a round.
pub fn driving(body: &str) -> bool {
    serde_json::from_str::<Carry>(body)
        .is_ok_and(|c| c.repos.values().any(|r| r.state.drives_a_round()))
}

/// The ask the pause files through the host's alarm delivery.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ask {
    pub reference: String,
    pub kind: String,
    pub message: round_codes::Message,
    pub binding: Option<String>,
}

/// Everything one act of this task (and of `batcher.forge`) carries as its input.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Leg {
    pub repo: String,
    /// The eject an EJECT act issues again verbatim, when it is a held one.
    #[serde(default)]
    pub held: Option<cut::HeldEject>,
    /// The act's idempotency key, as the contract's Act table gives it.
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub members: Vec<(String, String)>,
    #[serde(default)]
    pub versions: BTreeMap<String, u64>,
    #[serde(default)]
    pub round_key: String,
    #[serde(default)]
    pub batch: String,
    #[serde(default)]
    pub base: String,
    #[serde(default)]
    pub wt: String,
    #[serde(default)]
    pub bead: String,
    #[serde(default)]
    pub why: String,
    /// A note leg that adds to what the cut's own note named: it prunes no record and settles no condition.
    #[serde(default)]
    pub append: bool,
    /// The unit a leg runs under (`unit_key`), for the legs that start one.
    #[serde(default)]
    pub unit: String,
    #[serde(default)]
    pub head: String,
    /// The opened batch PR a forge `shots` comments on.
    #[serde(default)]
    pub pr: String,
    /// The testenv image tag an image build or its clean is for.
    #[serde(default)]
    pub image: String,
    /// The head of the open round an assemble builds on, when it stacks; empty for the landing ref.
    #[serde(default)]
    pub onto: String,
    /// A pause alarm that clears the standing one first: its retained title names the hold before.
    #[serde(default)]
    pub replaces: bool,
    /// How many members were ejected before this abandon, when the leg knows.
    #[serde(default)]
    pub ejected: Option<usize>,
    /// The failure a `tell` reports is of an open that is being retried on its round.
    #[serde(default)]
    pub retried: bool,
    /// The suites a red certify named, for the abandon to keep their evidence.
    #[serde(default)]
    pub reds: Vec<String>,
    /// The results of the corpus pass an attribution leg follows: it attributes that pass's red
    /// tests from them instead of running the corpus again.
    #[serde(default)]
    pub after_pass: String,
    /// The attribution follows a red certify: it reads the pass `queue round certify` kept for the batch.
    #[serde(default)]
    pub after_certify: bool,
    /// Why an image build gave no image: `exit`, `wall` or `harness`.
    #[serde(default)]
    pub cause: String,
    /// The kept build log an image rework quotes, and removes.
    #[serde(default)]
    pub log: String,
    /// The members, at their tips, of the open rounds a stacked assemble builds on.
    #[serde(default)]
    pub below: Vec<(String, String)>,
    /// What a withdraw records on the member it returns.
    #[serde(default)]
    pub conflict: cut::MergeConflict,
    /// What a person said changed, on the cut their override allowed and the clear it caused.
    #[serde(default)]
    pub recut: String,
}

/// Where the corpus leg `unit` of the round tree `wt` keeps its results.
pub fn round_results(wt: &str, unit: &str) -> std::path::PathBuf {
    std::path::Path::new(wt).join(format!(".round-results-{unit}"))
}

impl Leg {
    pub fn on(repo: &str) -> Leg {
        Leg {
            repo: repo.to_string(),
            ..Leg::default()
        }
    }

    pub fn act(&self, effect: &str) -> Act {
        Act::new(effect, self.key.clone())
            .with_input(serde_json::to_string(self).unwrap_or_default())
    }
}

/// What `assemble` answers: the members that merged cleanly on `base`, in `wt`, and the facts the
/// cut's set-asides need.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assembled {
    #[serde(default)]
    pub merged: Vec<(String, String)>,
    #[serde(default)]
    pub wt: String,
    #[serde(default)]
    pub base: String,
    #[serde(default)]
    pub own_testenv: bool,
    /// Members whose merge conflicted with the round's own accumulation, at their tips.
    #[serde(default)]
    pub conflicts: Vec<(String, String)>,
    /// Members whose merge conflicted with the base itself: the rebase path's.
    #[serde(default)]
    pub base_conflicts: Vec<String>,
    /// What git said of each member in `conflicts`, by id.
    #[serde(default)]
    pub details: BTreeMap<String, cut::MergeConflict>,
    /// What the assemble cleared from the round tree's path before building there.
    #[serde(default)]
    pub cleared: Option<String>,
    /// Members whose tip the base already holds, so no round can carry them.
    #[serde(default)]
    pub unchanged: Vec<Unchanged>,
}

/// A member with nothing to merge: `landed` is the commit on the base that names it, empty when
/// none does. A branch nobody committed to is on the base too, so only `landed` says it was done.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unchanged {
    pub id: String,
    pub tip: String,
    #[serde(default)]
    pub landed: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Opened {
    #[serde(default)]
    pub batch: String,
    /// The members a refused open named as not admitted, as (id, kind, why); nothing opened.
    #[serde(default)]
    pub refused: Vec<(String, String, String)>,
    /// The testenv tag each image-absent refusal names, by member id.
    #[serde(default)]
    pub images: BTreeMap<String, String>,
    /// The round executor that lacks each image-absent member's image, by member id.
    #[serde(default)]
    pub executors: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Landed {
    /// The round `land` left staged behind it, to promote.
    #[serde(default)]
    pub staged: Option<String>,
    /// `round land` refused base-moved (its exit): the `base` the queue wrote on the rebuilt
    /// round's record. The round is certified again, not landed.
    #[serde(default)]
    pub base_moved: Option<String>,
    /// `round land` refused because the release built from the head failed `release build` or `release verify`.
    #[serde(default)]
    pub release_refused: Option<ReleaseRefused>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseRefused {
    pub line: String,
    /// The members whose changed paths the refusal names.
    #[serde(default)]
    pub implicated: Vec<String>,
    /// Verify failed only for a cause outside the head: nothing is charged and it is landed again.
    #[serde(default)]
    pub unanswered: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Promoted {
    #[serde(default)]
    pub batch: String,
    #[serde(default)]
    pub members: Vec<(String, String)>,
    #[serde(default)]
    pub attested: bool,
}

/// The pinned values `decide` reads, from the task's keys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Policy {
    pub orphan_wait_s: u64,
    pub wall_ms: u64,
    pub max_members: usize,
    pub max_open: usize,
    pub pause_lift_s: u64,
}

impl Default for Policy {
    /// The registered defaults (`spira/conf.d/SPIRA_BATCHER_ORPHAN_REDRIVE_SECS`, `_WALL_SECS`).
    fn default() -> Self {
        Policy {
            orphan_wait_s: 600,
            wall_ms: 3_600_000,
            max_members: cut_limits::MAX_CUT_MEMBERS,
            max_open: 1,
            pause_lift_s: 900,
        }
    }
}

impl Policy {
    pub fn pinned(pinned: &BTreeMap<String, String>) -> Policy {
        let d = Policy::default();
        let num = |k: &str| pinned.get(k).and_then(|v| v.trim().parse::<u64>().ok());
        Policy {
            orphan_wait_s: num("SPIRA_BATCHER_ORPHAN_REDRIVE_SECS").unwrap_or(d.orphan_wait_s),
            wall_ms: num("SPIRA_BATCHER_WALL_SECS").map_or(d.wall_ms, |s| s * 1000),
            max_open: num("SPIRA_ROUND_MAX_OPEN").map_or(d.max_open, |n| (n as usize).max(1)),
            pause_lift_s: num("SPIRA_BATCHER_PAUSE_LIFT_SECS").unwrap_or(d.pause_lift_s),
            ..d
        }
    }
}

/// How a stopped unit ends: the abandon of a round stops its legs with this.
pub const SIGTERM: i32 = 15;

/// The `why` of a [`CORPUS`] leg that is the attribution (`batcher attribute`), not the corpus.
pub const ATTRIBUTE: &str = "attribute";
/// The line `queue round certify` names its red output file by (`io::round_certify`).
pub const RED_OUTPUT: &str = "red-output=";

/// The keys of this task's leg units among `listed` that are running.
pub fn running_legs(listed: &[unit_model::UnitDetail]) -> Vec<String> {
    use unit_model::{UnitHandle, UnitState};
    listed
        .iter()
        .filter(|d| matches!(d.state, UnitState::Active | UnitState::Activating))
        .filter_map(|d| {
            UnitHandle::named(&d.name)
                .owner()
                .filter(|(t, _)| t == NAME)
                .map(|(_, k)| k)
        })
        .collect()
}

/// Whether any of `listed`, the units found under one round-recert driver's name, is running.
pub fn recert_live(listed: &[unit_model::UnitDetail]) -> bool {
    listed.iter().any(|d| {
        matches!(
            d.state,
            unit_model::UnitState::Active | unit_model::UnitState::Activating
        )
    })
}

/// How long past its wall a leg with no `unit.ran` is given before it is judged lost.
pub const LEG_GRACE_MS: u64 = 120_000;
/// How long past its start a leg with no `unit.ran` is judged lost: a wall and grace, and for
/// the attribution one wall for each of the corpus runs it may make (`members + 2`).
pub fn leg_deadline_ms(policy: &Policy, attributing: bool, members: usize) -> u64 {
    let runs = if attributing { members as u64 + 2 } else { 1 };
    policy.wall_ms * runs + LEG_GRACE_MS
}

/// How long a started leg may go unlisted before it counts as missing.
pub const LEG_START_GRACE_MS: u64 = 30_000;
/// Consecutive observes that must miss the leg before it is started again or the round abandoned.
pub const LEG_MISSING_OBSERVES: u32 = 2;
/// Cause word on the `.result` line of a round abandoned for want of a driver.
pub const NO_DRIVER: &str = "no-driver";
pub const ROUND_FLIP_LIMIT: &str = round_codes::ROUND_FLIP_LIMIT;
pub const ROUND_UNJUDGED: &str = round_codes::ROUND_UNJUDGED;
/// `queue round certify`'s line for a pass the machine left without a verdict: it is not
/// attributed, and its identity stays cuttable.
pub const INFRA_FAULT: &str = "fault=infra-fault";
/// How many times a round whose VM was lost under its certify is certified again before the
/// loss is the host's to look at (pace Infra): a lost VM says nothing about the members.
pub const LOST_VM_RECERTIFIES: u32 = 2;
/// How many times a round whose VM produced no output is certified again, on a fresh VM, before
/// it is parked: a second such VM says the image or the provider is at fault, not the members.
pub const NO_OUTPUT_RECERTIFIES: u32 = 1;
/// How many times a round whose pass faulted in its own setup is certified again before it is
/// parked: the pass held no verdict, so a member is no more implicated by a second one.
pub const SETUP_FAULT_RECERTIFIES: u32 = 1;

pub fn step(state: State, event: Trigger) -> Result<State, String> {
    table_step(NAME, TABLE, state, event)
}

/// The row of `table` for `(state, event)`, or a refusal naming the state.
pub fn table_step<S: Copy + PartialEq + std::fmt::Debug, T: Copy + PartialEq + std::fmt::Debug>(
    task: &str,
    table: &[(S, T, S)],
    state: S,
    event: T,
) -> Result<S, String> {
    table
        .iter()
        .find(|(s, t, _)| *s == state && *t == event)
        .map(|(_, _, to)| *to)
        .ok_or_else(|| format!("{task}: {event:?} is not legal in state {state:?}"))
}

/// A short stable digest of `s` (FNV-1a), so a unit name stays under systemd's bound.
pub fn digest(s: &str) -> String {
    unit_model::digest(s)
}

/// The unit key of a leg: repo, round, what, run. Parsed back from `unit.ran` by `key_for`.
pub fn unit_key(repo: &str, round: &str, what: &str, run: u32) -> String {
    format!("{}.{what}{run}", unit_model::round_stem(repo, round))
}

/// `queue round certify`'s argv for `leg`: it names the head the leg is for when the attribution rebuilt the tree.
pub fn certify_argv(queue_bin: &str, leg: &Leg) -> Vec<String> {
    let mut argv = vec![
        queue_bin.to_string(),
        "round".into(),
        "certify".into(),
        leg.batch.clone(),
        leg.repo.clone(),
        "--by".into(),
        "batcher".into(),
    ];
    if !leg.head.is_empty() {
        argv.extend(["--rehead".to_string(), leg.head.clone()]);
    }
    argv
}

/// Where a certify leg's output is kept, relative to the run's parent.
pub fn certify_output_file(batch: &str, run: u32) -> String {
    format!("run/rounds/{batch}.certify-{run}.out")
}

/// Where a round's kept pass results are, relative to the run's parent.
pub fn kept_results_file(batch: &str) -> String {
    format!("run/rounds/{batch}.results")
}

/// Where a refused land leg's output is kept, relative to the run's parent.
pub fn land_output_file(batch: &str, run: u32) -> String {
    format!("run/rounds/{batch}.land-{run}.out")
}

/// Why a certify leg that judged nothing leaves its round open: its last line and the kept file.
pub fn certify_fault_reason(exit: Exit, out: &str, kept: &str) -> String {
    let said = out
        .trim()
        .lines()
        .last()
        .map(|l| format!(": {l}"))
        .unwrap_or_default();
    format!("queue round certify exited ({exit:?}) naming no verdict and no suite{said}; its output is kept at {kept}; the round is left open")
}

/// The verdict line and the red suites a `queue round certify` leg printed.
pub fn certify_red_evidence(out: &str) -> (Option<String>, Vec<String>) {
    let verdict = out
        .lines()
        .rev()
        .find(|l| l.contains(" is RED at "))
        .map(|l| l.trim().to_string());
    let reds = out
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("red="))
        .map(|r| {
            r.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    (verdict, reds)
}

/// What a red certify pass said went red: its last `red-reason=` line, else its red suites, else
/// its verdict line; empty when the output says none.
pub fn pass_red_of(out: &str) -> String {
    if let Some(r) = out
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("red-reason="))
    {
        return r.trim().to_string();
    }
    match certify_red_evidence(out) {
        (_, reds) if !reds.is_empty() => reds.join(","),
        (Some(v), _) => v,
        (None, _) => String::new(),
    }
}

pub fn green(exit: Exit) -> bool {
    exit == Exit::Code(0)
}

/// The cut `screen::cut_pool` → `refuse_blocked` → `base_fix_lane` → `select_round` →
/// `cap_round` → `should_cut` selects from `repo`, with its round key; `None` when nothing triggers.
pub fn select(repo: &Repo, max_members: usize) -> Option<(Vec<core::Member>, String)> {
    select_why(repo, max_members).ok()
}

/// [`select`], or why nothing was cut: one line per waiting member set aside (empty when the
/// pool is). The blocked are refused before the round is selected, so a feature group whose
/// every member waits on an unlanded prerequisite never starves the catch-all.
pub fn select_why(
    repo: &Repo,
    max_members: usize,
) -> Result<(Vec<core::Member>, String), Vec<String>> {
    select_split(repo, max_members).0
}

pub type Selection = Result<(Vec<core::Member>, String), Vec<String>>;

/// [`select_why`], with every pool member the selection kept out of the cut and why.
pub fn select_split(repo: &Repo, max_members: usize) -> (Selection, Vec<cut::LeftOut>) {
    use cut::{Cause, LeftOut};
    let mut why: Vec<String> = Vec::new();
    let mut left: Vec<LeftOut> = Vec::new();
    let out = |m: &core::Member, cause| LeftOut {
        id: m.id.clone(),
        tip: m.tip.clone(),
        cause,
    };
    let pool: Vec<core::Member> = repo.pool.iter().map(|m| m.core(&repo.blockers)).collect();
    let sifted: BTreeMap<String, String> = repo
        .pool
        .iter()
        .filter_map(|m| m.sifted_tip.clone().map(|t| (m.id.clone(), t)))
        .collect();
    let screened = cut::cut_pool(pool.clone(), &sifted);
    for m in pool
        .iter()
        .filter(|m| !screened.iter().any(|s| s.id == m.id))
    {
        why.push(format!("{}: no sift pass at its tip {}", m.id, m.tip));
        left.push(out(m, Cause::NoSift));
    }
    let blocked_out =
        |before: &[core::Member], blocked: &[core::BlockedRefusal], left: &mut Vec<LeftOut>| {
            left.extend(blocked.iter().filter_map(|r| {
                before.iter().find(|m| m.id == r.id).map(|m| {
                    out(
                        m,
                        Cause::Blocked {
                            dep: r.blocker.clone(),
                        },
                    )
                })
            }));
        };
    let (kept, blocked) = core::refuse_blocked(screened.clone());
    why.extend(blocked.iter().map(|r| r.to_string()));
    blocked_out(&screened, &blocked, &mut left);
    let (selected, kind) = core::select_round(core::base_fix_lane(kept.clone()));
    if let core::RoundKind::Feature(root) = &kind {
        left.extend(
            kept.iter()
                .filter(|m| !selected.iter().any(|s| s.id == m.id))
                .map(|m| out(m, Cause::OutsideFeature { root: root.clone() })),
        );
    }
    let (capped, _) = core::cap_round(core::topo_order(&selected), max_members);
    left.extend(
        selected
            .iter()
            .filter(|m| !capped.iter().any(|c| c.id == m.id))
            .map(|m| out(m, Cause::RoundFull { cap: max_members })),
    );
    let (pool, blocked) = core::refuse_blocked(capped.clone());
    why.extend(blocked.iter().map(|r| r.to_string()));
    blocked_out(&capped, &blocked, &mut left);
    if core::should_cut(&core::TriggerInputs {
        pool: &pool,
        main_red: false,
        batch_open: false,
    })
    .is_none()
    {
        return (Err(why), left);
    }
    let key = core::round_key(
        &pool
            .iter()
            .map(|m| (m.id.clone(), m.tip.clone()))
            .collect::<Vec<_>>(),
    );
    (Ok((pool, key)), left)
}

/// The leg of the note a cut owes the beads it left out, one per bead, only when the set differs
/// from `noted`, the last one named; an emptied set is sent once, so its records are dropped.
pub fn left_out_note(
    repo: &str,
    noted: &mut Vec<(String, String, String)>,
    mut left: Vec<cut::LeftOut>,
    conditions_over: &[String],
) -> Option<Leg> {
    let mut seen = std::collections::BTreeSet::new();
    left.retain(|l| seen.insert(l.id.clone()));
    let named: Vec<(String, String, String)> = left
        .iter()
        .map(|l| (l.id.clone(), l.key(), l.tip.clone()))
        .chain(
            conditions_over
                .iter()
                .map(|d| (d.clone(), "condition-over".into(), String::new())),
        )
        .collect();
    if named == *noted {
        return None;
    }
    let cleared = left.is_empty() && !noted.is_empty();
    *noted = named;
    if left.is_empty() && !cleared && conditions_over.is_empty() {
        return None;
    }
    let why = serde_json::to_string(&left).unwrap_or_default();
    Some(Leg {
        key: format!(
            "{repo}:left-out:{}",
            digest(&format!("{why}{}", conditions_over.join(",")))
        ),
        why,
        ..Leg::on(repo)
    })
}

/// The leg noting each conflict of an assemble not yet noted at its tip; `noted` keeps what was.
pub fn conflict_note(
    repo: &str,
    noted: &mut BTreeMap<String, (String, String)>,
    conflicts: &[(String, String)],
    details: &BTreeMap<String, cut::MergeConflict>,
    below: &[(String, String)],
) -> Option<Leg> {
    let left: Vec<cut::LeftOut> = conflicts
        .iter()
        .map(|(id, tip)| {
            let mut conflict = details.get(id).cloned().unwrap_or_default();
            conflict.tip.clone_from(tip);
            let stacked = conflict
                .ahead
                .iter()
                .any(|a| below.iter().any(|(id, _)| id == a));
            cut::LeftOut {
                id: id.clone(),
                tip: tip.clone(),
                cause: cut::Cause::Conflicted { conflict, stacked },
            }
        })
        .filter(|l| noted.get(&l.id) != Some(&(l.key(), l.tip.clone())))
        .collect();
    if left.is_empty() {
        return None;
    }
    for l in &left {
        noted.insert(l.id.clone(), (l.key(), l.tip.clone()));
    }
    let why = serde_json::to_string(&left).unwrap_or_default();
    Some(Leg {
        key: format!("{repo}:conflict-left-out:{}", digest(&why)),
        why,
        append: true,
        ..Leg::on(repo)
    })
}

/// Forgets the notes a failed leg was to leave, so a later cut tries them again.
pub fn forget_notes(noted: &mut BTreeMap<String, (String, String)>, why: &str) {
    let left: Vec<cut::LeftOut> = serde_json::from_str(why).unwrap_or_default();
    for l in left {
        noted.remove(&l.id);
    }
}

pub fn assemble_failed_why(err: &str, n: u32) -> String {
    format!("assemble failed {n} time(s) running, so no round is cut: {err}")
}

/// Why the round `key` is not cut again: its last assemble merged nothing new.
pub fn held_key_why(key: &str) -> String {
    format!("the round it would cut ({key}) is held: its last assemble merged nothing new")
}

pub fn pause_reason(text: &str) -> &str {
    match text.trim() {
        t if t.is_empty() || t.starts_with("red:") => "a red round",
        t => t,
    }
}

/// The `alarm/<reference>` of `repo`'s round hold.
pub fn pause_reference(repo: &str) -> String {
    format!("round-pause:{repo}")
}

pub fn pause_title(
    policy: &Policy,
    name: &str,
    repo: &Repo,
    stopped: bool,
    round: Option<&str>,
    lifts: u32,
) -> String {
    let reason = if stopped {
        repo.stop_why.as_deref().unwrap_or("no reason recorded")
    } else {
        pause_reason(repo.paused.as_deref().unwrap_or_default())
    };
    let evidence = repo
        .pause_evidence
        .as_deref()
        .map(|e| format!(" — {e}"))
        .unwrap_or_default();
    let round = round.map_or_else(|| "no round recorded".to_string(), |r| format!("round {r}"));
    let own_lift = !stopped && lifts < pace::PAUSE_LIFTS_MAX;
    let ends = if own_lift {
        format!("lifts itself once at +{}s", policy.pause_lift_s)
    } else {
        "lifts only by hand".to_string()
    };
    let command = if stopped {
        format!("queue round start {name} --by <owner> --reason <why>")
    } else {
        format!("batcher pause-lift --repo {name} --by concierge --reason \"<why>\"")
    };
    pace::one_line(&format!("ROUND PAUSE {name}: {reason}{evidence}, {round}, {} certified waiting — {ends}; lift: {command}", repo.pool.len()))
}

/// Why a held repo cuts nothing, with how the hold lifts.
pub fn hold_why(h: &pace::Hold, repo: &str, r: &Repo) -> String {
    match h {
        pace::Hold::Stopped => format!("the rounds lane is stopped ({}) — a landing does not lift it; lift with: queue round start {repo} --by <owner> --reason <why>", r.stop_why.as_deref().unwrap_or("no reason recorded")),
        pace::Hold::CutHeld => format!("cut held by {} — no cut until it lifts or its holder ends", r.cut_hold.as_deref().unwrap_or("an unnamed holder")),
        pace::Hold::Paused => format!(
            "paused by a red round ({}) — the next landing on {repo} lifts it, or batcher pause-lift --repo {repo} --by concierge --reason \"<why>\"",
            r.paused.as_deref().unwrap_or("").trim()
        ),
    }
}

/// The log lines a pass owes when it moved from `old` to `new`: each repo whose named skip
/// reason changed says so once, and once more when it clears.
pub fn notes(old: &Carry, new: &Carry) -> Vec<String> {
    let names: std::collections::BTreeSet<&String> =
        old.repos.keys().chain(new.repos.keys()).collect();
    names
        .into_iter()
        .filter_map(|name| {
            let dropped = new.repos.get(name).and_then(|rc| rc.reconciled.as_ref());
            if dropped.is_some() && dropped != old.repos.get(name).and_then(|rc| rc.reconciled.as_ref()) {
                return dropped.map(|b| format!("{NAME} {name}: batch {b} is LANDED or ABANDONED in the lifecycle — its carried round was dropped"));
            }
            let was = old.repos.get(name).and_then(|rc| rc.skip_why.as_ref());
            let now = new.repos.get(name).and_then(|rc| rc.skip_why.as_ref());
            match (was, now) {
                (a, Some(b)) if a != Some(b) => Some(format!("{NAME} {name}: no cut — {b}")),
                (Some(_), None) => Some(format!("{NAME} {name}: the hold is gone — cutting again")),
                _ => None,
            }
        })
        .collect()
}

/// How many recent held round keys the carry keeps.
pub const HELD_KEYS: usize = 8;

pub fn hold_key(rc: &mut RepoCarry, key: &str) {
    if !rc.held_keys.iter().any(|k| k == key) {
        rc.held_keys.push(key.to_string());
    }
    let over = rc.held_keys.len().saturating_sub(HELD_KEYS);
    rc.held_keys.drain(..over);
}

/// One repo's machine, advanced by one event.
pub struct Machine<'a> {
    pub repo: &'a str,
    pub rc: RepoCarry,
    pub acts: Vec<Act>,
    pub now_ms: u64,
    /// A round of the repo below this one is still open.
    pub below: bool,
}

/// The states whose next move comes from the queue's lifecycle or a leg, so a restart can lose
/// it: a batch the lifecycle has settled leaves nothing to wait for. Promoting is not among them,
/// because a staged landing settles its batch on the way in.
pub fn lifecycle_driven(state: State) -> bool {
    matches!(
        state,
        State::Corpus
            | State::Attributing
            | State::Mending
            | State::Certifying
            | State::Certified
            | State::Landing
    )
}

/// The states in which a round may be stacked on: it is still being certified, or certified and
/// waiting to land (`queue round open` refuses any other).
pub fn stackable(state: State) -> bool {
    matches!(
        state,
        State::Corpus | State::Attributing | State::Mending | State::Certifying | State::Certified
    )
}

/// How long past its last leg's start a stacked round may be missing from the queue's open list
/// before it is judged voided: a snapshot may predate its open.
pub const VOID_GRACE_MS: u64 = 2 * CADENCE_MS;

impl Machine<'_> {
    pub fn go(&mut self, on: Trigger) -> bool {
        match step(self.rc.state, on) {
            Ok(to) => {
                self.rc.state = to;
                if matches!(
                    on,
                    Trigger::CertifyGreen
                        | Trigger::CertifyHeld
                        | Trigger::HeadGreen
                        | Trigger::HeadGreenHeld
                        | Trigger::OpenRoundGreen
                ) {
                    self.lift_green();
                    self.prove();
                }
                true
            }
            Err(_) => false,
        }
    }

    pub fn leg(&self) -> Leg {
        Leg {
            batch: self.rc.batch.clone().unwrap_or_default(),
            members: self.rc.members.clone(),
            wt: self.rc.wt.clone(),
            base: self.rc.base.clone(),
            round_key: self.rc.round_key.clone().unwrap_or_default(),
            recut: self.rc.recut.as_ref().map(recut_said).unwrap_or_default(),
            ..Leg::on(self.repo)
        }
    }

    /// Start a unit leg: `what` names it, and its key is the carried leg from here on.
    pub fn start(&mut self, effect: &str, what: &str) {
        let round = self
            .rc
            .batch
            .clone()
            .or_else(|| self.rc.round_key.clone())
            .unwrap_or_default();
        let unit = unit_key(self.repo, &round, what, self.rc.run.max(1));
        self.rc.leg = Some(unit.clone());
        self.rc.leg_at_ms = self.now_ms;
        self.rc.leg_restarts = 0;
        self.rc.leg_missing = 0;
        if effect != CERTIFY {
            self.rc.certify_head.clear();
        }
        let head = if self.rc.certify_head.is_empty() {
            self.rc.head.clone()
        } else {
            self.rc.certify_head.clone()
        };
        self.rc.leg_head = head.clone();
        let leg = Leg {
            key: unit.clone(),
            unit,
            head: if effect == CERTIFY {
                self.rc.certify_head.clone()
            } else {
                String::new()
            },
            ..self.leg()
        };
        self.acts.push(leg.act(effect));
    }

    pub fn corpus(&mut self, run: u32) {
        self.rc.run = run;
        self.start(CORPUS, "corpus");
    }

    /// The attribution leg: `batcher attribute` (`drive::attribute_round`) on the red round, a
    /// corpus leg marked [`ATTRIBUTE`] so it runs under the same effect, captured.
    pub fn attribute(&mut self) {
        self.attribute_after(String::new());
    }

    /// [`Self::attribute`] of the corpus pass whose results are at `after_pass`, when named.
    pub fn attribute_after(&mut self, after_pass: String) {
        self.rc.run += 1;
        self.start(CORPUS, "attribute");
        if let Some(a) = self.acts.last_mut() {
            let mut leg: Leg = serde_json::from_str(&a.input).unwrap_or_default();
            leg.why = ATTRIBUTE.into();
            leg.after_pass = after_pass;
            a.input = serde_json::to_string(&leg).unwrap_or_default();
        }
    }

    /// The attribution of the certify pass just ended red: it reads that pass's kept results.
    pub fn attribute_after_certify(&mut self) {
        self.attribute_after(String::new());
        if let Some(a) = self.acts.last_mut() {
            let mut leg: Leg = serde_json::from_str(&a.input).unwrap_or_default();
            leg.after_certify = true;
            a.input = serde_json::to_string(&leg).unwrap_or_default();
        }
    }

    pub fn certify(&mut self) {
        if self.eject_recorded_gate_reds() {
            return;
        }
        self.start(CERTIFY, "certify");
    }

    /// Certify refuses a round whose last pass is still finishing: it starts once none is running.
    pub fn hold_certify(&mut self) {
        self.rc.certify_held = true;
        self.rc.leg = None;
        self.rc.leg_at_ms = self.now_ms;
    }

    pub fn hold_eject(&mut self, eject: cut::HeldEject) {
        self.rc.eject_held = Some(EjectHold {
            eject,
            issued: false,
        });
        self.rc.leg = None;
        self.rc.leg_at_ms = self.now_ms;
    }

    pub fn release_eject(&mut self, policy: &Policy, repo: &Repo) {
        if self.rc.eject_held.as_ref().is_none_or(|h| h.issued) {
            return;
        }
        if self.pass_running(policy, repo) {
            return;
        }
        let Some(hold) = self.rc.eject_held.as_mut() else {
            return;
        };
        hold.issued = true;
        let eject = hold.eject.clone();
        let tip = self
            .rc
            .members
            .iter()
            .find(|(id, _)| *id == eject.id)
            .map(|(_, t)| t.clone())
            .unwrap_or_default();
        let key = format!(
            "{}:{}:{}:eject-held:{}",
            self.repo,
            self.rc.batch.clone().unwrap_or_default(),
            eject.id,
            self.now_ms
        );
        self.acts.push(
            Leg {
                bead: eject.id.clone(),
                head: tip,
                key,
                held: Some(eject),
                ..self.leg()
            }
            .act(EJECT),
        );
    }

    /// The held eject went through: the survivors are certified, as after an ordinary eject.
    pub fn eject_released(&mut self) {
        let Some(hold) = self.rc.eject_held.take() else {
            return;
        };
        self.rc.members.retain(|(id, _)| *id != hold.eject.id);
        if self.rc.members.is_empty() {
            self.go(Trigger::RerunBlocked);
            self.emptied("the held eject left the round with no member — nothing is left to land");
            return;
        }
        self.rc.round_key = Some(core::round_key(&self.rc.members));
        self.go(Trigger::RerunCertifying);
        self.hold_certify();
    }

    /// A pass scope of the round is alive and the wait for it is within the wall.
    pub fn pass_running(&self, policy: &Policy, repo: &Repo) -> bool {
        let alive = self
            .rc
            .batch
            .as_ref()
            .is_some_and(|b| repo.scoped_batches.as_ref().is_some_and(|s| s.contains(b)));
        alive && self.now_ms.saturating_sub(self.rc.leg_at_ms) <= policy.wall_ms
    }

    pub fn release_certify(&mut self, policy: &Policy, repo: &Repo) {
        if self.pass_running(policy, repo) {
            return;
        }
        self.rc.certify_held = false;
        self.certify();
    }

    pub fn abandon_naming(&mut self, why: &str, reds: Vec<String>) {
        self.abandon_ejecting(why, reds, None);
    }

    pub fn abandon_ejecting(&mut self, why: &str, reds: Vec<String>, ejected: Option<usize>) {
        if self.rc.batch.is_some() {
            let leg = Leg {
                why: why.to_string(),
                reds,
                ejected,
                key: format!(
                    "{}:{}",
                    self.repo,
                    self.rc.batch.clone().unwrap_or_default()
                ),
                ..self.leg()
            };
            self.acts.push(leg.act(ABANDON));
        }
    }

    /// The abandon under a cause the queue charges no member for.
    pub fn abandon_uncharged(&mut self, cause: &str, why: &str) {
        if let Some(batch) = self.rc.batch.clone() {
            let leg = Leg {
                why: why.to_string(),
                bead: cause.into(),
                key: format!("{}:{batch}", self.repo),
                ..self.leg()
            };
            self.acts.push(leg.act(ABANDON));
        }
    }

    /// `pace::advance`, except that a batch which already advanced `infra` does not advance it again.
    pub fn advance_once(
        &self,
        st: &pace::State,
        outcome: &pace::Outcome,
        batch: &str,
    ) -> (pace::State, pace::Effects, String) {
        let carried = self.rc.pace.infra_batch.clone();
        if matches!(outcome, pace::Outcome::Infra) {
            if !batch.is_empty() && batch == carried {
                return (st.clone(), pace::Effects::default(), carried);
            }
            let (next, fx) = pace::advance(st, outcome);
            return (next, fx, batch.to_string());
        }
        let (next, fx) = pace::advance(st, outcome);
        (next, fx, carried)
    }

    /// The hold an advance of `round` asks for.
    pub fn push_effects(&mut self, fx: &pace::Effects, detail: &str, round: &str) {
        if fx.pause || fx.stop {
            self.rc.pause_cause = (!round.is_empty()).then(|| PauseCause {
                round: round.to_string(),
                why: detail.to_string(),
            });
            let leg = Leg {
                why: detail.to_string(),
                key: format!("{}:rounds", self.repo),
                bead: if fx.stop {
                    "stop".into()
                } else {
                    "pause".into()
                },
                ..Leg::on(self.repo)
            };
            self.acts.push(leg.act(PAUSE));
        }
    }

    /// `Done`: the pace advances on the round's outcome, its pause is written, and the
    /// machine is Idle with the round forgotten.
    pub fn finish(&mut self, outcome: pace::Outcome, detail: &str) {
        let led;
        let detail = if self.rc.pass_red.is_empty() || detail.is_empty() {
            detail
        } else {
            led = format!("certify red in {}; {detail}", self.rc.pass_red);
            &led
        };
        let batch = self.rc.batch.clone().unwrap_or_default();
        let (st, fx, infra_batch) = self.advance_once(&self.rc.pace.core(), &outcome, &batch);
        self.rc.pace = Pace {
            infra_batch,
            ..Pace::of(&st, &self.rc.pace)
        };
        if fx.pause {
            let on = if self.rc.landing_base.is_empty() {
                &self.rc.base
            } else {
                &self.rc.landing_base
            };
            self.rc.paused_on = Some(on.clone()).filter(|b| !b.is_empty());
        }
        self.push_effects(&fx, detail, &batch);
        self.go(Trigger::Advanced);
        self.forget_round();
    }

    /// Keeps the identity of the round now ending unjudged, so it is not cut again, and returns
    /// `why` with the solo trial each of its members now owes.
    pub fn record_unjudged(&mut self, why: &str) -> String {
        let Some(batch) = self.rc.batch.clone() else {
            return why.to_string();
        };
        let told = format!("{why}; {}", self.owe_solo());
        let why = match self.rc.pass_red.as_str() {
            "" => why.to_string(),
            red => format!("certify red in {red}; {why}"),
        };
        let (base, members) = (self.rc.base.clone(), core::round_key(&self.rc.members));
        let id = identity(&base, &members);
        match self.rc.unjudged.iter_mut().find(|u| u.identity() == id) {
            Some(u) => {
                u.rounds.push(batch);
                u.why = why;
            }
            None => self.rc.unjudged.push(Unjudged {
                base,
                members,
                rounds: vec![batch],
                why,
                ..Unjudged::default()
            }),
        }
        told
    }

    /// Whether the round of `members` on `base` is one that ended unjudged and no override
    /// allows: then the refusal is recorded and said. `selection` is the identity the cut chose,
    /// remembered when it only assembles down to the refused one.
    pub fn refuses_unjudged(
        &mut self,
        base: &str,
        members: &str,
        selection: Option<&str>,
        recuts: &[pace::Recut],
    ) -> bool {
        let id = identity(base, members);
        let Some(u) = self
            .rc
            .unjudged
            .iter_mut()
            .find(|u| u.identity() == id || u.selections.contains(&id))
        else {
            return false;
        };
        if let Some(r) = u.allowed(recuts) {
            self.rc.recut = Some(r.clone());
            return false;
        }
        if self
            .rc
            .recut
            .as_ref()
            .is_some_and(|r| r.batch == u.latest())
        {
            return false;
        }
        if let Some(s) = selection.filter(|s| *s != id) {
            if !u.selections.iter().any(|have| have == s) {
                u.selections.push(s.to_string());
            }
        }
        let u = u.clone();
        self.rc.skip_why = Some(format!(
            "the round it would cut (identity {}) ended unjudged in {} — {}",
            u.identity(),
            u.rounds.join(", "),
            u.exit(self.repo)
        ));
        self.rc.unjudged_refused = Some(u.identity());
        true
    }

    /// A round is cut: any standing refusal is over, and an override it used is spent.
    pub fn cut_made(&mut self) {
        self.rc.unjudged_refused = None;
        let Some(r) = self.rc.recut.take() else {
            return;
        };
        self.spend_recut(&r);
        eprintln!(
            "{NAME} {}: round {} is cut again from {} — {}",
            self.repo,
            self.rc.batch.as_deref().unwrap_or_default(),
            r.batch,
            recut_said(&r)
        );
        if let Some(u) = self.rc.unjudged.iter_mut().find(|u| u.latest() == r.batch) {
            u.spent = Some(r);
        }
    }

    /// A landing moves the repo on: every recorded identity is history.
    pub fn landed(&mut self) {
        self.unprove();
        self.rc.unjudged.clear();
        self.rc.unjudged_refused = None;
    }

    /// Raises the standing refusal once per identity and round, and clears it once a round is
    /// cut, the repo lands or an override is given.
    pub fn announce_unjudged(&mut self, repo: &Repo) {
        let refused = self
            .rc
            .unjudged_refused
            .as_deref()
            .and_then(|id| self.rc.unjudged.iter().find(|u| u.identity() == id));
        let given = refused.and_then(|u| u.allowed(&repo.recuts)).cloned();
        let standing = self.rc.unjudged_alarm.clone();
        let Some(u) = refused.filter(|_| given.is_none()) else {
            let busy = repo
                .in_flight
                .as_ref()
                .is_some_and(|f| f.iter().any(|e| e == PAUSE_CLEAR || e == PAUSE_ALARM));
            if let Some(alarm) = standing.filter(|_| !busy) {
                self.acts.push(
                    Leg {
                        key: format!("{}:unjudged-clear:{}", self.repo, self.now_ms),
                        bead: unjudged_reference(self.repo),
                        why: alarm.key,
                        recut: given.as_ref().map(recut_said).unwrap_or_default(),
                        ..Leg::on(self.repo)
                    }
                    .act(PAUSE_CLEAR),
                );
            }
            return;
        };
        let stamp = format!("{}@{}", u.identity(), u.latest());
        if standing
            .as_ref()
            .is_some_and(|a| a.stamp == stamp && !a.undelivered)
        {
            return;
        }
        let why = pace::one_line(&format!(
            "ROUND UNJUDGED {}: identity {} (base {}, members {}) ended unjudged in {}: {} — it is not cut again; {}",
            self.repo,
            u.identity(),
            u.base,
            u.members,
            u.rounds.join(", "),
            u.why,
            u.exit(self.repo)
        ));
        let key = format!("{}:unjudged-alarm:{}", self.repo, self.now_ms);
        self.acts.push(
            Leg {
                key: key.clone(),
                bead: unjudged_reference(self.repo),
                why,
                replaces: standing.is_some(),
                ..Leg::on(self.repo)
            }
            .act(PAUSE_ALARM),
        );
        self.rc.unjudged_alarm = Some(UnjudgedAlarm {
            stamp,
            key,
            undelivered: false,
        });
    }

    /// A round whose last member was ejected is closed in the store: it ends Quiet, with nothing to abandon or attribute.
    pub fn end_emptied_round(&mut self, why: &str) -> bool {
        if !self.rc.members.is_empty()
            || !matches!(
                self.rc.state,
                State::Corpus | State::Attributing | State::Certifying
            )
        {
            return false;
        }
        eprintln!(
            "{NAME} {}: round {:?} ended: its last member was ejected ({why})",
            self.repo, self.rc.batch
        );
        self.go(Trigger::RoundEmptied);
        self.finish(pace::Outcome::Quiet, "");
        true
    }

    /// The round is over: what the repo shares stays, the round and the skip reason go.
    pub fn forget_round(&mut self) {
        let rc = std::mem::take(&mut self.rc);
        self.rc = RepoCarry {
            pace: rc.pace,
            base_moved: rc.base_moved,
            release_refused: rc.release_refused,
            land_attempts: rc.land_attempts,
            owed_abandons: rc.owed_abandons,
            conflict_streaks: rc.conflict_streaks,
            conflict_noted: rc.conflict_noted,
            held_keys: rc.held_keys,
            paused_on: rc.paused_on,
            pause_cause: rc.pause_cause,
            pause_alarm: rc.pause_alarm,
            no_outcome: rc.no_outcome,
            refused: rc.refused,
            images: rc.images,
            adopted: rc.adopted,
            unjudged: rc.unjudged,
            unjudged_refused: rc.unjudged_refused,
            unjudged_alarm: rc.unjudged_alarm,
            owing: rc.owing,
            proven: rc.proven,
            recut_done: rc.recut_done,
            owing_turn: rc.owing_turn,
            ..RepoCarry::default()
        };
    }

    /// A round whose every member was ejected holds no red: it is abandoned and the pace is not told.
    pub fn emptied(&mut self, why: &str) {
        self.abandon_naming(why, Vec::new());
        self.finish(pace::Outcome::Quiet, "");
    }

    pub fn red(&mut self, why: &str) {
        self.red_naming(why, Vec::new());
    }

    /// A round red because an eject did not go through. `said` leads the reason as it came: only
    /// its sender knows whether the queue refused it or it was never issued.
    pub fn eject_failed(&mut self, said: &str, reds: Vec<String>) {
        let mut why = said.to_string();
        let pass_red = std::mem::take(&mut self.rc.pass_red);
        if !pass_red.is_empty() {
            why = format!("{why}; certify red in {pass_red}");
        }
        self.red_naming(&why, reds);
    }

    /// A landing is publishable now: wake publish rather than leave it to its cadence.
    pub fn wake_publish(&mut self) {
        let input = serde_json::json!({ "repo": self.repo, "mode": "queue.local" }).to_string();
        let key = format!("{}/landed/{}", self.repo, self.now_ms);
        self.acts
            .push(Act::new(task_names::PUBLISH_WANTED, key).with_input(input));
    }

    pub fn red_naming(&mut self, why: &str, reds: Vec<String>) {
        self.abandon_naming(why, reds);
        self.finish(pace::Outcome::Red, why);
    }

    /// A tick's observe, for the states that read the world. A leg's end arrives as its own
    /// `unit.ran` (`on_ran`); a leg past its wall and grace with none is judged lost here.
    pub fn observe(&mut self, policy: &Policy, repo: &Repo) {
        if self.settled(repo) {
            let batch = self.rc.batch.clone();
            if batch.as_ref().is_some_and(|b| repo.landed.contains(b)) {
                let batch = batch.clone().unwrap_or_default();
                self.acts.push(
                    Leg {
                        key: format!("supersede:{batch}"),
                        batch: batch.clone(),
                        members: self.rc.members.clone(),
                        ..Leg::on(self.repo)
                    }
                    .act(SUPERSEDE_REDS),
                );
                self.wake_publish();
                self.landed();
            }
            self.forget_round();
            self.rc.reconciled = batch;
            return;
        }
        if self.voided(repo) || self.outcome_lost() || self.assemble_unsent(repo) {
            eprintln!("{NAME} {}: forgetting its {:?} round (batch {:?}): voided, outcome never came back, or assemble never sent", self.repo, self.rc.state, self.rc.batch);
            self.forget_round();
            return;
        }
        if self.deferred_round_changed(repo) {
            self.forget_round();
            return;
        }
        self.note_waiting();
        if self.attribution_lost_member(repo) || self.superseded_by_green_head(repo) {
            return;
        }
        if self.rc.eject_held.is_some() {
            self.release_eject(policy, repo);
            return;
        }
        if let Some(leg) = self.rc.eject_gate_red.clone() {
            if self.unsent(repo, EJECT_GATE_RED) {
                self.acts.push(leg.act(EJECT_GATE_RED));
            }
            return;
        }
        let passing = matches!(
            self.rc.state,
            State::Corpus | State::Attributing | State::Certifying
        ) && !self.rc.certify_held;
        self.record_gate_reds(repo);
        if passing && self.pass_ended_without_verdict(repo) {
            return;
        }
        match self.rc.state {
            State::Certifying if self.rc.certify_held => self.release_certify(policy, repo),
            State::Corpus | State::Attributing | State::Certifying
                if self.now_ms.saturating_sub(self.rc.leg_at_ms)
                    > leg_deadline_ms(
                        policy,
                        self.rc.state == State::Attributing,
                        self.rc.members.len(),
                    )
                    && !self.certify_listed(repo) =>
            {
                self.leg_ended(Exit::Unknown)
            }
            State::Corpus | State::Attributing | State::Certifying => self.watch_leg(repo),
            State::Opened if self.rc.batch.is_none() => {
                self.adopt_opened(repo);
                if self.rc.batch.is_none() && self.unsent(repo, ROUND_OPEN) {
                    let key = core::round_key(&self.rc.members);
                    self.acts.push(
                        Leg {
                            key: format!("{}:{}", self.repo, digest(&key)),
                            ..self.leg()
                        }
                        .act(ROUND_OPEN),
                    );
                }
            }
            // A restart keeps no request in flight; the store, not the lost outcome, says how far the land got.
            State::Landing if self.unsent(repo, LAND) => self.land_now(),
            State::Certified if !self.below => {
                self.go(Trigger::LowerEnded);
                self.land_now();
            }
            _ => {}
        }
    }

    /// The gate reds the queue's open round records against this round's members. A running pass
    /// is never stopped for one: they are read where a pass ends, or before the next one starts.
    pub fn record_gate_reds(&mut self, repo: &Repo) {
        let Some(open) = self
            .rc
            .batch
            .as_deref()
            .and_then(|b| repo.open_rounds().find(|r| r.id == b))
        else {
            return;
        };
        self.rc.gate_red = open
            .gate_red
            .iter()
            .filter(|(_, _, mark)| cut::mark_bars_tip(mark))
            .cloned()
            .collect();
        self.rc.red_record = open.red_record.clone();
    }

    /// Ejects, ahead of any attribution and before another pass starts, each member whose own gate
    /// went red at the tip the round holds, carrying the gate's lines. True when it asked.
    pub fn eject_recorded_gate_reds(&mut self) -> bool {
        let Some(batch) = self.rc.batch.clone() else {
            return false;
        };
        let mut seen = std::collections::BTreeSet::new();
        let red: Vec<&(String, String, String)> = self
            .rc
            .gate_red
            .iter()
            .filter(|(id, tip, _)| {
                self.rc.members.iter().any(|(m, t)| m == id && t == tip) && seen.insert(id.as_str())
            })
            .collect();
        if red.is_empty() {
            return false;
        }
        let ids: Vec<String> = red.iter().map(|(id, ..)| id.clone()).collect();
        let marks: Vec<String> = red.iter().map(|(.., mark)| mark.clone()).collect();
        let why = red
            .iter()
            .map(|(id, tip, mark)| format!("{id}: its own gate went red at {tip} ({mark})"))
            .collect::<Vec<_>>()
            .join("; ");
        let key = format!(
            "{}:{batch}:eject-gate-red:{}:{}",
            self.repo,
            ids.join(","),
            self.rc.head
        );
        let leg = Leg {
            bead: ids.join(","),
            why,
            reds: marks,
            key,
            ..self.leg()
        };
        self.acts.push(leg.act(EJECT_GATE_RED));
        self.rc.eject_gate_red = Some(leg);
        self.rc.leg = None;
        self.rc.gate_red.clear();
        true
    }

    /// A pass the queue started that is no leg of this task and reports to nobody: with
    /// no leg, no certify lock held and no verdict, the round is ended as a fault and its members re-cut.
    pub fn pass_ended_without_verdict(&mut self, repo: &Repo) -> bool {
        let Some(open) = self
            .rc
            .batch
            .as_deref()
            .and_then(|b| repo.open_rounds().find(|r| r.id == b))
        else {
            return false;
        };
        if self.rc.leg.is_some()
            || open.driven
            || open.phase == "green"
            || self.now_ms.saturating_sub(self.rc.leg_at_ms) < LEG_START_GRACE_MS
        {
            return false;
        }
        if open.red {
            self.recorded_red(open);
            return true;
        }
        let why = if self.rc.moved_from.is_empty() || self.rc.discarded_head != open.head {
            format!("round head {}: no pass is running and none will report (the pass the queue started ended without a verdict)", open.head)
        } else {
            format!("round head {}: the pass for {} was discarded when the head moved (eject of {}) and no pass for {} reported", open.head, self.rc.moved_from, self.rc.moved_ejected.join(" "), open.head)
        };
        self.go(Trigger::LegLost);
        self.abandon_naming(&why, Vec::new());
        if let Some(a) = self.acts.last_mut() {
            let mut leg: Leg = serde_json::from_str(&a.input).unwrap_or_default();
            leg.bead = NO_DRIVER.into();
            a.input = serde_json::to_string(&leg).unwrap_or_default();
        }
        self.finish(pace::Outcome::Infra, &why);
        true
    }

    /// The queue recorded the pass red: that is its verdict. The red suites' owners are attributed
    /// once per head; a head that is red and leg-less again ends the round red.
    pub fn recorded_red(&mut self, open: &Round) {
        self.unprove();
        let suites = if open.red_suites.is_empty() {
            vec!["a recorded red".to_string()]
        } else {
            open.red_suites.clone()
        };
        if self.rc.red_attributed_head == open.head {
            let why = format!(
                "round head {}: the pass is red ({}) and its attribution left the same head red",
                open.head,
                suites.join(", ")
            );
            self.go(Trigger::PassRedRecorded);
            self.red_naming(&why, suites);
            return;
        }
        self.rc.red_attributed_head = open.head.clone();
        self.go(Trigger::PassRedRecorded);
        self.attribute_after(kept_results_file(&open.id));
        if let Some(a) = self.acts.last_mut() {
            let mut leg: Leg = serde_json::from_str(&a.input).unwrap_or_default();
            leg.reds = suites;
            a.input = serde_json::to_string(&leg).unwrap_or_default();
        }
    }

    /// The live leg certifies the tree the attribution rebuilt and the store still names the head
    /// the round had before it (`current`), or the rebuilt one.
    pub fn certifying_rebuilt_head(&self, before: &str, current: &str) -> bool {
        !self.rc.certify_head.is_empty()
            && self.rc.leg_head == self.rc.certify_head
            && current == before
    }

    /// Follows the round's head. A leg started for an earlier head is orphaned: its result is
    /// never applied (`on_ran_with`), and the pass that replaced it decides the round. A green pass
    /// on the current head lands the round. True when the round was moved to land.
    pub fn superseded_by_green_head(&mut self, repo: &Repo) -> bool {
        let Some(open) = self
            .rc
            .batch
            .as_deref()
            .and_then(|b| repo.open_rounds().find(|r| r.id == b))
        else {
            return false;
        };
        if open.head.is_empty()
            || !matches!(
                self.rc.state,
                State::Corpus | State::Attributing | State::Certifying
            )
        {
            return false;
        }
        let seen = std::mem::replace(&mut self.rc.head, open.head.clone());
        if self.rc.leg_head.is_empty() {
            self.rc.leg_head = open.head.clone();
        }
        if self.rc.leg_head == open.head && open.phase == "green" {
            self.stop_carried_leg();
            return self.land_or_certify_again(open);
        }
        if self.rc.leg_head == open.head || self.certifying_rebuilt_head(&seen, &open.head) {
            return false;
        }
        if self.rc.state == State::Attributing && self.ejected_only_by_batcher(open) {
            self.rc.leg_head = open.head.clone();
            self.rc.certify_head = open.head.clone();
            return false;
        }
        let mut recertify = false;
        if self.rc.discarded_head != open.head {
            recertify = open.phase != "green"
                && self.rc.certify_head.is_empty()
                && matches!(self.rc.state, State::Corpus | State::Certifying);
            self.rc.certify_head.clear();
            eprintln!("{NAME} {}: round head moved {} -> {}: the step started for the old head is discarded", self.repo, self.rc.leg_head, open.head);
            self.rc.moved_from.clear();
            self.rc.moved_ejected.clear();
            if recertify {
                self.stop_carried_leg();
                self.rc.moved_from = self.rc.leg_head.clone();
                self.rc.moved_ejected = open.ejected.clone();
            }
            self.rc.leg = None;
            self.rc.discarded_head = open.head.clone();
            self.rc.leg_at_ms = self.now_ms;
        }
        if recertify {
            self.rc.state = State::Certifying;
            self.rc.run += 1;
            self.hold_certify();
            return false;
        }
        if open.phase != "green" {
            return false;
        }
        self.land_or_certify_again(open)
    }

    /// Lands a green round whose evidence stands; one whose pass no longer stands under the
    /// registered round checks is certified again.
    pub fn land_or_certify_again(&mut self, open: &Round) -> bool {
        let Some(why) = &open.evidence_stale else {
            return self.land_green();
        };
        eprintln!(
            "{NAME} {}: green round {} is not certified under the round checks in force ({why}) — certifying it again",
            self.repo, open.id
        );
        self.rc.certify_head.clear();
        self.go(Trigger::RerunCertifying);
        self.hold_certify();
        true
    }

    /// True when a carried member is gone from the record and the batcher's own eject is the last word on every one that is.
    pub fn ejected_only_by_batcher(&self, open: &Round) -> bool {
        lost_only_to_batcher(&self.rc.members, open)
    }

    /// Another actor (not the batcher's own attribution) ejected a member the attribution leg carries: the leg is stopped and the
    /// record's survivors are certified at the record's head. Once per eject: the state leaves
    /// Attributing.
    pub fn attribution_lost_member(&mut self, repo: &Repo) -> bool {
        if self.rc.state != State::Attributing || self.rc.certify_held {
            return false;
        }
        let Some(open) = self
            .rc
            .batch
            .as_deref()
            .and_then(|b| repo.open_rounds().find(|r| r.id == b))
        else {
            return false;
        };
        if open.head.is_empty() || open.phase == "green" || open.tips.len() != open.members.len() {
            return false;
        }
        let survivors: Vec<(String, String)> = open
            .members
            .iter()
            .enumerate()
            .filter(|(_, id)| self.rc.members.iter().any(|(m, _)| m == *id))
            .map(|(i, id)| (id.clone(), open.tips[i].clone()))
            .collect();
        if survivors.is_empty() || survivors.len() == self.rc.members.len() {
            return false;
        }
        if self.ejected_only_by_batcher(open) {
            return false;
        }
        self.stop_carried_leg();
        self.rc.members = survivors;
        self.rc.round_key = Some(core::round_key(&self.rc.members));
        self.rc.head = open.head.clone();
        self.rc.certify_head.clear();
        self.go(Trigger::RerunCertifying);
        self.hold_certify();
        true
    }

    pub fn land_green(&mut self) -> bool {
        self.go(if self.below {
            Trigger::HeadGreenHeld
        } else {
            Trigger::HeadGreen
        });
        if !self.below {
            self.land_now();
        }
        true
    }

    pub fn stop_carried_leg(&mut self) {
        let Some(key) = self.rc.leg.clone() else {
            return;
        };
        self.stop_unit(&key);
        self.acts.push(
            Leg {
                key: format!("{NAME}:stop-scopes:{key}"),
                ..self.leg()
            }
            .act(STOP_SCOPES),
        );
    }

    pub fn stop_unit(&mut self, key: &str) {
        let Ok(handle) = UnitHandle::of(NAME, key) else {
            return;
        };
        self.acts.push(
            Act::new(unit_model::UNIT_STOP, format!("{NAME}:stop:{key}"))
                .with_input(serde_json::to_string(&handle).unwrap_or_default()),
        );
    }

    /// The state waits on `effect`'s outcome and the scheduler holds none in flight for the repo:
    /// the request died with a restart, and no outcome will come.
    pub fn unsent(&self, repo: &Repo, effect: &str) -> bool {
        repo.in_flight
            .as_ref()
            .is_some_and(|f| !f.iter().any(|e| e == effect))
    }

    pub fn assemble_unsent(&self, repo: &Repo) -> bool {
        self.rc.state == State::Assembling && self.unsent(repo, ASSEMBLE)
    }

    pub fn awaits_outcome(&self) -> bool {
        matches!(
            self.rc.state,
            State::Assembling | State::Opened | State::Landing | State::Promoting
        ) && !(self.rc.state == State::Landing && self.rc.land_deferred)
    }

    /// The round waiting to be landed again is no longer the green round that was refused: it is
    /// forgotten, and taken up again as the queue now holds it.
    pub fn deferred_round_changed(&self, repo: &Repo) -> bool {
        if self.rc.state != State::Landing || !self.rc.land_deferred {
            return false;
        }
        repo.open_rounds()
            .find(|r| Some(&r.id) == self.rc.batch.as_ref())
            .is_some_and(|open| {
                open.phase != "green"
                    || open.evidence_stale.is_some()
                    || (!self.rc.head.is_empty()
                        && !open.head.is_empty()
                        && open.head != self.rc.head)
            })
    }

    /// The round has waited past [`OUTCOME_WAIT_MS`] in a state that only an effect's outcome
    /// moves: the outcome was lost, and the round would otherwise hold the repo for good.
    pub fn outcome_lost(&self) -> bool {
        self.awaits_outcome()
            && self.rc.waiting.is_some_and(|w| {
                w.state == self.rc.state && self.now_ms.saturating_sub(w.since_ms) > OUTCOME_WAIT_MS
            })
    }

    pub fn note_waiting(&mut self) {
        let state = self.rc.state;
        self.rc.waiting = match self.rc.waiting {
            _ if !self.awaits_outcome() => None,
            Some(w) if w.state == state => Some(w),
            _ => Some(Waiting {
                state,
                since_ms: self.now_ms,
            }),
        };
    }

    /// `queue round certify` bounds itself, so a listed certify unit is never judged lost on the batcher's leg deadline.
    pub fn certify_listed(&self, repo: &Repo) -> bool {
        self.rc.state == State::Certifying
            && matches!((&repo.live_legs, &self.rc.leg), (Some(live), Some(leg)) if live.contains(leg))
    }

    /// A leg the unit manager does not list for [`LEG_MISSING_OBSERVES`] observes in a row, past
    /// [`LEG_START_GRACE_MS`], never started or died with no `unit.ran`.
    pub fn watch_leg(&mut self, repo: &Repo) {
        let (Some(live), Some(leg)) = (&repo.live_legs, self.rc.leg.clone()) else {
            return;
        };
        if self.now_ms.saturating_sub(self.rc.leg_at_ms) < LEG_START_GRACE_MS || live.contains(&leg)
        {
            self.rc.leg_missing = 0;
            return;
        }
        self.rc.leg_missing += 1;
        if self.rc.leg_missing >= LEG_MISSING_OBSERVES && !self.lost_leg_ran_red(repo) {
            self.leg_unstarted(&format!("its unit {leg} is not running and sent no result"));
        }
    }

    /// The carried leg did not run: it is started once more, and when that fails too the round is
    /// abandoned with the reason and the pace counts an infrastructure fault.
    pub fn leg_unstarted(&mut self, why: &str) {
        let what = match self.rc.state {
            State::Corpus => "corpus",
            State::Attributing => "attribution",
            _ => "certify",
        };
        self.rc.leg_missing = 0;
        if self.rc.leg_restarts < 1 {
            self.go(Trigger::LegRestarted);
            match self.rc.state {
                State::Corpus => self.corpus(self.rc.run + 1),
                State::Attributing => self.attribute(),
                _ => {
                    self.rc.run = self.rc.run.max(1) + 1;
                    self.certify();
                }
            }
            self.rc.leg_restarts = 1;
            return;
        }
        let why = format!("the {what} leg did not run: {why}, and it was started again once");
        self.go(Trigger::LegLost);
        if self.rc.batch.is_some() {
            let leg = Leg {
                why: why.clone(),
                bead: NO_DRIVER.into(),
                key: format!(
                    "{}:{}",
                    self.repo,
                    self.rc.batch.clone().unwrap_or_default()
                ),
                ..self.leg()
            };
            self.acts.push(leg.act(ABANDON));
        }
        self.finish(pace::Outcome::Infra, &why);
    }

    /// A stacked round the queue no longer holds open: the round below it closed without
    /// landing and the queue voided it, members and all. Nothing is abandoned; it is forgotten
    /// and its members are cut again from the pool.
    pub fn voided(&self, repo: &Repo) -> bool {
        let Some(batch) = self.rc.batch.as_deref() else {
            return false;
        };
        self.rc.stacked
            && stackable(self.rc.state)
            && !repo.open_rounds().any(|r| r.id == batch)
            && self.now_ms.saturating_sub(self.rc.leg_at_ms) > VOID_GRACE_MS
    }

    /// A round whose batch the lifecycle has already settled, with no open round of it and no
    /// unit running its leg: nothing is left to drive it. A Landing round is given a grace first,
    /// for the landing's own outcome, which may still stage a promotion.
    pub fn settled(&self, repo: &Repo) -> bool {
        let Some(batch) = self.rc.batch.as_deref() else {
            return false;
        };
        let Some(live) = repo.live_legs.as_ref() else {
            return false;
        };
        let running = self.rc.leg.as_ref().is_some_and(|leg| live.contains(leg));
        let landing_quiet = self.rc.state != State::Landing
            || self.rc.land_deferred
            || self.rc.waiting.is_some_and(|w| {
                w.state == State::Landing && self.now_ms.saturating_sub(w.since_ms) > VOID_GRACE_MS
            });
        lifecycle_driven(self.rc.state)
            && landing_quiet
            && repo.settled.iter().any(|b| b == batch)
            && !repo.open_rounds().any(|r| r.id == batch)
            && !running
    }

    pub fn land_now(&mut self) {
        if self.rc.release_refused.contains(&self.rc.head) {
            self.go(Trigger::LandRefused);
            self.finish(pace::Outcome::LandRefused, "");
            return;
        }
        let batch = self.rc.batch.clone().unwrap_or_default();
        let due = land_due_ms(&self.rc.land_attempts, &batch, &self.rc.head);
        self.rc.land_deferred = self.now_ms < due;
        if self.rc.land_deferred {
            return;
        }
        let key = self.rc.round_key.clone().unwrap_or_default();
        self.acts.push(
            Leg {
                key: format!("round:{key}"),
                ..self.leg()
            }
            .act(LC_CERTIFY),
        );
        self.acts.push(
            Leg {
                key: self.rc.batch.clone().unwrap_or_default(),
                ..self.leg()
            }
            .act(LAND),
        );
    }

    /// The cut: whether this repo may open a further round now, and if so which. `live` are the
    /// rounds of the repo this task already drives, lowest first.
    pub fn cut(&mut self, policy: &Policy, repo: &Repo, live: &[RepoCarry]) {
        if self.adopt_undriven(repo, live) {
            return;
        }
        if live.len() >= policy.max_open {
            return;
        }
        let st = self.rc.pace.core();
        let paused = self.pause_in_force(policy, repo);
        if let Some(h) = pace::hold(paused, repo.stopped, repo.cut_hold.is_some()) {
            self.rc.skip_why = Some(hold_why(&h, self.repo, repo));
            let ours: Vec<&str> = live.iter().filter_map(|r| r.batch.as_deref()).collect();
            let undriven = (h == pace::Hold::Paused
                && !live
                    .iter()
                    .any(|r| matches!(r.state, State::Assembling | State::Opened)))
            .then(|| repo.open_rounds().find(|r| !ours.contains(&r.id.as_str())))
            .flatten();
            match undriven {
                Some(open) => {
                    if self.rc.state == State::Held {
                        self.go(Trigger::Released);
                    }
                    self.foreign(policy, open, repo, &st);
                }
                None => {
                    self.go(Trigger::Stopped);
                }
            }
            return;
        }
        self.rc.skip_why = self
            .rc
            .assemble_failed
            .as_ref()
            .map(|(err, n)| assemble_failed_why(err, *n));
        if self.rc.state == State::Held {
            self.go(Trigger::Released);
        }
        if live
            .iter()
            .any(|r| matches!(r.state, State::Assembling | State::Opened))
        {
            return;
        }
        let ours: Vec<&str> = live.iter().filter_map(|r| r.batch.as_deref()).collect();
        if let Some(open) = repo.open_rounds().find(|r| !ours.contains(&r.id.as_str())) {
            self.foreign(policy, open, repo, &st);
            return;
        }
        if !live.iter().all(|r| stackable(r.state)) || repo.open_rounds().any(|r| r.red) {
            return;
        }
        if !live.is_empty() && repo.base_sha.is_empty() {
            return;
        }
        let onto = match repo.open_rounds().min_by_key(|r| r.age_secs) {
            Some(newest) if newest.head.is_empty() => return,
            Some(newest) => newest.head.clone(),
            None => String::new(),
        };
        let held: Vec<&str> = repo
            .open_rounds()
            .flat_map(|r| r.members.iter().map(String::as_str))
            .chain(
                live.iter()
                    .flat_map(|r| r.members.iter().map(|(id, _)| id.as_str())),
            )
            .collect();
        let below: Vec<(String, String)> = if onto.is_empty() {
            Vec::new()
        } else {
            let ids: BTreeSet<&str> = held.iter().copied().collect();
            ids.into_iter()
                .map(|id| {
                    let tip = repo.branch_tips.get(id).cloned().unwrap_or_default();
                    (id.to_string(), tip)
                })
                .collect()
        };
        let (repo, refused, refused_out) = self.without_refused(repo);
        let repo = Repo {
            pool: repo
                .pool
                .into_iter()
                .filter(|m| !held.contains(&m.id.as_str()))
                .collect(),
            ..repo
        };
        let repo = &repo;
        self.rc.recut = None;
        let base = if onto.is_empty() {
            repo.base_sha.clone()
        } else {
            onto.clone()
        };
        let choice = match self.named_cut(policy.max_members, repo, &base) {
            Named::Decided(choice) => choice,
            Named::Open(repo) => self.choose_cut(policy.max_members, &repo, &base, refused),
        };
        let observed = repo
            .left_out
            .iter()
            .filter(|l| !held.contains(&l.id.as_str()))
            .cloned();
        let left: Vec<cut::LeftOut> = observed.chain(refused_out).chain(choice.left).collect();
        self.acts.extend(
            left_out_note(
                self.repo,
                &mut self.rc.left_noted,
                left,
                &repo.conditions_over,
            )
            .map(|leg| leg.act(NOTE_LEFT_OUT)),
        );
        match choice.picked {
            None => {
                self.go(Trigger::NoTrigger);
            }
            Some((pool, key)) => {
                self.go(Trigger::Cut);
                self.rc.round_key = Some(key.clone());
                self.rc.stacked = !live.is_empty();
                // In merge order (`topo_order`: express, priority, prerequisites first): the
                // assemble effect rebuilds its members from `(id, tip)` alone, so the leg's
                // order is the order they merge in and the order a conflict is decided by.
                let members: Vec<(String, String)> = core::topo_order(&pool)
                    .iter()
                    .map(|m| (m.id.clone(), m.tip.clone()))
                    .collect();
                let versions = repo
                    .pool
                    .iter()
                    .filter(|m| members.iter().any(|(id, _)| id == &m.id))
                    .map(|m| (m.id.clone(), m.version))
                    .collect();
                self.acts.push(
                    Leg {
                        key: format!("{}:{}", self.repo, repo.base_sha),
                        base: repo.base_sha.clone(),
                        ..Leg::on(self.repo)
                    }
                    .act(FETCH),
                );
                self.acts.push(
                    Leg {
                        key: format!("{}:{}", self.repo, digest(&key)),
                        recut: self.rc.recut.as_ref().map(recut_said).unwrap_or_default(),
                        members,
                        versions,
                        round_key: key,
                        base: repo.base_sha.clone(),
                        onto,
                        below,
                        ..Leg::on(self.repo)
                    }
                    .act(ASSEMBLE),
                );
            }
        }
    }

    /// Takes up the first open round of another actor that is ready for its first pass and drives
    /// it as one of this task's own. Not a cut: `max_open` and a pause do not bar it. True when
    /// one was adopted.
    pub fn adopt_undriven(&mut self, repo: &Repo, live: &[RepoCarry]) -> bool {
        self.rc
            .adopted
            .retain(|id| repo.open_rounds().any(|r| &r.id == id));
        self.rc
            .no_outcome
            .retain(|n| repo.open_rounds().any(|r| r.id == n.batch));
        // An unnamed or just-promoted open round may be this task's own, and one being abandoned is over.
        let unsettled = live.iter().any(|r| {
            matches!(
                r.state,
                State::Assembling | State::Opened | State::Promoting
            )
        }) || repo
            .in_flight
            .as_ref()
            .is_some_and(|f| f.iter().any(|e| e == ABANDON));
        if repo.stopped || repo.cut_hold.is_some() || repo.base_sha.is_empty() || unsettled {
            return false;
        }
        // Only the first round not ours: this task can order a landing only behind rounds it carries.
        let Some(open) = repo
            .open_rounds()
            .find(|r| !live.iter().any(|l| l.batch.as_ref() == Some(&r.id)))
        else {
            return false;
        };
        let ready = !open.driven
            && open.phase == "opened"
            && open.age_secs >= UNDRIVEN_GRACE_S
            && unfit_of(open, repo).is_none()
            && tips_known(open)
            && !open.base.is_empty();
        if !ready || self.rc.adopted.contains(&open.id) {
            return false;
        }
        eprintln!(
            "{NAME} {}: adopting open round {}, which has no pass and no driver, and certifying it",
            self.repo, open.id
        );
        if self.rc.state == State::Held {
            self.go(Trigger::Released);
        }
        self.rc.skip_why = None;
        self.adopt(open, &self.rc.pace.core(), repo);
        self.rc.adopted.push(open.id.clone());
        self.rc.stacked = place_of(repo, live, &open.id) > 0;
        self.go(Trigger::OpenRoundOpened);
        self.certify();
        true
    }

    /// An open round this task does not drive: while it stands the repo cuts nothing. Undriven
    /// long enough it is re-driven, then a person is paged.
    pub fn foreign(&mut self, policy: &Policy, open: &Round, repo: &Repo, st: &pace::State) {
        if open.driven {
            self.go(Trigger::OpenRoundDriven);
            if !st.orphan.is_empty() {
                self.rc.pace = Pace::of(
                    &pace::State {
                        orphan: String::new(),
                        orphan_since: 0,
                        ..st.clone()
                    },
                    &self.rc.pace,
                );
            }
            return;
        }
        // A round being abandoned is not landed.
        if self.rc.owed_abandons.iter().any(|o| o.leg.batch == open.id) {
            return;
        }
        if open.phase == "green" {
            if self.adoptable(open, repo) {
                match &open.evidence_stale {
                    Some(why) => self.adopt_stale_green(open, st, repo, why),
                    None => self.adopt_green(open, st, repo),
                }
            }
            return;
        }
        // The record stands until its abandon lands; a refused one is attributed and sent again.
        if repo
            .in_flight
            .as_ref()
            .is_some_and(|f| f.iter().any(|e| e == ABANDON))
        {
            return;
        }
        if open.red && open.phase == "attributing" && self.adoptable(open, repo) {
            // A refused round is not redriven either: that would be a retry with no changed input.
            match self.attribution_refused(open, repo) {
                None => self.adopt_red(open, st, repo),
                Some(true) => self.abandon_after_lift(open),
                Some(false) => {}
            }
            return;
        }
        let unfit = unfit_of(open, repo);
        if unfit.is_none() && !is_first(open, repo) {
            return;
        }
        self.go(Trigger::OpenRoundUndriven);
        let fit = unfit.map_or(Ok(()), Err);
        let now_s = self.now_ms / 1000;
        let wait = if open.phase == "opened"
            && open.age_secs >= UNDRIVEN_GRACE_S
            && st.redriven != open.id
        {
            0
        } else {
            policy.orphan_wait_s
        };
        let (mut next, verdict) = pace::orphan_step(st, &open.id, now_s, wait, fit);
        if matches!(verdict, pace::Orphan::Redrive) && wait == 0 {
            eprintln!(
                "{NAME} {}: open round {} has no pass and no driver — starting its first pass",
                self.repo, open.id
            );
        }
        let mut infra_batch = self.rc.pace.infra_batch.clone();
        let leg = Leg {
            batch: open.id.clone(),
            wt: open.worktree.clone(),
            ..Leg::on(self.repo)
        };
        match verdict {
            pace::Orphan::Wait => {}
            pace::Orphan::Redrive => self.acts.push(
                Leg {
                    key: format!("{}:{}", self.repo, open.id),
                    ..leg
                }
                .act(REDRIVE),
            ),
            pace::Orphan::Incident(why) => {
                let why = format!("round {} had no driver: {why}", open.id);
                self.acts.push(
                    Leg {
                        key: format!("{}:{}", self.repo, open.id),
                        why: why.clone(),
                        bead: NO_DRIVER.into(),
                        ..leg
                    }
                    .act(ABANDON),
                );
                let (after, fx, batch) = self.advance_once(&next, &pace::Outcome::Infra, &open.id);
                next = after;
                infra_batch = batch;
                self.push_effects(&fx, &why, &open.id);
            }
        }
        self.rc.pace = Pace {
            infra_batch,
            ..Pace::of(&next, &self.rc.pace)
        };
        self.go(Trigger::OrphanStepped);
    }

    /// The round is the repo's first open one, and every member's tip, its base and the landing ref
    /// are known: an unread landing ref would leave a pause keyed to the round's base.
    pub fn adoptable(&self, open: &Round, repo: &Repo) -> bool {
        tips_known(open)
            && !open.base.is_empty()
            && !repo.base_sha.is_empty()
            && is_first(open, repo)
    }

    /// An attribution of these inputs already ended with no outcome: only a changed input or a
    /// lift by hand admits another. `Some(lifted)` refuses, `lifted` when the machine lifted the pause.
    pub fn attribution_refused(&mut self, open: &Round, repo: &Repo) -> Option<bool> {
        let members = core::round_key(&members_at_tips(open));
        let i = self
            .rc
            .no_outcome
            .iter()
            .position(|n| n.batch == open.id && n.head == open.head && n.members == members)?;
        let standing = repo.paused.as_deref().is_some_and(|p| !p.starts_with("hold:"));
        let written_and_held = self.rc.paused_on.is_some();
        let entry = &mut self.rc.no_outcome[i];
        if standing && written_and_held {
            entry.pause_seen = true;
        }
        if repo.paused.is_none() && entry.pause_seen && !entry.lifted {
            eprintln!(
                "{NAME} {}: pause-lift admits one more attribution of round {} at head {}",
                self.repo, open.id, open.head
            );
            self.rc.no_outcome.remove(i);
            return None;
        }
        if !entry.said {
            entry.said = true;
            eprintln!(
                "{NAME} {}: not attributing round {} again at head {}: its attribution ended with no outcome on these members; a moved head, changed members or batcher pause-lift admits one more",
                self.repo, open.id, open.head
            );
        }
        Some(entry.lifted)
    }

    /// The machine lifted a refused round's pause: the round is abandoned uncharged, as a harness
    /// fault, so the lift cuts; its members stay certified and are cut again in a new round.
    pub fn abandon_after_lift(&mut self, open: &Round) {
        let why = format!(
            "round {} at head {}: its attribution ended with no outcome and its pause was lifted by the machine — abandoned uncharged so cutting resumes",
            open.id, open.head
        );
        eprintln!("{NAME} {}: {why}", self.repo);
        self.rc.no_outcome.retain(|n| n.batch != open.id);
        self.acts.push(
            Leg {
                batch: open.id.clone(),
                wt: open.worktree.clone(),
                key: format!("{}:{}", self.repo, open.id),
                why,
                bead: NO_DRIVER.into(),
                ..Leg::on(self.repo)
            }
            .act(ABANDON),
        );
    }

    /// The attribution ended with no verdict: the member the round's own record ties to the red is
    /// ejected and the rest are certified again. True when it asked for the eject.
    pub fn eject_the_one_the_record_ties(&mut self) -> bool {
        let Some((id, reason)) = self.tied_member() else {
            return false;
        };
        eprintln!("{NAME} {}: attribution ended with no outcome; ejecting {id}: {reason}", self.repo);
        let csv = self.rc.red_record.as_ref().map(|r| r.suites.join(",")).unwrap_or_default();
        self.hold_eject(cut::HeldEject {
            id,
            reason,
            csv,
            said: String::new(),
        });
        true
    }

    /// A one-member round the record clears is abandoned uncharged as unjudged. True when it was.
    pub fn abandon_the_cleared_member(&mut self) -> bool {
        let Some(cleared) = self.cleared_by_rerun() else {
            return false;
        };
        let why = format!(
            "local corpus red — the attribution leg ended with no outcome; {cleared}; no member is charged"
        );
        self.go(Trigger::RerunBlocked);
        let told = self.record_unjudged(&why);
        self.abandon_uncharged(ROUND_UNJUDGED, &told);
        self.finish(pace::Outcome::AttributionFaulted, &why);
        true
    }

    /// The round's only member, when a rerun of a red suite without it came back red: the base is
    /// red, so nothing ties the member. The reason names the member and that rerun.
    pub fn cleared_by_rerun(&self) -> Option<String> {
        let record = self.rc.red_record.as_ref()?;
        let [(id, _)] = self.rc.members.as_slice() else {
            return None;
        };
        record.reruns.iter().find_map(|r| {
            let RerunAnswer::Red { failed } = &r.answer else {
                return None;
            };
            (record.suites.contains(&r.suite) && r.without.contains(id)).then(|| {
                format!(
                    "{id} is cleared: the rerun of {} without {} was red on its own ({}) — the base is red",
                    r.suite,
                    r.without.join(","),
                    failed.join(", ")
                )
            })
        })
    }

    /// The one member the record ties to the red, and the evidence that ties it.
    pub fn tied_member(&self) -> Option<(String, String)> {
        let record = self.rc.red_record.as_ref();
        if let [(id, _)] = self.rc.members.as_slice() {
            let named = record.map(|r| r.evidence.clone()).filter(|e| !e.is_empty())?;
            return Some((
                id.clone(),
                format!("{named}; {id} is the round's only change against its base"),
            ));
        }
        let ties = &record?.build;
        let first = ties.first()?;
        let id = &first.tied.first()?.0;
        let same = ties
            .iter()
            .all(|t| matches!(t.tied.as_slice(), [(m, _)] if m == id))
            && self.rc.members.iter().any(|(m, _)| m == id);
        if !same {
            return None;
        }
        let mut lines: Vec<String> = ties
            .iter()
            .map(|t| {
                let line = &t.tied[0].1;
                if t.note.is_empty() {
                    format!("{} changed by {id}: {line}", t.error)
                } else {
                    format!("{} (defined here: {}) changed by {id}: {line}", t.error, t.note)
                }
            })
            .collect();
        lines.dedup();
        Some((id.clone(), format!("workspace-build red tied to {id}: {}", lines.join("; "))))
    }

    /// Keeps the identity of the attribution now ending with no outcome.
    pub fn record_no_outcome(&mut self) {
        let Some(batch) = self.rc.batch.clone() else {
            return;
        };
        let entry = NoOutcome {
            batch,
            head: self.rc.head.clone(),
            members: core::round_key(&self.rc.members),
            ..NoOutcome::default()
        };
        self.rc.no_outcome.retain(|n| (&n.batch, &n.head) != (&entry.batch, &entry.head));
        self.rc.no_outcome.push(entry);
    }

    /// The no-outcome record just made takes the round's identity as the store lists it, which
    /// is what an adoption of the round is matched against.
    pub fn no_outcome_as_listed(&mut self, open: &Round) {
        let Some(mut entry) = self.rc.no_outcome.pop() else {
            return;
        };
        entry.head = open.head.clone();
        entry.members = core::round_key(&members_at_tips(open));
        self.rc
            .no_outcome
            .retain(|n| (&n.batch, &n.head) != (&entry.batch, &entry.head));
        self.rc.no_outcome.push(entry);
    }

    /// A round no pass drives whose last pass ended red is attributed from that pass's kept results.
    pub fn adopt_red(&mut self, open: &Round, st: &pace::State, repo: &Repo) {
        self.adopt(open, st, repo);
        self.go(Trigger::OpenRoundRed);
        self.attribute_after(kept_results_file(&open.id));
    }

    pub fn adopt(&mut self, open: &Round, st: &pace::State, repo: &Repo) {
        self.rc.red_record = open.red_record.clone();
        self.rc.base = open.base.clone();
        self.rc.landing_base = repo.base_sha.clone();
        self.rc.pace = Pace::of(
            &pace::State {
                orphan: String::new(),
                orphan_since: 0,
                redriven: String::new(),
                ..st.clone()
            },
            &self.rc.pace,
        );
        self.rc.batch = Some(open.id.clone());
        self.rc.members = members_at_tips(open);
        self.rc.round_key = Some(core::round_key(&self.rc.members));
        self.rc.wt = open.worktree.clone();
        self.rc.head = open.head.clone();
    }

    /// A green round whose pass no longer stands under the registered round checks is certified
    /// again, not landed: the round is kept and no member is returned.
    pub fn adopt_stale_green(&mut self, open: &Round, st: &pace::State, repo: &Repo, why: &str) {
        eprintln!(
            "{NAME} {}: green round {} is not certified under the round checks in force ({why}) — certifying it again",
            self.repo, open.id
        );
        self.adopt(open, st, repo);
        self.go(Trigger::OpenRoundOpened);
        self.certify();
    }

    /// A green round no pass drives is landed on the pass that made it green, as one of this task's own.
    pub fn adopt_green(&mut self, open: &Round, st: &pace::State, repo: &Repo) {
        self.adopt(open, st, repo);
        self.go(Trigger::OpenRoundGreen);
        self.land_now();
    }

    /// The pause a red round wrote, if it still holds the repo. It carries the base its round was
    /// cut on; once a round lands past that base the red it guarded is behind the repo, so the pause is
    /// lifted (removed, and the lift logged). An operator's `hold:` is never lifted here.
    pub fn pause_in_force(&mut self, policy: &Policy, repo: &Repo) -> bool {
        let Some(text) = repo.paused.as_deref() else {
            if self
                .rc
                .paused_on
                .as_deref()
                .is_some_and(|on| !repo.base_sha.is_empty() && on != repo.base_sha)
            {
                self.rc.paused_on = None;
            }
            return false;
        };
        if text.starts_with("hold:") {
            return true;
        }
        let held_for = repo
            .paused_since
            .map(|since| (self.now_ms / 1000).saturating_sub(since));
        let mut st = self.rc.pace.core();
        if held_for.is_some_and(|held| pace::pause_expired(&st, held, policy.pause_lift_s)) {
            st.pause_lifts += 1;
            self.rc.pace = Pace::of(&st, &self.rc.pace);
            self.rc.paused_on = None;
            self.rc.no_outcome.iter_mut().for_each(|n| n.lifted = true);
            let why = format!("{} pause held {}s past its {}s bound — lifted, cutting; a second red stays paused ({})", self.repo, held_for.unwrap_or_default(), policy.pause_lift_s, text.trim());
            self.acts.push(
                Leg {
                    why,
                    key: format!("{}:rounds:lift:expired:{}", self.repo, self.now_ms / 1000),
                    bead: "lift".into(),
                    ..Leg::on(self.repo)
                }
                .act(PAUSE),
            );
            return false;
        }
        if let Some(since) = repo.paused_since.filter(|_| {
            held_for.is_some_and(|h| h > policy.pause_lift_s)
                && !repo.pool.is_empty()
                && self.rc.pace.pause_paged != repo.paused_since.unwrap_or_default()
        }) {
            self.page_unattended(repo, text, since, held_for.unwrap_or_default());
        }
        match self.rc.paused_on.clone() {
            None => {
                self.rc.paused_on = Some(repo.base_sha.clone());
                true
            }
            Some(on) if !repo.base_sha.is_empty() && on != repo.base_sha => {
                self.rc.paused_on = None;
                self.rc.no_outcome.iter_mut().for_each(|n| n.lifted = true);
                let why = format!("{} landed {} past {on}, the base the red round's pause was seen on — pause lifted ({})", self.repo, repo.base_sha, text.trim());
                self.acts.push(
                    Leg {
                        why,
                        key: format!("{}:rounds:lift:{}", self.repo, repo.base_sha),
                        bead: "lift".into(),
                        ..Leg::on(self.repo)
                    }
                    .act(PAUSE),
                );
                false
            }
            Some(_) => true,
        }
    }

    /// A red pause held past its bound with no lift left: one ask for this pause.
    pub fn page_unattended(&mut self, repo: &Repo, text: &str, since: u64, held: u64) {
        self.rc.pace.pause_paged = since;
        let reason = pause_reason(text);
        let evidence = repo
            .pause_evidence
            .as_deref()
            .map(|e| format!(" — {e}"))
            .unwrap_or_default();
        let page = format!("PAUSE UNATTENDED {}: {reason}, held {held}s, {} certified waiting{evidence} — attribute and eject, then batcher pause-lift --repo {} --by concierge --reason \"<why>\"", self.repo, repo.pool.len(), self.repo);
        let key = format!("{}:pause:{since}", self.repo);
        let body = format!("## Question\n{page}\n\n## Default\nLift the pause once the red is attributed and its members ejected.\n\n## What was read\nlaw-a-pause-releases-itself: the pause lifts on its release condition or an explicit act, and at its cap it pages. It does not say to lift this one before the red is attributed.\n\n## Class basis\nWhether a red pause stays held is policy (law-a-pause-releases-itself).\n");
        let message = round_codes::Message {
            mailbox: "operator".into(),
            subject: format!(
                "P0 {key}: red pause held {held}s with {} certified waiting",
                repo.pool.len()
            ),
            kind: "question".into(),
            class: Some("policy".into()),
            default: "Lift the pause once the red is attributed and its members ejected.".into(),
            body,
        };
        let send = Ask {
            reference: key.clone(),
            kind: "pause".into(),
            message,
            binding: Some(key.clone()),
        };
        self.acts.push(
            Act::new(PAUSE_ASK, key).with_input(serde_json::to_string(&send).unwrap_or_default()),
        );
    }

    /// Raises the alarm of a hold of the batcher's own the first time it is observed, and clears
    /// it once observed gone; a person's `hold:` or stop is theirs and is never raised. `lifts` is the
    /// pause's self-lifts as of before this tick's cut. A pause this tick lifts holds nothing.
    pub fn announce_hold(&mut self, policy: &Policy, repo: &Repo, lifts: u32) {
        let lifting = self.acts.iter().any(|a| {
            a.effect == PAUSE
                && serde_json::from_str::<Leg>(&a.input).is_ok_and(|l| l.bead == "lift")
        });
        let paused = repo.paused.as_deref().filter(|p| !p.starts_with("hold:"));
        let hold = match (repo.stopped && !repo.persons_stop, paused) {
            (true, _) => Some((true, 0)),
            (false, Some(_)) => Some((false, repo.paused_since.unwrap_or_default())),
            (false, None) => None,
        };
        let standing = self.rc.pause_alarm.clone();
        let Some((stopped, since)) = hold else {
            // A clear that overtook an unanswered raise would leave its alarm standing.
            let busy = repo
                .in_flight
                .as_ref()
                .is_some_and(|f| f.iter().any(|e| e == PAUSE_CLEAR || e == PAUSE_ALARM));
            if standing.is_some() && !repo.holds_unread && !busy {
                let raised = standing.map(|a| a.key).unwrap_or_default();
                let key = format!("{}:pause-clear:{}", self.repo, self.now_ms);
                self.acts.push(
                    Leg {
                        key,
                        bead: pause_reference(self.repo),
                        why: raised,
                        ..Leg::on(self.repo)
                    }
                    .act(PAUSE_CLEAR),
                );
            }
            return;
        };
        let same = standing
            .as_ref()
            .is_some_and(|a| (a.stopped, a.since) == (stopped, since));
        let owed = match &standing {
            Some(a) if same => a.undelivered,
            Some(_) => !repo.holds_unread,
            None => true,
        };
        if !owed || (lifting && !stopped) {
            return;
        }
        let carries = |c: &PauseCause| match stopped {
            true => repo.stop_why.as_deref().is_some_and(|w| w.contains(&c.why)),
            false => paused.is_some_and(|text| text.trim() == c.why.trim()),
        };
        let caused = self.rc.pause_cause.take_if(|c| carries(c)).map(|c| c.round);
        let round = caused.or_else(|| {
            standing
                .as_ref()
                .filter(|_| same)
                .and_then(|a| a.round.clone())
        });
        let why = pause_title(policy, self.repo, repo, stopped, round.as_deref(), lifts);
        let key = format!("{}:pause-alarm:{}", self.repo, self.now_ms);
        self.acts.push(
            Leg {
                key: key.clone(),
                bead: pause_reference(self.repo),
                why,
                replaces: standing.is_some(),
                ..Leg::on(self.repo)
            }
            .act(PAUSE_ALARM),
        );
        self.rc.pause_alarm = Some(PauseAlarm {
            stopped,
            since,
            round,
            key,
            undelivered: false,
        });
    }

    /// Lifts the image-absent refusals of the wants whose tag is present, then forgets every want
    /// no refusal names and whose members' tips have all moved: forgetting one over a moved base
    /// would build its tag again.
    pub fn readmit_imaged(&mut self, repo: &Repo) {
        let (name, acts) = (self.repo, &mut self.acts);
        let RepoCarry {
            refused, images, ..
        } = &mut self.rc;
        images.retain(|tag, want| {
            let built = repo.images_present.contains(tag);
            if built {
                refused
                    .retain(|id, (_, _, kind)| kind != IMAGE_ABSENT || !want.members.contains(id));
            }
            let waited_on = want.members.iter().any(|id| {
                refused
                    .get(id)
                    .is_some_and(|(_, _, kind)| kind == IMAGE_ABSENT)
                    || repo
                        .pool
                        .iter()
                        .any(|m| &m.id == id && want.tips.get(id) == Some(&m.tip))
            });
            let keep = !built && waited_on;
            // Its result may never be read once the want is gone; the clean spares a running build.
            if !keep && want.unit.is_some() {
                acts.push(image_clean(name, tag));
            }
            keep
        });
    }

    /// `id` joins the want of `tag` at `tip`, and leaves every other tag's.
    fn join_image_want(&mut self, tag: &str, id: &str, tip: &str) -> bool {
        for (_, other) in self.rc.images.iter_mut().filter(|(t, _)| *t != tag) {
            other.members.retain(|m| m != id);
            other.tips.remove(id);
        }
        let Some(want) = self.rc.images.get_mut(tag) else {
            return false;
        };
        want.tips.insert(id.to_string(), tip.to_string());
        if !want.members.iter().any(|m| m == id) {
            want.members.push(id.to_string());
        }
        true
    }

    /// `id`, refused for want of `tag` at `tip` on `executor`, waits for the executor to hold it;
    /// no build starts here for an image this host's store is not asked for.
    pub fn await_executor_image(&mut self, tag: &str, id: &str, tip: &str, executor: &str) {
        if self.join_image_want(tag, id, tip) {
            return;
        }
        self.rc.images.insert(
            tag.to_string(),
            ImageWant {
                tip: tip.to_string(),
                members: vec![id.to_string()],
                unit: None,
                failed: false,
                at_ms: self.now_ms,
                tips: [(id.to_string(), tip.to_string())].into(),
                executor: Some(executor.to_string()),
            },
        );
    }

    /// `id`, refused for want of `tag` at `tip`, joins that tag's want; only a new want builds.
    pub fn want_image(&mut self, tag: &str, id: &str, tip: &str) {
        if self.join_image_want(tag, id, tip) {
            return;
        }
        let want = ImageWant {
            tip: tip.to_string(),
            members: vec![id.to_string()],
            unit: Some(image_unit_key(self.repo, tag)),
            failed: false,
            at_ms: self.now_ms,
            tips: [(id.to_string(), tip.to_string())].into(),
            executor: None,
        };
        self.acts
            .push(image_leg(self.repo, tag, &want).act(IMAGE_BUILD));
        self.rc.images.insert(tag.to_string(), want);
    }

    /// The build of `tag` gave no image: it is not built again, and the log says how to.
    pub fn image_failed(&mut self, tag: &str, cause: ImageFail, how: &str, said: &str) {
        let Some(want) = self.rc.images.get_mut(tag) else {
            return;
        };
        want.unit = None;
        want.failed = true;
        let members: Vec<(String, String)> = want
            .members
            .iter()
            .filter(|id| want.tips.get(*id) == Some(&want.tip))
            .map(|id| (id.clone(), want.tip.clone()))
            .collect();
        if !members.is_empty() {
            self.acts.push(
                Leg {
                    key: format!("{}:image:{tag}:rework", self.repo),
                    image: tag.to_string(),
                    head: want.tip.clone(),
                    members,
                    cause: cause.word().into(),
                    why: said.to_string(),
                    log: image_log_name(self.repo, tag),
                    ..Leg::on(self.repo)
                }
                .act(IMAGE_REWORK),
            );
        }
        eprintln!("{NAME} {}: testenv image build for localhost/spira-testenv:{tag} failed ({how}); {} stay(s) out of the cut — build it by hand from a checkout of {} with `{}`", self.repo, want.members.join(", "), want.tip, round_codes::HAND_BUILD);
    }

    /// A build with no result past the wall is stopped and failed, and so is a green one whose
    /// tag the store still does not hold a wall later.
    pub fn expire_image_builds(&mut self, policy: &Policy, repo: &Repo) {
        let overdue: Vec<(String, Option<String>)> = self
            .rc
            .images
            .iter()
            .filter(|(tag, w)| {
                !w.failed
                    && w.executor.is_none()
                    && !repo.images_present.contains(tag)
                    && self.now_ms.saturating_sub(w.at_ms) > policy.wall_ms + LEG_GRACE_MS
            })
            .map(|(tag, w)| (tag.clone(), w.unit.clone()))
            .collect();
        for (tag, unit) in overdue {
            let Some(unit) = unit else {
                let how = "it passed but the host store does not hold the tag";
                self.image_failed(&tag, ImageFail::Harness, how, how);
                continue;
            };
            self.stop_unit(&unit);
            self.acts.push(image_clean(self.repo, &tag));
            let secs = policy.wall_ms / 1000;
            self.image_failed(
                &tag,
                ImageFail::Wall,
                "no result within the wall",
                &format!("no result within SPIRA_BATCHER_WALL_SECS ({secs} s)"),
            );
        }
    }

    /// Asks to clean every checkout no build in flight owns; the clean itself spares a unit
    /// that is still running.
    pub fn sweep_image_trees(&mut self, repo: &Repo) {
        for tag in &repo.image_trees {
            match self.rc.images.get(tag) {
                None => self.acts.push(image_clean_with_log(self.repo, tag)),
                Some(w) if w.unit.is_none() => self.acts.push(image_clean(self.repo, tag)),
                Some(_) => {}
            }
        }
    }

    /// `repo` without the members `queue round open` refused at their current tip and base, and
    /// a line naming each; a refusal whose tip or base has moved since is forgotten.
    pub fn without_refused(&mut self, repo: &Repo) -> (Repo, Vec<String>, Vec<cut::LeftOut>) {
        self.rc.refused.retain(|id, (tip, base, _)| {
            repo.pool.iter().any(|m| &m.id == id && &m.tip == tip) && base == &repo.base_sha
        });
        self.readmit_imaged(repo);
        let refused = &self.rc.refused;
        let why = repo
            .pool
            .iter()
            .filter_map(|m| {
                refused.get(&m.id).map(|(_, _, kind)| {
                    format!(
                        "{}: queue round open refused it ({kind}) at this tip and base",
                        m.id
                    )
                })
            })
            .collect();
        let left = repo
            .pool
            .iter()
            .filter_map(|m| {
                refused.get(&m.id).map(|(tip, _, kind)| cut::LeftOut {
                    id: m.id.clone(),
                    tip: tip.clone(),
                    cause: cut::Cause::Refused { kind: kind.clone() },
                })
            })
            .collect();
        let pool = repo
            .pool
            .iter()
            .filter(|m| !refused.contains_key(&m.id))
            .cloned()
            .collect();
        (
            Repo {
                pool,
                ..repo.clone()
            },
            why,
            left,
        )
    }

    pub fn leg_ended(&mut self, exit: Exit) {
        self.leg_ended_with(exit, "");
    }

    /// A leg ended with `exit`, having written `out` (its captured stdout tail, empty when none
    /// came back): the attribution and certify legs are judged by what they said.
    pub fn leg_ended_with(&mut self, exit: Exit, out: &str) {
        self.rc.leg_restarts = 0;
        self.rc.leg_missing = 0;
        if self.rc.state == State::Certifying {
            self.rc.certify_head.clear();
        }
        let ok = green(exit);
        if !ok
            && self.rc.members.is_empty()
            && self.end_emptied_round("its leg ended red with no member left")
        {
            return;
        }
        if !ok
            && matches!(exit, Exit::Code(_))
            && matches!(self.rc.state, State::Corpus | State::Certifying)
            && self.eject_recorded_gate_reds()
        {
            return;
        }
        if matches!(
            self.rc.state,
            State::Corpus | State::Attributing | State::Certifying
        ) && (exit == Exit::Signal(SIGTERM)
            || Attribution::parse(out) == Some(Attribution::Abandoned))
        {
            eprintln!("{NAME} {}: batch {:?} {:?} leg: the round was abandoned while it ran — stopped, no verdict written", self.repo, self.rc.batch, self.rc.state);
            self.go(Trigger::LegStopped);
            self.finish(pace::Outcome::Quiet, "");
            return;
        }
        match (self.rc.state, ok) {
            (State::Corpus, true) => {
                self.go(Trigger::LegGreen);
                self.certify();
            }
            (State::Corpus, false) => {
                self.unprove();
                // Contract: Corpus × red → Attributing. The attribution leg ejects each red's
                // owners from the round (or hands them to their menders) and re-runs only their
                // suites on the survivors.
                self.go(Trigger::LegRed);
                let pass = self
                    .rc
                    .leg
                    .as_deref()
                    .map(|unit| round_results(&self.rc.wt, unit).display().to_string())
                    .unwrap_or_default();
                self.attribute_after(pass);
            }
            (State::Attributing, _) => match Attribution::parse(out) {
                Some(Attribution::Land {
                    members,
                    mended,
                    head,
                    ..
                }) if !members.is_empty() => {
                    if !head.is_empty() && head != self.rc.head {
                        self.rc.certify_head = head;
                    }
                    self.rc.members = members;
                    self.rc.round_key = Some(core::round_key(&self.rc.members));
                    if mended {
                        // The menders' pass was settled inside the leg (`settle_mending`): Mending
                        // is entered and left on the same outcome.
                        self.go(Trigger::RerunMending);
                        self.go(Trigger::MendingSettled);
                    } else {
                        self.go(Trigger::RerunCertifying);
                    }
                    self.hold_certify();
                }
                Some(Attribution::Land { .. }) => {
                    self.go(Trigger::RerunBlocked);
                    self.emptied("attribution ejected every member — nothing is left to land");
                }
                Some(Attribution::Emptied(why)) => {
                    self.go(Trigger::RerunBlocked);
                    self.emptied(&why);
                }
                Some(Attribution::Fault(why)) => {
                    self.go(Trigger::RerunBlocked);
                    self.abandon_naming(&why, Vec::new());
                    self.finish(pace::Outcome::NoVm, &why);
                }
                Some(Attribution::SetupFault(line)) => self.setup_fault(&line),
                Some(Attribution::FlipLimit(tests)) => {
                    self.go(Trigger::RerunFlipLimit);
                    let why = format!("the round flipped {} tests in successive passes and a third pass was red again: {}; no member is charged", tests.len(), tests.join(","));
                    self.abandon_uncharged(ROUND_FLIP_LIMIT, &why);
                    self.finish(pace::Outcome::Quiet, "");
                }
                Some(Attribution::Environment(why)) => {
                    self.go(Trigger::RerunBlocked);
                    self.abandon_uncharged(ROUND_UNJUDGED, &why);
                    self.finish(pace::Outcome::AttributionFaulted, &why);
                }
                Some(Attribution::Faulted(why)) => {
                    self.go(Trigger::RerunBlocked);
                    let told = self.record_unjudged(&why);
                    self.abandon_uncharged(ROUND_UNJUDGED, &told);
                    self.finish(pace::Outcome::AttributionFaulted, &why);
                }
                Some(Attribution::Blocked(why)) if cut::HeldEject::parse(&why).is_some() => {
                    self.hold_eject(cut::HeldEject::parse(&why).unwrap_or_default());
                }
                Some(Attribution::Abandoned) => {
                    self.go(Trigger::LegStopped);
                    self.finish(pace::Outcome::Quiet, "");
                }
                Some(Attribution::EjectRefused(why)) => {
                    self.go(Trigger::RerunBlocked);
                    self.eject_failed(&why, Vec::new());
                }
                Some(Attribution::Blocked(why)) => {
                    self.go(Trigger::RerunBlocked);
                    self.red(&format!(
                        "local corpus red — held before reaching CI: {why}"
                    ));
                }
                None if self.abandon_the_cleared_member() => {}
                None if self.eject_the_one_the_record_ties() => {}
                None => {
                    self.go(Trigger::RerunBlocked);
                    let said = out
                        .trim()
                        .lines()
                        .last()
                        .map(|l| format!(": {l}"))
                        .unwrap_or_default();
                    // No outcome means nothing was judged: the round stays OPEN, and the pause carries the leg's text.
                    let why = format!("local corpus red — the attribution leg ended ({exit:?}) with no outcome{said}");
                    self.record_no_outcome();
                    self.finish(pace::Outcome::Red, &why);
                }
            },
            (State::Certifying, true) if self.below => {
                self.go(Trigger::CertifyHeld);
            }
            (State::Certifying, true) => {
                self.go(Trigger::CertifyGreen);
                self.land_now();
            }
            (State::Certifying, false) if exit == Exit::Code(round_codes::VM_LOST) => {
                self.vm_lost()
            }
            (State::Certifying, false) if exit == Exit::Code(round_codes::VM_NO_OUTPUT) => {
                self.vm_no_output()
            }
            (State::Certifying, false) if exit == Exit::Code(round_codes::SETUP_FAULT) => {
                self.setup_fault(&setup_fault_line_of(out))
            }
            (State::Certifying, false) if exit == Exit::Code(round_codes::CERTIFY_BUSY) => {
                self.hold_certify()
            }
            (State::Certifying, false) if out.lines().any(|l| l == INFRA_FAULT) => {
                self.certify_faulted(exit, out)
            }
            (State::Certifying, false) if exit == Exit::Code(round_codes::MENDER_LIVE) => {
                self.attribute_the_certify()
            }
            (State::Certifying, false)
                if self.rc.attributed
                    && certify_red_evidence(out) == (None, Vec::new())
                    && !out.lines().any(|l| l.starts_with(RED_OUTPUT)) =>
            {
                self.certify_faulted(exit, out)
            }
            (State::Certifying, false) => {
                self.unprove();
                if self.rc.pass_red.is_empty() {
                    self.rc.pass_red = pass_red_of(out);
                }
                self.attribute_the_certify()
            }
            _ => {}
        }
    }

    pub fn attribute_the_certify(&mut self) {
        self.rc.attributed = true;
        self.go(Trigger::CertifyRedFirst);
        self.attribute_after_certify();
    }

    /// A lost leg whose pass the queue recorded red did run: that red goes to its mender.
    pub fn lost_leg_ran_red(&mut self, repo: &Repo) -> bool {
        if self.rc.attributed || !matches!(self.rc.state, State::Corpus | State::Certifying) {
            return false;
        }
        let Some(open) = self.rc.batch.as_deref().and_then(|b| {
            repo.open_rounds()
                .find(|r| r.id == b && r.red && !r.driven && r.head == self.rc.leg_head)
        }) else {
            return false;
        };
        self.rc.attributed = true;
        self.rc.leg_missing = 0;
        self.recorded_red(open);
        true
    }

    /// `queue round certify` said the machine left no verdict, or exited non-zero naming no
    /// verdict, no suite and no red output after the round was attributed: it judged nothing, so the round is not red. Its output is kept,
    /// the round is left open for the re-drive, and the pace counts an Infra fault, not a pause.
    pub fn certify_faulted(&mut self, exit: Exit, out: &str) {
        let batch = self.rc.batch.clone().unwrap_or_default();
        let kept = certify_output_file(&batch, self.rc.run);
        let why = certify_fault_reason(exit, out, &kept);
        let leg = Leg {
            why: out.to_string(),
            key: kept,
            ..self.leg()
        };
        self.acts.push(leg.act(KEEP_CERTIFY_OUTPUT));
        self.go(Trigger::CertifyLostSpent);
        self.finish(pace::Outcome::Infra, &why);
    }

    /// `queue round certify` exited VM_LOST: the pass was recorded incomplete and the round is
    /// not judged. Suites are keyed by tree, so certifying the same head on a new VM resumes
    /// from the suites the lost pass finished (sp-e30jhh). Past [`LOST_VM_RECERTIFIES`] the round
    /// is left open for the orphan re-drive and the pace counts an Infra fault; it is never
    /// abandoned, and no member is charged.
    pub fn vm_lost(&mut self) {
        let batch = self.rc.batch.clone().unwrap_or_default();
        if self.rc.lost_vms < LOST_VM_RECERTIFIES {
            self.rc.lost_vms += 1;
            self.go(Trigger::CertifyLost);
            self.rc.run += 1;
            self.certify();
            return;
        }
        self.go(Trigger::CertifyLostSpent);
        self.finish(pace::Outcome::Infra, &format!("certify exited {}: the VM was lost under {} passes of {batch} running; the round is left open", round_codes::VM_LOST, self.rc.lost_vms + 1));
    }

    /// `queue round certify` exited VM_NO_OUTPUT: the VM took the ssh connection and never started
    /// the round. Certified once more on a fresh VM; a second parks the round open as an Infra
    /// fault, with no member charged.
    pub fn vm_no_output(&mut self) {
        let batch = self.rc.batch.clone().unwrap_or_default();
        if self.rc.no_output_vms < NO_OUTPUT_RECERTIFIES {
            self.rc.no_output_vms += 1;
            self.go(Trigger::CertifyLost);
            self.rc.run += 1;
            self.certify();
            return;
        }
        self.go(Trigger::CertifyLostSpent);
        self.finish(pace::Outcome::Infra, &format!("certify exited {}: the VM produced no output under {} passes of {batch} running; the round is parked open", round_codes::VM_NO_OUTPUT, self.rc.no_output_vms + 1));
    }

    /// A pass of the round faulted in its own setup before any suite or test phase ran: it holds no
    /// verdict, so no mender is asked, no member is charged and the round's identity is not
    /// remembered as unjudged. The round is certified again once; the pass it then runs waits for
    /// the container backend to answer, which is what changed. Past
    /// [`SETUP_FAULT_RECERTIFIES`] the round is parked open for the orphan re-drive as an Infra
    /// fault carrying the fault line.
    pub fn setup_fault(&mut self, line: &str) {
        let batch = self.rc.batch.clone().unwrap_or_default();
        let from = self.rc.state;
        if self.rc.setup_faults < SETUP_FAULT_RECERTIFIES {
            self.rc.setup_faults += 1;
            if from == State::Attributing {
                self.go(Trigger::RerunCertifying);
            } else {
                self.go(Trigger::CertifyLost);
            }
            self.rc.run += 1;
            self.certify();
            return;
        }
        if from == State::Attributing {
            self.go(Trigger::RerunBlocked);
        } else {
            self.go(Trigger::CertifyLostSpent);
        }
        self.finish(pace::Outcome::Infra, &setup_fault_parked(line, &batch, self.rc.setup_faults + 1));
    }

    /// The outcome of one of this task's own effects.
    pub fn outcome(&mut self, effect: &str, ok: bool, body: &str, leg: &Leg) {
        match (self.rc.state, effect) {
            (State::Assembling, ASSEMBLE) if !ok && body == task_names::LOST_AT_RESTART => self.forget_round(),
            (State::Assembling, ASSEMBLE) if !ok => {
                self.assemble_failed(body.trim());
                self.go(Trigger::AssembledEmpty);
                self.rc.round_key = None;
            }
            (State::Assembling, ASSEMBLE) => {
                let a: Assembled = serde_json::from_str(body).unwrap_or_default();
                self.assembled(a, leg);
            }
            (State::Opened, ROUND_OPEN) if !ok && body == task_names::LOST_AT_RESTART => eprintln!("{NAME} {}: round open's outcome was lost at a restart — the next tick adopts the open round", self.repo),
            (State::Landing, LAND) if !ok && body == task_names::LOST_AT_RESTART => self.record_land(LandVerdict::Lost, body),
            // Whether it ran is unknown, so it is no refusal: the ticks read what it did.
            _ if !ok && body == task_names::LOST_AT_RESTART => {}
            (State::Opened, ROUND_OPEN) => {
                let o: Opened = if ok { serde_json::from_str(body).unwrap_or_default() } else { Opened::default() };
                if o.batch.is_empty() && !o.refused.is_empty() {
                    self.refused_some(&o, leg);
                    return;
                }
                if o.batch.is_empty() {
                    self.go(Trigger::OpenFailed);
                    self.finish(pace::Outcome::OpenFailed, "");
                    return;
                }
                self.rc.batch = Some(o.batch);
                self.opened();
            }
            (State::Corpus | State::Attributing, CORPUS) | (State::Certifying, CERTIFY) if !ok && self.rc.leg.as_deref() == Some(leg.unit.as_str()) => self.leg_unstarted(&format!("it could not be started ({})", body.trim())),
            (State::Corpus | State::Attributing | State::Certifying, EJECT) if ok && self.rc.eject_held.as_ref().is_some_and(|h| h.issued) => self.eject_released(),
            (State::Corpus | State::Attributing | State::Certifying, EJECT) if !ok && self.rc.eject_held.as_ref().is_none_or(|h| !h.issued) && cut::HeldEject::parse(body).is_some() => {
                self.hold_eject(cut::HeldEject::parse(body).unwrap_or_default());
            }
            (State::Corpus | State::Attributing | State::Certifying, EJECT) if !ok => {
                self.rc.eject_held = None;
                self.go(Trigger::LegLost);
                let round = self.rc.batch.clone().unwrap_or_default();
                self.eject_failed(&format!("eject of {} from {round} refused: {}", leg.bead, body.trim()), leg.reds.clone());
            }
            (State::Corpus | State::Attributing | State::Certifying, EJECT_GATE_RED) if ok => {
                self.rc.eject_gate_red = None;
                self.rc.members.retain(|(id, _)| !leg.bead.split(',').any(|b| b == id));
                if self.rc.members.is_empty() {
                    self.go(Trigger::RerunBlocked);
                    self.emptied("the gate-red eject left the round with no member — nothing is left to land");
                    return;
                }
                self.rc.round_key = Some(core::round_key(&self.rc.members));
                self.go(Trigger::RerunCertifying);
                self.certify();
            }
            (State::Corpus | State::Attributing | State::Certifying, EJECT_GATE_RED) if !ok && self.rc.eject_held.as_ref().is_none_or(|h| !h.issued) && cut::HeldEject::parse(body).is_some() => {
                self.rc.eject_gate_red = None;
                let held = cut::HeldEject::parse(body).unwrap_or_default();
                let gone: Vec<&str> = leg.bead.split(',').take_while(|b| *b != held.id).collect();
                self.rc.members.retain(|(id, _)| !gone.contains(&id.as_str()));
                self.rc.round_key = Some(core::round_key(&self.rc.members));
                self.hold_eject(held);
            }
            (State::Corpus | State::Attributing | State::Certifying, EJECT_GATE_RED) => {
                self.rc.eject_gate_red = None;
                let why = format!("{} went red on its own gate ({}) and its eject was refused ({})", leg.bead, leg.reds.join(" "), body.trim());
                self.go(Trigger::LegLost);
                self.abandon_naming(&why, vec![]);
                self.finish(pace::Outcome::Quiet, "");
            }
            (State::Landing, LAND) if ok => {
                let l: Landed = serde_json::from_str(body).unwrap_or_default();
                if let Some(base) = l.base_moved {
                    self.record_land(LandVerdict::BaseMoved, &base);
                    self.base_moved(&base);
                    return;
                }
                if let Some(refused) = l.release_refused {
                    if refused.unanswered {
                        self.land_unanswered(&refused.line);
                    } else {
                        self.release_refused(refused, leg);
                    }
                    return;
                }
                self.record_land(LandVerdict::Landed, "");
                self.acts.push(Leg { key: format!("supersede:{}", leg.batch), batch: leg.batch.clone(), members: leg.members.clone(), ..Leg::on(self.repo) }.act(SUPERSEDE_REDS));
                self.wake_publish();
                self.landed();
                match l.staged {
                    Some(staged) => {
                        self.go(Trigger::LandedStaged);
                        self.acts.push(Leg { batch: staged.clone(), key: staged, round_key: self.rc.round_key.clone().unwrap_or_default(), ..Leg::on(self.repo) }.act(PROMOTE));
                    }
                    None => {
                        self.go(Trigger::Landed);
                        self.finish(pace::Outcome::Quiet, "");
                    }
                }
            }
            (State::Landing, LAND) => self.land_refused(body),
            (State::Promoting, PROMOTE) => {
                let p: Promoted = if ok { serde_json::from_str(body).unwrap_or_default() } else { Promoted::default() };
                if p.batch.is_empty() {
                    self.go(Trigger::PromoteFailed);
                    self.finish(pace::Outcome::Quiet, "");
                    return;
                }
                self.rc.batch = Some(p.batch);
                self.rc.members = p.members;
                self.rc.round_key = Some(core::round_key(&self.rc.members));
                self.go(Trigger::PromotedToCertifying);
                self.certify();
            }
            _ => {}
        }
    }

    /// The round is open and named: its first leg starts.
    pub fn opened(&mut self) {
        self.go(Trigger::Opened);
        self.cut_made();
        self.certify();
    }

    /// A round the queue holds with exactly our members in our tree is ours: driven now, not after [`OUTCOME_WAIT_MS`].
    pub fn adopt_opened(&mut self, repo: &Repo) {
        let ours: std::collections::BTreeSet<&str> =
            self.rc.members.iter().map(|(id, _)| id.as_str()).collect();
        let held = repo.open_rounds().find(|r| {
            !ours.is_empty()
                && (self.rc.wt.is_empty() || r.worktree == self.rc.wt)
                && r.members
                    .iter()
                    .map(String::as_str)
                    .collect::<std::collections::BTreeSet<_>>()
                    == ours
        });
        let Some(held) = held else { return };
        eprintln!("{NAME} {}: round open's outcome did not arrive; adopting the queue's open round {} and starting its first pass", self.repo, held.id);
        self.rc.batch = Some(held.id.clone());
        self.opened();
    }

    /// `round open` refused the members it names (typed, sp-822b8l): each is set aside at its tip
    /// and the round's base (but not a `LEG_ONLY_REFUSALS` kind, which only leaves this leg), and the round is asked for again with the rest; with none left the
    /// cut is over, nothing opened and nothing abandoned. The queue has already routed them (a
    /// base conflict back to rework, a round conflict into an integration that carries it).
    pub fn refused_some(&mut self, opened: &Opened, leg: &Leg) {
        let refused = &opened.refused;
        if let Some(r) = self.recut_in_hand() {
            let why: Vec<String> = refused
                .iter()
                .map(|(id, kind, _)| format!("{id}: queue round open refused it ({kind})"))
                .collect();
            self.refuse_recut(&r, &why.join("; "));
            self.rc.recut = None;
            self.go(Trigger::OpenRefusedAll);
            self.finish(pace::Outcome::Quiet, "");
            return;
        }
        for (id, kind, _) in refused
            .iter()
            .filter(|(_, kind, _)| !LEG_ONLY_REFUSALS.contains(&kind.as_str()))
        {
            let tip = self
                .rc
                .members
                .iter()
                .find(|(m, _)| m == id)
                .map(|(_, t)| t.clone())
                .unwrap_or_default();
            let landing = if self.rc.landing_base.is_empty() {
                &self.rc.base
            } else {
                &self.rc.landing_base
            };
            self.rc
                .refused
                .insert(id.clone(), (tip.clone(), landing.clone(), kind.clone()));
            if let Some(tag) = opened.images.get(id).filter(|_| kind == IMAGE_ABSENT) {
                match opened.executors.get(id) {
                    Some(executor) => self.await_executor_image(tag, id, &tip, executor),
                    None => self.want_image(tag, id, &tip),
                }
            }
        }
        self.rc
            .members
            .retain(|(id, _)| !refused.iter().any(|(r, _, _)| r == id));
        if self.rc.members.is_empty() {
            self.go(Trigger::OpenRefusedAll);
            self.finish(pace::Outcome::Quiet, "");
            return;
        }
        let key = core::round_key(&self.rc.members);
        let asked = if self.rc.stacked {
            &self.rc.base
        } else {
            &self.rc.landing_base
        };
        let selection = identity(asked, &leg.round_key);
        if self.refuses_unjudged(&self.rc.base.clone(), &key, Some(&selection), &[]) {
            self.go(Trigger::OpenRefusedAll);
            self.finish(pace::Outcome::Quiet, "");
            return;
        }
        self.go(Trigger::OpenRefusedSome);
        self.rc.round_key = Some(key.clone());
        self.acts.push(
            Leg {
                key: format!("{}:{}", self.repo, digest(&key)),
                why: leg.why.clone(),
                ..self.leg()
            }
            .act(ROUND_OPEN),
        );
    }

    /// `round land` refused base-moved (sp-tjrjca): the queue rebuilt the round on `base` and
    /// asks for `round certify`. The green round is certified again — once per base — and lands
    /// on its own green; base-moved again on the same base is a red.
    pub fn base_moved(&mut self, base: &str) {
        self.rc.landing_base = base.to_string();
        if self.rc.recertified_on.as_deref() == Some(base) {
            self.go(Trigger::LandRefused);
            self.red(&format!(
                "NOT LANDED: base-moved again on {base} after the round was certified on it once"
            ));
            return;
        }
        self.rc.recertified_on = Some(base.to_string());
        self.rc.base = base.to_string();
        self.go(Trigger::LandBaseMoved);
        self.rc.run += 1;
        self.certify();
    }

    /// The release built from the round's head failed: that head is never landed again. The members
    /// the refusal names are ejected on its line and the rest are certified again from the open
    /// round; naming none, the round is abandoned red.
    pub fn release_refused(&mut self, refused: ReleaseRefused, leg: &Leg) {
        self.record_land(LandVerdict::ReleaseRefused, &refused.line);
        self.unprove();
        self.rc.release_refused.push(self.rc.head.clone());
        let excess = self
            .rc
            .release_refused
            .len()
            .saturating_sub(RELEASE_REFUSED_KEPT);
        self.rc.release_refused.drain(..excess);
        let ReleaseRefused {
            line, implicated, ..
        } = refused;
        if implicated.is_empty() {
            self.go(Trigger::LandRefused);
            self.red(&format!("NOT LANDED: {line}"));
            return;
        }
        let batch = self.rc.batch.clone().unwrap_or_default();
        for id in &implicated {
            let tip = self
                .rc
                .members
                .iter()
                .find(|(m, _)| m == id)
                .map_or("", |(_, t)| t.as_str())
                .to_string();
            let key = format!("{}:{batch}:{id}{RELEASE_KEY}", self.repo);
            self.acts.push(
                Leg {
                    bead: id.clone(),
                    head: tip,
                    why: line.clone(),
                    key,
                    ..leg.clone()
                }
                .act(EJECT),
            );
        }
        self.go(Trigger::LandRefused);
        self.finish(pace::Outcome::LandRefused, "");
    }

    pub fn record_land(&mut self, verdict: LandVerdict, cause: &str) {
        self.rc.land_attempts.push(LandAttempt {
            batch: self.rc.batch.clone().unwrap_or_default(),
            head: self.rc.head.clone(),
            at_ms: self.now_ms,
            verdict,
            cause: cause.to_string(),
        });
        let excess = self
            .rc
            .land_attempts
            .len()
            .saturating_sub(RELEASE_REFUSED_KEPT);
        self.rc.land_attempts.drain(..excess);
        if verdict.refused() {
            self.wake_watch();
        }
    }

    /// `watch.throughput` pages a refused round, and a carry's change wakes nothing by itself.
    pub fn wake_watch(&mut self) {
        let key = format!("{}/land-refused/{}", self.repo, self.now_ms);
        let input = serde_json::json!({ "repo": self.repo }).to_string();
        self.acts
            .push(Act::new(task_names::ROUND_LAND_REFUSED, key).with_input(input));
    }

    /// The release got no verdict: the round stays green and `Landing`, and [`Self::land_now`]
    /// asks again once [`land_due_ms`] allows it.
    pub fn land_unanswered(&mut self, cause: &str) {
        self.record_land(LandVerdict::Unanswered, cause);
        self.rc.land_deferred = true;
        let batch = self.rc.batch.clone().unwrap_or_default();
        let due = land_due_ms(&self.rc.land_attempts, &batch, &self.rc.head);
        let next = due.saturating_sub(self.now_ms) / 1000;
        eprintln!(
            "{NAME} {}: round {batch} stays green, waiting on this host ({cause}); landed again in {next}s",
            self.repo
        );
    }

    /// Asks again each abandon that did not end a round still green.
    pub fn retry_abandons(&mut self, repo: &Repo) {
        self.rc.owed_abandons.retain(|o| {
            repo.open_rounds()
                .any(|r| r.id == o.leg.batch && r.phase == "green")
        });
        if !self.unsent(repo, ABANDON) {
            return;
        }
        for owed in &self.rc.owed_abandons {
            if retry_due_ms(owed.tries, owed.at_ms).is_some_and(|at| self.now_ms >= at) {
                self.acts.push(owed.leg.act(ABANDON));
            }
        }
    }

    /// `round land` refused a green round: the refusal may name a member's change or the host, so the round
    /// stays open with all of them and the output is kept.
    pub fn land_refused(&mut self, body: &str) {
        self.record_land(LandVerdict::Refused, body);
        let batch = self.rc.batch.clone().unwrap_or_default();
        let kept = land_output_file(&batch, self.rc.run);
        self.acts.push(
            Leg {
                why: body.to_string(),
                key: kept.clone(),
                ..self.leg()
            }
            .act(KEEP_CERTIFY_OUTPUT),
        );
        self.go(Trigger::LandRefused);
        self.finish(pace::Outcome::LandRefused, "");
    }

    pub fn assemble_failed(&mut self, err: &str) {
        let n = match &self.rc.assemble_failed {
            Some((was, n)) if was == err => n + 1,
            _ => 1,
        };
        self.rc.skip_why = Some(assemble_failed_why(err, n));
        self.rc.assemble_failed = Some((err.to_string(), n));
    }

    pub fn assembled(&mut self, a: Assembled, leg: &Leg) {
        if self.rc.assemble_failed.take().is_some() {
            self.rc.skip_why = None;
        }
        if !a.base.is_empty() && self.rc.base_moved.as_ref().map(|b| &b.0) != Some(&a.base) {
            self.rc.base_moved = Some((a.base.clone(), self.now_ms));
        }
        let mut kept = Vec::new();
        for (id, tip) in &a.conflicts {
            let prev = self
                .rc
                .conflict_streaks
                .get(id)
                .map(|(t, n)| (t.as_str(), *n));
            let streak = conflict_streak(prev, tip);
            if streak >= CONFLICT_EJECT_ROUNDS {
                self.rc.conflict_streaks.remove(id);
                self.rc.conflict_noted.remove(id);
                let version = leg.versions.get(id).copied().unwrap_or_default();
                self.acts.push(
                    Leg {
                        bead: id.clone(),
                        head: tip.clone(),
                        key: format!("{id}:{version}"),
                        why: format!("conflicted with the round {streak} cuts running"),
                        conflict: a.details.get(id).cloned().unwrap_or_default(),
                        versions: [(id.clone(), version)].into(),
                        ..Leg::on(self.repo)
                    }
                    .act(WITHDRAW),
                );
            } else {
                self.rc
                    .conflict_streaks
                    .insert(id.clone(), (tip.clone(), streak));
                kept.push((id.clone(), tip.clone()));
            }
        }
        self.acts.extend(
            conflict_note(
                self.repo,
                &mut self.rc.conflict_noted,
                &kept,
                &a.details,
                &leg.below,
            )
            .map(|leg| leg.act(NOTE_LEFT_OUT)),
        );
        for id in a.merged.iter().map(|(id, _)| id) {
            self.rc.conflict_streaks.remove(id);
            self.rc.conflict_noted.remove(id);
        }
        for bead in &a.base_conflicts {
            let unit = unit_key(self.repo, &format!("{bead}:{}", a.base), "rebase", 1);
            self.acts.push(
                Leg {
                    bead: bead.clone(),
                    base: a.base.clone(),
                    key: unit.clone(),
                    unit,
                    ..Leg::on(self.repo)
                }
                .act(REBASE_STALE),
            );
        }
        for u in &a.unchanged {
            let version = leg.versions.get(&u.id).copied().unwrap_or_default();
            self.acts.push(
                Leg {
                    bead: u.id.clone(),
                    head: u.tip.clone(),
                    base: a.base.clone(),
                    key: format!("{}:{version}:unchanged", u.id),
                    round_key: leg.round_key.clone(),
                    why: u.landed.clone(),
                    ..Leg::on(self.repo)
                }
                .act(SETTLE_UNCHANGED),
            );
        }
        let key = core::round_key(&a.merged);
        if let Some(r) = self.recut_in_hand() {
            let missing: Vec<&str> = r
                .members
                .iter()
                .filter(|(id, _)| !a.merged.iter().any(|(m, _)| m == id))
                .map(|(id, _)| id.as_str())
                .collect();
            if !missing.is_empty() || self.rc.held_keys.contains(&key) {
                let why = match missing.is_empty() {
                    true => "the round they make is held".to_string(),
                    false => format!("{} did not merge", missing.join(", ")),
                };
                self.refuse_recut(&r, &why);
                self.go(Trigger::AssembledEmpty);
                self.rc.round_key = None;
                self.rc.recut = None;
                return;
            }
        }
        if a.merged.is_empty() || self.rc.held_keys.contains(&key) {
            hold_key(&mut self.rc, &leg.round_key);
            self.rc.skip_why = Some(held_key_why(&leg.round_key));
            self.go(Trigger::AssembledEmpty);
            self.rc.round_key = None;
            return;
        }
        let built_on = if leg.onto.is_empty() {
            &a.base
        } else {
            &leg.onto
        };
        let asked = if leg.onto.is_empty() {
            &leg.base
        } else {
            &leg.onto
        };
        let selection = identity(asked, &leg.round_key);
        if self.refuses_unjudged(built_on, &key, Some(&selection), &[]) {
            if let Some(r) = self.recut_in_hand() {
                self.spend_recut(&r);
            }
            self.go(Trigger::AssembledEmpty);
            self.rc.round_key = None;
            self.rc.recut = None;
            return;
        }
        self.go(Trigger::Assembled);
        self.rc.round_key = Some(key.clone());
        self.rc.members = a.merged;
        self.rc.wt = a.wt;
        self.rc.base = if leg.onto.is_empty() {
            a.base
        } else {
            leg.onto.clone()
        };
        self.rc.landing_base = leg.base.clone();
        self.rc.own_testenv = a.own_testenv;
        self.acts.push(
            Leg {
                key: format!("{}:{}", self.repo, digest(&key)),
                ..self.leg()
            }
            .act(ROUND_OPEN),
        );
    }
}

/// Where `batch` goes among `live` (lowest first): under the first of them the queue lists above it.
pub fn place_of(repo: &Repo, live: &[RepoCarry], batch: &str) -> usize {
    let over: Vec<&str> = repo
        .open_rounds()
        .map(|r| r.id.as_str())
        .skip_while(|id| *id != batch)
        .skip(1)
        .collect();
    live.iter()
        .position(|l| l.batch.as_deref().is_some_and(|b| over.contains(&b)))
        .unwrap_or(live.len())
}

pub fn is_first(open: &Round, repo: &Repo) -> bool {
    repo.open_round.as_ref().is_some_and(|r| r.id == open.id)
}

/// The round's members at their tips, in round order.
pub fn members_at_tips(open: &Round) -> Vec<(String, String)> {
    open.members.iter().cloned().zip(open.tips.iter().cloned()).collect()
}

pub fn tips_known(open: &Round) -> bool {
    open.tips.len() == open.members.len() && open.tips.iter().all(|t| !t.is_empty())
}

/// The repo's `unfit` speaks for its first open round; a round above carries its own.
pub fn unfit_of(open: &Round, repo: &Repo) -> Option<String> {
    if is_first(open, repo) {
        repo.unfit.clone()
    } else {
        open.unfit.clone()
    }
}

/// `rc` stored under `repo`, or removed when it is the default: an idle repo carries nothing.
pub fn store(carry: &mut Carry, repo: &str, rc: RepoCarry) {
    if rc == RepoCarry::default() {
        carry.repos.remove(repo);
    } else {
        carry.repos.insert(repo.to_string(), rc);
    }
}

pub fn decide(carry: &Carry, snap: &Snapshot) -> (Carry, Vec<Act>) {
    decide_with(&Policy::default(), carry, snap)
}

/// `decide` with the pinned policy.
pub fn decide_with(policy: &Policy, carry: &Carry, snap: &Snapshot) -> (Carry, Vec<Act>) {
    let (mut next, mut acts) = (carry.clone(), vec![]);
    for (name, repo) in &snap.repos {
        let rc = carry.repos.get(name).cloned().unwrap_or_default();
        let (rc, more) = decide_repo(policy, name, &rc, repo, snap.now_ms);
        store(&mut next, name, rc);
        acts.extend(more);
    }
    if !snap.registry_landed.is_empty() {
        let ids = &snap.registry_landed;
        let home = snap
            .repos
            .keys()
            .next()
            .map(String::as_str)
            .unwrap_or_default();
        acts.push(
            Leg {
                key: format!("clear-landed:{}", ids.join(",")),
                members: ids.iter().map(|i| (i.clone(), String::new())).collect(),
                ..Leg::on(home)
            }
            .act(CLEAR_LANDED),
        );
    }
    (next, acts)
}

/// One repo's tick: each round this task drives is observed lowest first, then the repo may cut
/// a further one. A tick on which one of its rounds finished cuts nothing: the next tick judges
/// the cut on the outcome the finish wrote, as a single round always has. A voided round writes
/// no outcome, so its members are cut again at once.
pub fn decide_repo(
    policy: &Policy,
    name: &str,
    rc: &RepoCarry,
    repo: &Repo,
    now_ms: u64,
) -> (RepoCarry, Vec<Act>) {
    let idle = if rc.live() { State::Idle } else { rc.state };
    let (mut shared, mut live, mut acts, mut ended) =
        (rc.clone(), Vec::<RepoCarry>::new(), vec![], false);
    for round in rc.rounds() {
        let mut m = Machine {
            repo: name,
            rc: shared.holding(&round),
            acts: vec![],
            now_ms,
            below: !live.is_empty(),
        };
        let voided =
            m.voided(repo) || m.outcome_lost() || m.settled(repo) || m.assemble_unsent(repo);
        m.observe(policy, repo);
        acts.extend(m.acts);
        if m.rc.live() {
            live.push(m.rc.round());
        } else {
            ended |= !voided;
        }
        shared = m.rc;
    }
    let mut m = Machine {
        repo: name,
        rc: shared.holding(&RepoCarry {
            state: idle,
            ..RepoCarry::default()
        }),
        acts,
        now_ms,
        below: !live.is_empty(),
    };
    m.lift_moved(repo);
    m.retry_abandons(repo);
    // Before the expiry, which cleans its own and leaves the want looking swept.
    m.sweep_image_trees(repo);
    m.expire_image_builds(policy, repo);
    let lifts = m.rc.pace.pause_lifts;
    if !ended {
        m.cut(policy, repo, &live);
    }
    m.announce_hold(policy, repo, lifts);
    m.announce_unjudged(repo);
    if m.rc.live() {
        let at =
            m.rc.batch
                .as_deref()
                .map_or(live.len(), |batch| place_of(repo, &live, batch));
        live.iter_mut()
            .skip(at)
            .for_each(|above| above.stacked = true);
        live.insert(at, m.rc.round());
    }
    let state = if live.is_empty() { m.rc.state } else { idle };
    let mut rc = RepoCarry::rebuilt(&m.rc, live, state);
    rc.blocked = blocked_of(repo);
    (rc, m.acts)
}

/// Each pool member the cut refuses for an unlanded prerequisite, with the first one it names.
pub fn blocked_of(repo: &Repo) -> BTreeMap<String, String> {
    repo.pool
        .iter()
        .filter_map(|m| {
            m.core(&repo.blockers)
                .blocked_by
                .into_iter()
                .next()
                .map(|dep| (m.id.clone(), dep))
        })
        .collect()
}

/// Where `leg`'s round stands in `rc`: the index among its live rounds of the one the leg
/// belongs to, by batch, round key or unit; a leg naming none belongs to the lowest.
pub fn round_of(rc: &RepoCarry, leg: &Leg) -> Option<usize> {
    let named = !(leg.batch.is_empty() && leg.round_key.is_empty() && leg.unit.is_empty());
    let rounds = rc.rounds();
    if !named {
        return (!rounds.is_empty()).then_some(0);
    }
    rounds.iter().position(|r| {
        (!leg.batch.is_empty() && r.batch.as_deref() == Some(leg.batch.as_str()))
            || (!leg.round_key.is_empty() && r.round_key.as_deref() == Some(leg.round_key.as_str()))
            || (!leg.unit.is_empty() && r.leg.as_deref() == Some(leg.unit.as_str()))
    })
}

/// `rc` with round `at` of its live rounds replaced by what `m` made of it.
pub fn replace_round(rc: &RepoCarry, at: usize, m: &Machine) -> RepoCarry {
    let mut rounds = rc.rounds();
    if m.rc.live() {
        rounds[at] = m.rc.round();
    } else {
        rounds.remove(at);
    }
    let idle = if rounds.is_empty() {
        State::Idle
    } else {
        rc.state
    };
    RepoCarry::rebuilt(&m.rc, rounds, idle)
}

/// The machine's answer to the outcome of one of its own effects, whose input was `leg`.
pub fn on_outcome(
    carry: &Carry,
    effect: &str,
    ok: bool,
    body: &str,
    leg: &Leg,
    now_ms: u64,
) -> (Carry, Vec<Act>) {
    let mut next = carry.clone();
    let rc = carry.repos.get(&leg.repo).cloned().unwrap_or_default();
    if effect == NOTE_LEFT_OUT {
        if !ok {
            let rc = next.repos.entry(leg.repo.clone()).or_default();
            if leg.append {
                forget_notes(&mut rc.conflict_noted, &leg.why);
            } else {
                rc.left_noted.clear();
            }
        }
        return (next, vec![]);
    }
    if effect == SETTLE_UNCHANGED {
        // The member is still in the pool and its cut is held: cut again, so it is asked again.
        if !ok {
            eprintln!("{NAME} {}: {} not settled, tried again: {body}", leg.repo, leg.bead);
            if let Some(rc) = next.repos.get_mut(&leg.repo) {
                rc.held_keys.retain(|k| *k != leg.round_key);
                if *rc == RepoCarry::default() {
                    next.repos.remove(&leg.repo);
                }
            }
        }
        return (next, vec![]);
    }
    if effect == PAUSE_ALARM || effect == PAUSE_CLEAR {
        let Some(rc) = next.repos.get_mut(&leg.repo) else {
            return (next, vec![]);
        };
        if !ok {
            eprintln!(
                "{NAME} {}: {effect} failed, tried again on the next tick: {body}",
                leg.repo
            );
        }
        if effect == PAUSE_ALARM && !ok {
            if let Some(alarm) = rc.pause_alarm.as_mut().filter(|a| a.key == leg.key) {
                alarm.undelivered = true;
            }
            if let Some(alarm) = rc.unjudged_alarm.as_mut().filter(|a| a.key == leg.key) {
                alarm.undelivered = true;
            }
        } else if effect == PAUSE_CLEAR
            && ok
            && rc.unjudged_alarm.as_ref().is_some_and(|a| a.key == leg.why)
        {
            rc.unjudged_alarm = None;
            if *rc == RepoCarry::default() {
                next.repos.remove(&leg.repo);
            }
        } else if effect == PAUSE_CLEAR
            && ok
            && rc.pause_alarm.as_ref().is_some_and(|a| a.key == leg.why)
        {
            rc.pause_alarm = None;
            if *rc == RepoCarry::default() {
                next.repos.remove(&leg.repo);
            }
        }
        return (next, vec![]);
    }
    if effect == ABANDON {
        let rc = next.repos.entry(leg.repo.clone()).or_default();
        let at = rc.owed_abandons.iter().position(|o| o.leg.batch == leg.batch);
        let tries = at.map_or(0, |i| rc.owed_abandons.remove(i).tries) + 1;
        if !ok {
            eprintln!(
                "{NAME} {}: abandon of round {} did not end it (attempt {tries} of {LAND_ATTEMPTS}): {body}",
                leg.repo, leg.batch
            );
            rc.owed_abandons.push(OwedAbandon {
                leg: leg.clone(),
                tries,
                at_ms: now_ms,
            });
            let excess = rc.owed_abandons.len().saturating_sub(RELEASE_REFUSED_KEPT);
            rc.owed_abandons.drain(..excess);
        } else if *rc == RepoCarry::default() {
            next.repos.remove(&leg.repo);
        }
        return (next, vec![]);
    }
    if effect == STOP_SCOPES {
        if !ok {
            eprintln!(
                "{NAME} {}: the stopped leg's scopes did not all end: {body}",
                leg.repo
            );
        }
        return (next, vec![]);
    }
    if effect == IMAGE_CLEAN {
        if !ok {
            eprintln!("{NAME} {}: the checkout of image {} was not removed; a later tick's sweep retries it: {body}", leg.repo, leg.image);
        }
        return (next, vec![]);
    }
    if effect == IMAGE_BUILD {
        let mut m = Machine {
            repo: &leg.repo,
            rc,
            acts: vec![],
            now_ms,
            below: false,
        };
        let Some(want) =
            m.rc.images
                .get(&leg.image)
                .filter(|w| w.unit.as_deref() == Some(leg.unit.as_str()))
        else {
            return (next, vec![]);
        };
        if !ok && body == task_names::LOST_AT_RESTART {
            m.acts
                .push(image_leg(&leg.repo, &leg.image, want).act(IMAGE_BUILD));
        } else if !ok {
            m.acts.push(image_clean(&leg.repo, &leg.image));
            let how = format!("the build did not start: {body}");
            m.image_failed(&leg.image, ImageFail::Harness, &how, &how);
        }
        store(&mut next, &leg.repo, m.rc);
        return (next, m.acts);
    }
    let Some(at) = round_of(&rc, leg) else {
        return (next, vec![]);
    };
    let mut m = Machine {
        repo: &leg.repo,
        rc: rc.holding(&rc.rounds()[at]),
        acts: vec![],
        now_ms,
        below: at > 0,
    };
    m.outcome(effect, ok, body, leg);
    let acts = std::mem::take(&mut m.acts);
    store(&mut next, &leg.repo, replace_round(&rc, at, &m));
    (next, acts)
}

/// The machine's answer to the end of one of its own legs, delivered on this task's stream: the
/// repo whose carried leg it is moves at once. A run that is no carried leg changes nothing.
pub fn on_ran(carry: &Carry, ran: &UnitRan, now_ms: u64) -> Option<(Carry, Vec<Act>)> {
    on_ran_with(carry, ran, &RanOutput::default(), now_ms)
}

/// [`on_ran`] with what the leg wrote (its `unit.ran`'s captured stdout tail): the attribution
/// and certify legs are judged by their own lines.
pub fn on_ran_with(
    carry: &Carry,
    ran: &UnitRan,
    out: &RanOutput,
    now_ms: u64,
) -> Option<(Carry, Vec<Act>)> {
    on_ran_seeing(carry, ran, out, now_ms, &|_, _| None::<Round>)
}

/// [`on_ran_with`] that first reads the round's record as of now (`round_of(repo, batch)`): a step
/// started for another head is replaced whatever the carried head last said, unless the batcher's
/// own eject moved the head, in which case the attribution's outcome is applied at the new head.
pub fn on_ran_seeing<R: Into<Round>>(
    carry: &Carry,
    ran: &UnitRan,
    out: &RanOutput,
    now_ms: u64,
    round_of: &dyn Fn(&str, &str) -> Option<R>,
) -> Option<(Carry, Vec<Act>)> {
    let key = ran.key_for(NAME)?;
    if let Some((repo, tag)) = image_of_key(&key) {
        return Some(image_ran(carry, repo, tag, ran.exit, out, now_ms));
    }
    let (repo, rc, at) = carry.repos.iter().find_map(|(repo, rc)| {
        let at = rc.rounds().iter().position(|r| {
            r.leg.as_deref() == Some(key.as_str())
                && matches!(
                    r.state,
                    State::Corpus | State::Attributing | State::Certifying
                )
        })?;
        Some((repo, rc, at))
    })?;
    let held = &rc.rounds()[at];
    let seen: Option<Round> = held
        .batch
        .as_deref()
        .and_then(|b| round_of(repo, b))
        .map(Into::into)
        .filter(|r| !r.head.is_empty());
    let current = seen
        .as_ref()
        .map_or_else(|| held.head.clone(), |r| r.head.clone());
    let rebuilt =
        !held.certify_head.is_empty() && held.leg_head == held.certify_head && current == held.head;
    let moved =
        !current.is_empty() && !held.leg_head.is_empty() && current != held.leg_head && !rebuilt;
    let own_eject = moved
        && held.state == State::Attributing
        && seen
            .as_ref()
            .is_some_and(|open| lost_only_to_batcher(&held.members, open));
    if moved && !own_eject {
        eprintln!("{NAME} {repo}: step {key} was started for head {} and the round is at {current}: its result is discarded", held.leg_head);
        return None;
    }
    let mut next = carry.clone();
    let mut m = Machine {
        repo,
        rc: rc.holding(&rc.rounds()[at]),
        acts: vec![],
        now_ms,
        below: at > 0,
    };
    if own_eject {
        m.rc.head = current.clone();
        m.rc.leg_head = current.clone();
        m.rc.certify_head = current;
    }
    let said = said_by(out);
    // The identity of an unjudged round is of the members it still held.
    if let (Some(open), Some(Attribution::Faulted(_))) = (&seen, Attribution::parse(&said)) {
        m.rc.members.retain(|(id, _)| !open.ejected.contains(id));
    }
    let recorded = m.rc.no_outcome.clone();
    m.leg_ended_with(ran.exit, &said);
    if let Some(open) = seen.as_ref().filter(|_| m.rc.no_outcome != recorded) {
        m.no_outcome_as_listed(open);
    }
    let acts = std::mem::take(&mut m.acts);
    store(&mut next, repo, replace_round(rc, at, &m));
    Some((next, acts))
}

pub fn said_by(out: &RanOutput) -> String {
    [out.stdout_tail.as_deref(), out.stderr_tail.as_deref()]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// An image build ended: its checkout goes whether or not a refusal still waits on it.
pub fn image_ran(
    carry: &Carry,
    repo: &str,
    tag: &str,
    exit: Exit,
    out: &RanOutput,
    now_ms: u64,
) -> (Carry, Vec<Act>) {
    let mut next = carry.clone();
    let mut m = Machine {
        repo,
        rc: carry.repos.get(repo).cloned().unwrap_or_default(),
        acts: vec![image_clean(repo, tag)],
        now_ms,
        below: false,
    };
    if m.rc.images.get(tag).is_some_and(|w| w.unit.is_some()) {
        if green(exit) {
            if let Some(want) = m.rc.images.get_mut(tag) {
                want.unit = None;
                want.at_ms = now_ms;
            }
        } else {
            let said = said_by(out);
            m.image_failed(
                tag,
                ImageFail::Exit,
                &format!(
                    "{exit:?}, last output: {}",
                    said.lines().last().unwrap_or("none")
                ),
                &said,
            );
        }
        store(&mut next, repo, m.rc);
    }
    (next, m.acts)
}

/// The `ROUND-FAULT:` line in a setup-faulted certify's output, whole.
fn setup_fault_line_of(out: &str) -> String {
    out.lines()
        .find(|l| l.starts_with(round_codes::ROUND_FAULT_PREFIX))
        .map_or_else(
            || "ROUND-FAULT: (the pass named no line)".to_string(),
            |l| l.trim_end().to_string(),
        )
}

/// What a round parked on a setup fault says: the `ROUND-FAULT:` line whole, then what was done.
pub fn setup_fault_parked(line: &str, batch: &str, passes: u32) -> String {
    format!("{line}\nthe pass of {batch} faulted in its setup before any suite or test phase ran, {passes} times running; the round is parked open for the orphan re-drive and no member is charged")
}
