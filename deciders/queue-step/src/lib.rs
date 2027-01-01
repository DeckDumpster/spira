//! What `queue.step` decides: land a green batch, judge a red one, reconcile a closed one,
//! escalate a faulted one. Store reads arrive as declared facts; the registry, files and git are
//! the observe's answer and the forge is the forge read's, so the decision is made from what they
//! printed, the carry and the turn's time.

use std::collections::BTreeMap;

use decider::{
    Arg, Ask, Asked, Decider, Decision, Effect, Event, ForgeKind, Input, Outcome as Answer,
    Request, Root, Row, Values, Watch,
};
use serde::{Deserialize, Serialize};
pub use task_names::{Act, CUT_WANTED, PUBLISH_WANTED};
use task_names::{EventKindTag, BATCHER_LOCAL_STREAM};
use unit_model::{Exit, UnitFacts, UnitHandle, UnitRan, UnitState, UNIT_FACTS, UNIT_RAN};

mod flip;
pub mod told;
pub mod watched;

pub use flip::{
    flip_hold, plan_forge, pr_state_of, settle_forge, CheckRead, FlipRecord, ForgePlan, Reads,
};
use told::Told;
use watched::{Standing, Watched};

pub const WATCH_PUBLISH: &str = decider::PUBLISH;
pub const STREAM: &str = "task.queue.step";
pub const BATCHER_FORGE_STREAM: &str = "task.batcher.forge";
pub const PUBLISH_STREAM: &str = "task.publish";
/// The most a carried state may weigh, as the scheduler's row allows.
pub const CARRY_BYTES: usize = 48 * 1024;
pub const NAME: &str = "queue.step";
pub const TICK: EventKindTag = "queue.step.tick";
pub const STATE: EventKindTag = "queue.step.state";
pub const OBSERVE: &str = "queue.step.observe";
/// The forge reads the decider planned for the open batches and publish records.
pub const FORGE_READ: &str = "queue.step.forge_read";
pub const PUSH: &str = "queue.step.push";
pub const LAND: &str = "queue.step.land";
pub const CLOSE_BEAD: &str = "queue.step.close_bead";
pub const PR_CLOSE: &str = "queue.step.pr_close";
pub const CANCEL_RUNS: &str = "queue.step.cancel_runs";
pub const RERUN: &str = "queue.step.rerun";
/// Starts CI on a batch branch whose forge listed no run.
pub const DISPATCH: &str = "queue.step.dispatch";
pub const JUDGEMENT: &str = "queue.step.judgement";
pub const EJECT: &str = "queue.step.eject";
pub const RECONCILE: &str = "queue.step.reconcile";
pub const SWEEP: &str = "queue.step.sweep";
/// The push's answer when the remote land ref already held the sealed head: no refusal to tell.
pub const LANDED_ELSEWHERE: &str = r#"{"landed_elsewhere":true}"#;
pub const NOTIFY: &str = "queue.step.notify";
pub const RECORD: &str = "queue.step.record";
/// Publishes `pr/<repo>/<n>` for a batch PR this task read, stamped `queue.step`.
pub const PR_TOPIC: &str = "queue.step.pr_topic";

/// The watch row a forge batch held for its owner stands on, by repo.
pub const HELD_ROW: &str = "queue-held";

pub const CADENCE_MS: u64 = 120_000;
pub const OBSERVE_DEADLINE_MS: u64 = 30_000;
/// The actor `queue verdict` takes when the leg names none.
const VERDICT_LEG_ACTOR: &str = "verdict";
/// A judgement or settling leg's cap (the contract's unverified 600 s): none has a `unit.ran` by then, it is over.
pub const JUDGEMENT_CAP_MS: u64 = 600_000;
/// How long the reconciler has to record a pushed batch's landing: eight times the slowest on record.
pub const LAND_DEADLINE_MS: u64 = 600_000;

pub const ACTS: &[(&str, u64)] = &[
    (PUSH, 60_000),
    (LAND, 5_000),
    (CLOSE_BEAD, 5_000),
    (PR_CLOSE, 30_000),
    (CANCEL_RUNS, 30_000),
    (RERUN, 30_000),
    (DISPATCH, 30_000),
    (JUDGEMENT, 10_000),
    (EJECT, 10_000),
    (RECONCILE, 10_000),
    (SWEEP, 10_000),
    (NOTIFY, 5_000),
    (RECORD, 2_000),
    (PR_TOPIC, 10_000),
    (WATCH_PUBLISH, 10_000),
];
pub const EMITS: &[EventKindTag] = &[CUT_WANTED, PUBLISH_WANTED];
/// Hand-offs that wake it at once, besides its tick: batcher.forge left a batch to settle.
pub const WAKES: &[EventKindTag] = &["batch.settle_wanted"];
pub const EFFECTS: &[&str] = &[
    UNIT_FACTS,
    OBSERVE,
    FORGE_READ,
    PUSH,
    LAND,
    decider::STORE_CALL,
    PR_CLOSE,
    CANCEL_RUNS,
    RERUN,
    DISPATCH,
    JUDGEMENT,
    EJECT,
    RECONCILE,
    SWEEP,
    NOTIFY,
    RECORD,
    WATCH_PUBLISH,
    PR_TOPIC,
];
pub const KEYS: &[&str] = &[
    "SPIRA_QUEUE_CI_MAXSEC",
    "SPIRA_QUEUE_CI_IDLE_SEC",
    "SPIRA_QUEUE_INFRA_RETRIES",
    "SPIRA_QUEUE_LOCK_WAIT",
    "SPIRA_QUEUE_LOCK_STARVE_MAX",
    "SPIRA_QUEUE_CAPACITY_BACKOFF_MIN",
    "SPIRA_QUEUE_CAPACITY_BACKOFF_MAX",
    "SPIRA_QUEUE_WAIT_ACT_SEC",
    "SPIRA_BATCHER_ENABLE",
    "SPIRA_FORGE",
    "SPIRA_QUEUE_DIR",
    "SPIRA_MENDER_LABEL",
    "SPIRA_RED_TRACKER_LABEL",
    "SPIRA_INCIDENT_PRIORITY",
    "SPIRA_PUBLISH_RED_PRIORITY",
    "SPIRA_PUBLISH_RED_ESCALATE_AFTER",
    "SPIRA_MAIL_SESSION_MAILBOX",
    "SPIRA_LC_TIMEOUT",
];
/// Read by the queue's own verbs when a leg runs one, never by this task; `BD_TIMEOUT` is gone
/// with bd (the task's store writes ride `spira-lc`'s socket).
pub const UNREGISTERED: &[&str] = &["SPIRA_REAP_TIMEOUT", "SPIRA_QUEUE_ACTOR"];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenBatch {
    pub id: String,
    pub version: u64,
    pub pr: Option<u64>,
    pub branch: String,
    /// The head the batch was sealed at.
    pub sealed_head: String,
    pub members: Vec<String>,
    /// The batch was opened by the batcher (red goes to its mender), not by the Concierge.
    pub batcher_owned: bool,
    /// The forge's auto-merge is armed on the PR: its merge lands the batch, not the queue's push.
    #[serde(default)]
    pub armed: bool,
    pub owner: String,
    /// When the batch was opened, in seconds; 0 when its record names none.
    #[serde(default)]
    pub opened_s: u64,
    #[serde(default)]
    pub flip: Flip,
    /// The record carries `mender`, in either mode.
    #[serde(default)]
    pub judged: bool,
    /// The mender beads the record names; empty when it names none.
    #[serde(default)]
    pub judgement: String,
    /// The failing checks of the PR's CI as the forge last said them; empty unless it is red, and when the check was held rather than read.
    #[serde(default)]
    pub fail: String,
}

/// What the flip rerun asks of this task for an open forge batch (queue/DESIGN-verdict.md §2.2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Flip {
    #[default]
    No,
    /// The queue's verdict pass owns this check: it reruns, files the fix beads, judges.
    VerdictPass,
    /// The verdict pass already judged this red.
    Judged,
}

fn carried(body: &str) -> Result<Carry, String> {
    if body.is_empty() {
        return Ok(Carry::default());
    }
    serde_json::from_str(body).map_err(|e| e.to_string())
}

/// Each repository whose batch's check has concluded, with the start of what it now waits on.
pub fn concluded(body: &str) -> Result<Vec<(String, u64)>, String> {
    Ok(carried(body)?
        .repos
        .into_iter()
        .filter(|(_, rc)| matches!(rc.last_check, Check::Green | Check::Red))
        .map(|(repo, rc)| (repo, rc.waiting.map_or(0, |w| w.since_ms)))
        .collect())
}

/// The waits a carried body holds, one per waiting repository with its name; a body that does not
/// parse is an error naming why.
pub fn waits(body: &str) -> Result<Vec<(String, Waiting)>, String> {
    Ok(carried(body)?
        .repos
        .into_iter()
        .filter_map(|(repo, rc)| Some((repo, rc.waiting?)))
        .collect())
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishRec {
    pub pr: u64,
    pub head: String,
    pub branch: String,
}

/// `normalize_status` of the forge check.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Check {
    #[default]
    None,
    Pending,
    Green,
    Red,
    HarnessFault,
}

impl Check {
    /// `check-status`'s first line, through `normalize_status`.
    pub fn of(status: &str) -> Check {
        match normalize_status(status.lines().next().unwrap_or("").trim()) {
            "pending" => Check::Pending,
            "green" => Check::Green,
            "red" => Check::Red,
            "harness_fault" => Check::HarnessFault,
            _ => Check::None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrState {
    #[default]
    None,
    Open,
    Closed,
    Merged,
}

fn missing_workflow_of(status: Option<&str>) -> Option<String> {
    status?
        .lines()
        .find_map(|l| l.strip_prefix("missing-workflow: "))
        .map(str::to_string)
}

/// What a pending check's answer and its run say of whether CI has started.
pub fn pending_of(status: Option<&str>, run: Option<RunRead>) -> Pending {
    let no_run = status.is_some_and(|s| s.lines().any(|l| l.starts_with("no-run: ")));
    match run {
        Some(run) if !no_run => Pending::Run(run),
        _ if no_run => Pending::NoRun,
        _ => Pending::ListFailed,
    }
}

/// What the forge said of a pending check's CI run.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pending {
    /// The run listing failed, so the check says nothing of whether a run exists.
    #[default]
    ListFailed,
    /// The run listing succeeded and was empty.
    NoRun,
    Run(RunRead),
}

/// A CI run that has not concluded, as the forge reports it; times are seconds since the epoch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRead {
    pub id: String,
    pub started: Option<u64>,
    pub last_activity: Option<u64>,
    /// The workflow's own declared timeout, seconds; 0 when it declares none.
    #[serde(default)]
    pub timeout_sec: u64,
}

/// The forge-batch waits the queue acts on and the series `spira_forge_batch_wait_since` names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitKind {
    CiNotStarted,
    CiRun,
    AutoMerge,
    /// A hand's CI run: nothing the queue bounds or acts on.
    HandCiRun,
}

impl WaitKind {
    pub fn label(self) -> &'static str {
        match self {
            WaitKind::CiNotStarted => "ci_not_started",
            WaitKind::CiRun => "ci_run",
            WaitKind::AutoMerge => "auto_merge",
            WaitKind::HandCiRun => "hand_ci_run",
        }
    }
}

impl Repo {
    /// The observe read the judgement the batch's record names as ended.
    fn mender_ended_for(&self, b: &OpenBatch) -> bool {
        !b.judgement.is_empty() && self.mender_ended == b.judgement
    }
}

/// One repository in `queue` or `queue.local` mode.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repo {
    /// `queue` or `queue.local`.
    pub mode: String,
    pub lc_ok: bool,
    pub open_batch: Option<OpenBatch>,
    pub publish_rec: Option<PublishRec>,
    pub publish_check: Check,
    pub pr_state: PrState,
    pub check: Check,
    /// What a pending check leaves of its run: none listed, the listing failed, or the run.
    #[serde(default)]
    pub pending: Pending,
    /// The workflow the batch's check is read by, when the repository has none of that name.
    #[serde(default)]
    pub missing_workflow: Option<String>,
    pub base_sha: String,
    /// The base the batch was sealed on; differing from `base_sha` is a moved base.
    pub sealed_base: Option<String>,
    pub lock_skips: u32,
    pub provisional_reds: Vec<String>,
    /// The mender beads the observe read terminal on their lifecycle rows; empty while it is live or unreadable.
    #[serde(default)]
    pub mender_ended: String,
    /// What the leg of an ended mender reads of the batch's members, and the program that runs it.
    #[serde(default)]
    pub mended_inputs: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub repos: BTreeMap<String, Repo>,
    /// The world is RUNNING; otherwise every repo's pass refuses.
    pub world_running: bool,
    /// The batch machine is on the control store; `batch sweep` refuses otherwise.
    #[serde(default)]
    pub batches_on_store: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum State {
    #[default]
    Idle,
    Observing,
    Settling,
    Pushing,
    Landing,
    Judging,
    Cutting,
    Publishing,
    Waiting,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    Tick,
    NoBatchNoPublish,
    CheckPending,
    CheckGreenSealedBaseUnmoved,
    CheckGreenBaseMoved,
    CheckRedBatcherOwned,
    CheckHarnessFault,
    PrClosedOrMerged,
    /// The flip rerun hands this check to the queue's verdict pass.
    FlipDue,
    /// A batcher-owned record on the store with no PR: a `batch open` cut short.
    OpeningNoPr,
    EffectSucceeded,
    EffectFailed,
    JudgementRanOk,
    JudgementRanFailed,
    Outcome,
    /// The re-run's own outcome: what it comes to is the same batch's later check.
    RerunAnswered,
    EmittedLocal,
    EmittedForge,
    Emitted,
    /// `unit.ran` of any unit.
    UnitRan,
    /// The snapshot asks nothing of this pass: a refused, settled, foreign-owned or unchecked
    /// batch (not in the contract's table, which gives `Observing` no quiet exit).
    Nothing,
}

pub static TABLE: &[(State, Trigger, State)] = &[
    (State::Idle, Trigger::Tick, State::Observing),
    (State::Observing, Trigger::NoBatchNoPublish, State::Cutting),
    (State::Observing, Trigger::CheckPending, State::Waiting),
    (
        State::Observing,
        Trigger::CheckGreenSealedBaseUnmoved,
        State::Pushing,
    ),
    (
        State::Observing,
        Trigger::CheckGreenBaseMoved,
        State::Settling,
    ),
    (
        State::Observing,
        Trigger::CheckRedBatcherOwned,
        State::Judging,
    ),
    (
        State::Observing,
        Trigger::CheckHarnessFault,
        State::Settling,
    ),
    (State::Observing, Trigger::PrClosedOrMerged, State::Settling),
    // Never settled: the batch stays open and the next tick observes it again.
    (State::Observing, Trigger::FlipDue, State::Waiting),
    // Never settled either: a sweep inside the lease TTL leaves the record for a later one.
    (State::Observing, Trigger::OpeningNoPr, State::Waiting),
    (State::Observing, Trigger::Nothing, State::Idle),
    (State::Pushing, Trigger::EffectSucceeded, State::Landing),
    (State::Pushing, Trigger::EffectFailed, State::Idle),
    (State::Landing, Trigger::EffectSucceeded, State::Cutting),
    // Not in the contract's table, which gives a refused land no exit: the store said no.
    (State::Landing, Trigger::EffectFailed, State::Idle),
    (State::Judging, Trigger::JudgementRanOk, State::Cutting),
    (State::Judging, Trigger::JudgementRanFailed, State::Idle),
    (State::Settling, Trigger::Outcome, State::Cutting),
    (State::Settling, Trigger::RerunAnswered, State::Idle),
    // The settling leg failed: the batch is not settled.
    (State::Settling, Trigger::EffectFailed, State::Idle),
    (State::Cutting, Trigger::EmittedLocal, State::Publishing),
    (State::Cutting, Trigger::EmittedForge, State::Idle),
    (State::Publishing, Trigger::Emitted, State::Idle),
    (State::Waiting, Trigger::Tick, State::Observing),
];

/// Carried per repo, replacing the `lock-skips`, `publish-fault-retries`, `publish-red-streak`
/// and `publish-missing-workflow` files.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoCarry {
    pub state: State,
    pub lock_skips: u32,
    /// Harness-fault re-runs asked for the batch named in `fault_batch`.
    pub fault_retries: u32,
    pub red_streak: u32,
    pub alarmed_head: Option<String>,
    /// The check last recorded, so `Waiting` records only on change.
    pub last_check: Check,
    /// The publish PR and the red or untested check `publish` was last woken for.
    #[serde(default)]
    pub publish_told: Option<(u64, Check)>,
    /// The batch this machine is acting on, as `id:version`, and the last one it settled (landed,
    /// reconciled, swept or told): a settled batch the projection still shows is not acted on twice.
    #[serde(default)]
    pub batch: Option<String>,
    #[serde(default)]
    pub settled: Option<String>,
    /// The batch whose PR last read merged or closed, as `id:version`, and what it read: the probe
    /// reads the forge no more for it.
    #[serde(default)]
    pub ended: Option<String>,
    #[serde(default)]
    pub ended_state: PrState,
    /// The judgement or settling leg's unit key and when it started.
    #[serde(default)]
    pub leg: Option<String>,
    #[serde(default)]
    pub leg_at_ms: u64,
    /// The batch that last leg was for, as `id:version`; kept after the leg ends to space the next.
    #[serde(default)]
    pub leg_batch: Option<String>,
    /// The sealed head whose unmapped CI workflow was already mailed.
    #[serde(default)]
    pub missing_workflow_told: Option<String>,
    /// The batch whose harness fault was last acted on, and when.
    #[serde(default)]
    pub fault_batch: Option<String>,
    #[serde(default)]
    pub fault_at_ms: u64,
    /// The settling legs of one batch that failed in a row.
    #[serde(default)]
    pub leg_retry: Option<LegRetry>,
    /// The base the judged or settling batch was read on, for the cut its green leg wants.
    #[serde(default)]
    pub base: String,
    /// The repo's mode when the leg started (`queue.local` cuts and publishes, a forge repo cuts).
    #[serde(default)]
    pub mode: String,
    /// The `pr/<repo>/<n>` states this task has published for the repo's batch PRs.
    #[serde(default)]
    pub told: Told,
    /// The batch whose failed judgement was told, so its re-driven legs mail no more.
    #[serde(default)]
    pub failed_said: Option<String>,
    /// The ended judgement the last leg on a batch was driven for, and how it ended.
    #[serde(default)]
    pub driven: Option<Driven>,
    /// What this repo's pass is waiting on outside the scheduler, for the task table.
    #[serde(default)]
    pub waiting: Option<Waiting>,
    /// A batch held for its owner, as `id:version`, and the check it answered: read once, then only its PR's state.
    #[serde(default)]
    pub held_check: Option<(String, Check)>,
    /// The actions taken on the batch's waits, so one is not repeated on unchanged inputs.
    #[serde(default)]
    pub acted: Vec<Acted>,
    /// A push whose land the store refused: told only if the batch is still open by the deadline.
    #[serde(default)]
    pub unlanded: Option<Unlanded>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unlanded {
    /// The batch, as `id:version`.
    pub batch: String,
    pub head: String,
    pub why: String,
    pub since_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegRetry {
    /// The batch, as `id:version`.
    pub batch: String,
    pub failures: u32,
    /// When the next leg is due; none once the retries are spent, and the next wake runs it.
    pub at_ms: Option<u64>,
}

/// An action the queue took on a wait of a batch, and when.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Acted {
    /// The batch, as `id:version`.
    pub batch: String,
    pub kind: WaitKind,
    /// The run the action was taken on; empty for a wait that has none.
    #[serde(default)]
    pub run: String,
    pub at_ms: u64,
}

/// A verdict leg driven because a batch's judgement ended: the identity it ran under and its result.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Driven {
    /// The batch, as `id:version`.
    pub batch: String,
    pub judgement: String,
    /// The hash of [`Repo::mended_inputs`] the leg was started on.
    #[serde(default)]
    pub inputs: String,
    /// The leg's unit key.
    pub leg: String,
    /// The leg ended red, or never started.
    #[serde(default)]
    pub failed: bool,
}

/// An outside wait as the carry holds it; `since_ms` stays while the rest of it holds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    pub on: String,
    pub id: String,
    pub pr: Option<u64>,
    pub owner: String,
    pub since_ms: u64,
    pub ends_by: String,
    /// Which forge-batch wait this is; none for any other.
    #[serde(default)]
    pub kind: Option<WaitKind>,
    /// The run a `ci_run` wait is on.
    #[serde(default)]
    pub run: String,
    /// The next look this wait arms, from a fact of the wait.
    #[serde(default)]
    pub look_ms: Option<u64>,
    /// Re-reads of a failed run listing so far, and the last one's time.
    #[serde(default)]
    pub reads: u32,
    #[serde(default)]
    pub read_at_ms: u64,
}

impl Waiting {
    fn same_wait(&self, o: &Waiting) -> bool {
        (&self.on, &self.id, self.pr, &self.ends_by, self.kind, &self.run)
            == (&o.on, &o.id, o.pr, &o.ends_by, o.kind, &o.run)
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    pub repos: BTreeMap<String, RepoCarry>,
    #[serde(default)]
    pub watch: Watched,
    /// The reads and effects that failed in a row.
    #[serde(default)]
    pub failures: u32,
}

/// Everything one act carries as its input.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub repo: String,
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub batch: String,
    #[serde(default)]
    pub version: u64,
    #[serde(default)]
    pub pr: Option<u64>,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub head: String,
    #[serde(default)]
    pub members: Vec<String>,
    #[serde(default)]
    pub bead: String,
    /// RECORD's file under `queue/<repo>/`, NOTIFY's subject.
    #[serde(default)]
    pub subject: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub unit: String,
    /// NOTIFY: the mail is about a verdict pass, so it names what that pass refused.
    #[serde(default)]
    pub about_verdict: bool,
    /// The act is the queue settling a green batch the forge was asked to merge: it sends no mail.
    #[serde(default)]
    pub armed: bool,
}

impl Step {
    fn on(repo: &str, mode: &str) -> Step {
        Step {
            repo: repo.into(),
            mode: mode.into(),
            ..Step::default()
        }
    }

    fn act(&self, effect: &str) -> Act {
        Act::new(effect, self.key.clone())
            .with_input(serde_json::to_string(self).unwrap_or_default())
    }
}

fn reconcile_unit(batch: &str) -> String {
    format!("reconcile.{batch}")
}

fn sweep_unit(repo: &str, at_ms: u64) -> String {
    format!("sweep.{repo}.{at_ms}")
}

/// The judgement leg: the queue's verdict pass owns every kind of red.
pub fn verdict_leg_argv(bin: String, repo: &str) -> Vec<String> {
    vec![bin, "verdict".into(), repo.into()]
}

/// The pinned values `decide` reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Policy {
    pub infra_retries: u64,
    /// `SPIRA_QUEUE_CI_MAXSEC`, seconds.
    pub ci_maxsec: u64,
    /// `SPIRA_QUEUE_CI_IDLE_SEC`, seconds.
    pub ci_idle_sec: u64,
    /// `SPIRA_QUEUE_WAIT_ACT_SEC`, in milliseconds.
    pub wait_act_ms: u64,
}

impl Default for Policy {
    /// The registered defaults (`spira/conf.d`).
    fn default() -> Self {
        Policy {
            infra_retries: 2,
            ci_maxsec: 3600,
            ci_idle_sec: 600,
            wait_act_ms: 120_000,
        }
    }
}

impl Policy {
    pub fn pinned(pinned: &BTreeMap<String, String>) -> Policy {
        let number = |key: &str, default: u64| {
            pinned
                .get(key)
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(default)
        };
        let default = Policy::default();
        Policy {
            infra_retries: number("SPIRA_QUEUE_INFRA_RETRIES", default.infra_retries),
            ci_maxsec: number("SPIRA_QUEUE_CI_MAXSEC", default.ci_maxsec),
            ci_idle_sec: number("SPIRA_QUEUE_CI_IDLE_SEC", default.ci_idle_sec),
            wait_act_ms: number("SPIRA_QUEUE_WAIT_ACT_SEC", default.wait_act_ms / 1000)
                .saturating_mul(1000),
        }
    }
}

pub fn step(state: State, event: Trigger) -> Result<State, String> {
    table_step(NAME, TABLE, state, event)
}

fn inputs_of(repo: &Repo) -> String {
    format!("{:016x}", fnv1a(&repo.mended_inputs))
}

fn id_of(b: &OpenBatch) -> String {
    format!("{}:{}", b.id, b.version)
}

struct Machine<'a> {
    repo: &'a str,
    mode: String,
    rc: RepoCarry,
    acts: Vec<Act>,
    now_ms: u64,
    wait: Option<Waiting>,
}

impl Machine<'_> {
    fn go(&mut self, on: Trigger) -> bool {
        step(self.rc.state, on).map(|to| self.rc.state = to).is_ok()
    }

    /// The topic of PR `pr` in `state`, unless it was told already.
    fn say(&mut self, pr: u64, state: &str, fail: &str) {
        let said = self
            .rc
            .told
            .say(self.repo, pr, state, "", fail, self.now_ms / 1000);
        self.acts
            .extend(said.map(|topics| told::act(PR_TOPIC, &topics)));
    }

    /// The open batch's PR as the forge showed it: its checks' state while open, and how it ended.
    fn say_batch(&mut self, repo: &Repo) {
        let Some((b, pr)) = repo.open_batch.as_ref().and_then(|b| Some((b, b.pr?))) else {
            self.rc.told.forget_open_except(0);
            return;
        };
        self.rc.told.forget_open_except(pr);
        match repo.pr_state {
            PrState::Merged => self.say(pr, told::MERGED, ""),
            PrState::Closed => self.say(pr, told::CLOSED, ""),
            PrState::Open => {
                let check = match repo.check {
                    Check::Red => "red",
                    Check::Green => "green",
                    _ => "",
                };
                self.say(pr, told::open_state(check), &b.fail);
            }
            PrState::None => {}
        }
    }

    /// Whether this batch was last driven at `at_ms` too recently: a settle wake comes far sooner than the cadence.
    fn too_soon(&self, last: &Option<String>, at_ms: u64) -> bool {
        *last == self.rc.batch && self.now_ms.saturating_sub(at_ms) < CADENCE_MS
    }

    fn step_of(&self) -> Step {
        let (batch, version) = self
            .rc
            .batch
            .as_deref()
            .and_then(|b| b.rsplit_once(':'))
            .map_or((String::new(), 0), |(b, v)| {
                (b.to_string(), v.parse().unwrap_or(0))
            });
        Step {
            batch,
            version,
            ..Step::on(self.repo, &self.mode)
        }
    }

    fn notify(&mut self, subject: String, body: String, head: &str) {
        let step = self.note(subject, body, head);
        self.acts.push(step.act(NOTIFY));
    }

    fn note(&self, subject: String, body: String, head: &str) -> Step {
        Step {
            key: format!("{}/{subject}/{head}", self.repo),
            subject,
            body,
            head: head.into(),
            ..self.step_of()
        }
    }

    /// The batch is done with: it is not acted on again.
    fn settle(&mut self) {
        self.rc.settled = self.rc.batch.take().or(self.rc.settled.take());
        self.rc.leg = None;
    }

    /// The batch may still be open: the next observe reads it again.
    fn release(&mut self) {
        self.rc.batch = None;
        self.rc.leg = None;
    }

    /// `Cutting` and on: a cut is wanted, and a local repo's publish after it.
    fn cut(&mut self, base: &str) {
        let input = serde_json::json!({ "repo": self.repo, "mode": self.mode }).to_string();
        self.acts.push(
            Act::new(CUT_WANTED, format!("{}/{}", self.repo, self.now_ms))
                .with_input(input.clone()),
        );
        if self.mode == "queue.local" {
            self.go(Trigger::EmittedLocal);
            self.acts
                .push(Act::new(PUBLISH_WANTED, format!("{}/{base}", self.repo)).with_input(input));
            self.go(Trigger::Emitted);
        } else {
            self.go(Trigger::EmittedForge);
        }
    }

    fn judgement_failed(&mut self, cause: &str) {
        self.go(Trigger::JudgementRanFailed);
        let b = self.step_of();
        let leg = self.rc.leg.clone();
        let driven = self
            .rc
            .driven
            .as_mut()
            .filter(|d| leg.as_deref() == Some(d.leg.as_str()));
        let (said, why) = match driven {
            Some(d) => {
                d.failed = true;
                let unit = UnitHandle::of(NAME, &d.leg).map_or_else(|_| d.leg.clone(), |h| h.name);
                (
                    format!("{}/{}", d.batch, d.judgement),
                    format!(
                        "the queue's verdict pass on batch {} after judgement {} ended {cause}; it is run again when a member's branch or row, or the release, changes — the refusal is in the log of unit {unit}; to run it now, `queue verdict {}`",
                        b.batch, d.judgement, self.repo
                    ),
                )
            }
            None => (
                self.rc.batch.clone().unwrap_or_default(),
                format!("the queue's verdict pass on a red batch {cause}; the next tick drives it again"),
            ),
        };
        // The engine refuses a repeated key only while the first is in flight.
        if self.rc.failed_said.as_deref() != Some(said.as_str()) {
            let step = Step {
                about_verdict: true,
                ..self.note(format!("judgement for {} failed", b.batch), why, &b.batch)
            };
            self.acts.push(step.act(NOTIFY));
            self.rc.failed_said = Some(said);
        }
        // Never settled: a still-red batch must be driven again.
        self.release();
        self.rc.base.clear();
        self.rc.mode.clear();
    }

    /// Starts the leg that settles the batch: it is settled only once that unit ends well.
    fn settle_by(&mut self, effect: &str, unit: String, key: String, at: Step) {
        self.rc.leg = Some(unit.clone());
        self.rc.leg_at_ms = self.now_ms;
        self.rc.leg_batch = self.rc.batch.clone();
        self.rc.base = at.head.clone();
        self.rc.mode = self.mode.clone();
        self.acts.push(Step { key, unit, ..at }.act(effect));
    }

    fn settling_done(&mut self) {
        self.go(Trigger::Outcome);
        let base = std::mem::take(&mut self.rc.base);
        self.rc.mode.clear();
        self.rc.leg_retry = None;
        self.cut(&base);
        self.settle();
    }

    fn settling_failed(&mut self) {
        self.go(Trigger::EffectFailed);
        let batch = self.rc.batch.clone().unwrap_or_default();
        let before = self.rc.leg_retry.as_ref().filter(|r| r.batch == batch);
        let failures = before.map_or(0, |r| r.failures).saturating_add(1);
        self.rc.leg_retry = Some(LegRetry {
            batch,
            failures,
            at_ms: decider::retry_at_ms(failures, self.now_ms),
        });
        self.release();
        self.rc.base.clear();
        self.rc.mode.clear();
    }

    /// A failed settling leg of this batch is not yet due again.
    fn backing_off(&self, batch: &str) -> bool {
        self.rc
            .leg_retry
            .as_ref()
            .is_some_and(|r| r.batch == batch && r.at_ms.is_some_and(|at| self.now_ms < at))
    }

    /// The judgement leg ended with `exit` (its `unit.ran`, on this task's stream): a green
    /// judgement is recorded and the cut wanted on the base the batch was judged on.
    fn judged(&mut self, exit: Exit) {
        if green(exit) {
            self.go(Trigger::JudgementRanOk);
            let leg = self.rc.leg.clone().unwrap_or_default();
            self.acts.push(
                Step {
                    subject: "judgement".into(),
                    body: leg,
                    key: format!("{}/judgement", self.repo),
                    ..self.step_of()
                }
                .act(RECORD),
            );
            let base = std::mem::take(&mut self.rc.base);
            self.rc.mode.clear();
            self.cut(&base);
            // Never settled: the pass also exits 0 with the batch open (a re-run in flight, a busy lock).
            self.release();
        } else {
            self.judgement_failed("failed");
        }
    }

    fn observe(&mut self, policy: &Policy, repo: &Repo, batches_on_store: bool) {
        self.observe_batch(policy, repo, batches_on_store);
        let prior = self.rc.waiting.take();
        let wait = if self.rc.state == State::Judging {
            self.rc.leg.clone().map(|id| {
                self.waiting(
                    "unit",
                    id,
                    None,
                    "",
                    "verdict leg unit.ran",
                    self.rc.leg_at_ms,
                )
            })
        } else {
            self.wait.take()
        };
        let wait = wait.or_else(|| {
            let rec = repo
                .publish_rec
                .as_ref()
                .filter(|_| repo.publish_check == Check::Pending)?;
            Some(self.waiting(
                "pr",
                format!("#{}", rec.pr),
                Some(rec.pr),
                "",
                "publish PR check",
                self.now_ms,
            ))
        });
        self.rc.waiting = wait.map(|w| match prior {
            Some(p) if p.same_wait(&w) => Waiting {
                since_ms: p.since_ms,
                ..w
            },
            _ => w,
        });
    }

    /// The wait on the owner of a batch the queue does not drive.
    fn owners_wait(&self, repo: &Repo, b: &OpenBatch) -> Waiting {
        let ends_by = format!("owner {}", b.owner);
        let mut w = self.waiting("batch", id_of(b), b.pr, &b.owner, &ends_by, self.now_ms);
        if let (Check::Pending, Pending::Run(run)) = (repo.check, &repo.pending) {
            w.kind = Some(WaitKind::HandCiRun);
            w.run = run.id.clone();
            w = self.standing(w);
        }
        w
    }

    fn waiting(
        &self,
        on: &str,
        id: String,
        pr: Option<u64>,
        owner: &str,
        ends_by: &str,
        since_ms: u64,
    ) -> Waiting {
        Waiting {
            on: on.into(),
            id,
            pr,
            owner: owner.into(),
            since_ms,
            ends_by: ends_by.into(),
            kind: None,
            run: String::new(),
            look_ms: None,
            reads: 0,
            read_at_ms: 0,
        }
    }

    fn check_unlanded(&mut self, repo: &Repo) {
        let Some(u) = self.rc.unlanded.clone() else {
            return;
        };
        if repo.open_batch.as_ref().map(id_of).as_deref() != Some(u.batch.as_str()) {
            self.rc.unlanded = None;
        } else if self.now_ms.saturating_sub(u.since_ms) >= LAND_DEADLINE_MS {
            self.rc.unlanded = None;
            let id = u.batch.split(':').next().unwrap_or(&u.batch);
            self.notify(
                format!("batch {id} pushed but not landed on the store"),
                u.why,
                &u.head,
            );
        }
    }

    fn observe_batch(&mut self, policy: &Policy, repo: &Repo, batches_on_store: bool) {
        self.check_unlanded(repo);
        if self.rc.state == State::Judging {
            // The leg's end arrives as its own `unit.ran` (`on_ran`); none by the cap is a failure.
            if self.now_ms.saturating_sub(self.rc.leg_at_ms) > JUDGEMENT_CAP_MS {
                self.judgement_failed("did not finish in time");
            }
            return;
        }
        if self.rc.state == State::Settling && self.rc.leg.is_some() {
            if self.now_ms.saturating_sub(self.rc.leg_at_ms) > JUDGEMENT_CAP_MS {
                // Its end was never heard: the store says whether it settled the batch.
                if repo.open_batch.as_ref().map(id_of) == self.rc.batch {
                    self.settling_failed();
                } else {
                    self.settling_done();
                }
            }
            return;
        }
        if !matches!(self.rc.state, State::Idle | State::Waiting) {
            return;
        }
        self.go(Trigger::Tick);
        let Some(b) = &repo.open_batch else {
            // No batch: the repo's cut and publish are their own tasks' ticks; nothing is wanted
            // until a batch here settles (silence: an idle repo asks for nothing).
            self.go(Trigger::NoBatchNoPublish);
            if self.mode == "queue.local" {
                self.go(Trigger::EmittedLocal);
                self.go(Trigger::Emitted);
            } else {
                self.go(Trigger::EmittedForge);
            }
            self.rc.last_check = Check::None;
            self.rc.acted.clear();
            self.rc.leg_retry = None;
            return;
        };
        let id = id_of(b);
        self.rc.acted.retain(|a| a.batch == id);
        let ended = matches!(repo.pr_state, PrState::Closed | PrState::Merged);
        // A settled batch is done with; a Concierge-claimed one with a live PR is its owner's.
        let settled = self.rc.settled.as_deref() == Some(id.as_str());
        if settled || (!ended && concierge_claimed(&b.owner, VERDICT_LEG_ACTOR)) {
            if !settled {
                self.wait = Some(self.owners_wait(repo, b));
                self.rc.last_check = repo.check;
            }
            self.go(Trigger::Nothing);
            return;
        }
        self.rc.batch = Some(id.clone());
        let at = Step {
            pr: b.pr,
            branch: b.branch.clone(),
            head: b.sealed_head.clone(),
            members: b.members.clone(),
            armed: b.armed,
            ..self.step_of()
        };
        if b.flip == Flip::VerdictPass && (b.batcher_owned || repo.pr_state == PrState::Merged) {
            if self.too_soon(&self.rc.leg_batch, self.rc.leg_at_ms) {
                self.rc.batch = None;
                self.go(Trigger::Nothing);
                self.rc.last_check = repo.check;
                return;
            }
            self.rc.leg_at_ms = self.now_ms;
            self.rc.leg_batch = self.rc.batch.clone();
            self.go(Trigger::FlipDue);
            self.acts.push(
                Step {
                    key: format!("{}/flip/{}", b.id, self.now_ms),
                    unit: reconcile_unit(&b.id),
                    ..at
                }
                .act(RECONCILE),
            );
            self.rc.last_check = repo.check;
            return;
        }
        if (b.judged || b.flip == Flip::Judged) && !ended {
            if b.batcher_owned && repo.check == Check::Red && repo.mender_ended_for(b) {
                if self.judgement_spent(&id, b, &inputs_of(repo)) {
                    self.rc.batch = None;
                    self.go(Trigger::Nothing);
                } else {
                    self.go(Trigger::CheckRedBatcherOwned);
                    self.start_judgement(repo, b, at, Some(&id));
                }
            } else {
                self.rc.batch = None;
                self.go(Trigger::Nothing);
            }
            self.rc.last_check = repo.check;
            return;
        }
        if ended {
            self.rc.ended = Some(id.clone());
            self.rc.ended_state = repo.pr_state;
            if self.backing_off(&id) {
                self.rc.batch = None;
                self.go(Trigger::Nothing);
            } else {
                self.go(Trigger::PrClosedOrMerged);
                self.settle_by(RECONCILE, reconcile_unit(&b.id), b.id.clone(), at);
            }
            return;
        }
        if b.batcher_owned && b.pr.is_none() && batches_on_store {
            self.go(Trigger::OpeningNoPr);
            self.acts.push(
                Step {
                    key: format!("{}/opening/{}", self.repo, self.now_ms),
                    unit: sweep_unit(self.repo, self.now_ms),
                    ..at
                }
                .act(SWEEP),
            );
            self.rc.batch = None;
            self.rc.last_check = repo.check;
            return;
        }
        match repo.check {
            // A hand-opened batch's push, judgement, sweep and rerun stay with whoever opened it.
            _ if !b.batcher_owned => {
                self.wait = Some(self.owners_wait(repo, b));
                self.rc.batch = None;
                self.go(Trigger::Nothing);
            }
            Check::HarnessFault if repo.missing_workflow.is_some() => {
                let workflow = repo.missing_workflow.as_deref().unwrap_or_default();
                if self.rc.missing_workflow_told.as_ref() != Some(&b.sealed_head) {
                    self.rc.missing_workflow_told = Some(b.sealed_head.clone());
                    let name = self.repo;
                    self.notify(
                        format!("batch {}: {name} has no workflow {workflow}", b.id),
                        format!("{name} has no workflow named {workflow}, the name spira.forge_workflows resolves for it, so the batch is left open. Add {name}=<workflow name> to spira.forge_workflows."),
                        &b.sealed_head,
                    );
                }
                self.rc.batch = None;
                self.go(Trigger::Nothing);
            }
            Check::Pending => {
                self.pending(policy, repo, b, &at);
                self.go(Trigger::CheckPending);
            }
            Check::Green if b.armed && self.auto_merge_waits(policy, b) => {
                self.go(Trigger::CheckPending);
            }
            Check::Green
                if repo
                    .sealed_base
                    .as_deref()
                    .is_none_or(|s| s == repo.base_sha) =>
            {
                self.go(Trigger::CheckGreenSealedBaseUnmoved);
                self.acts.push(
                    Step {
                        key: format!("{}/{}/{}", self.repo, b.branch, b.sealed_head),
                        ..at
                    }
                    .act(PUSH),
                );
            }
            Check::Green if self.backing_off(&id) => {
                self.rc.batch = None;
                self.go(Trigger::Nothing);
            }
            Check::Green => {
                // The base moved under a green batch: the queue's own pass rebuilds it on the new
                // base (`base_moved`, `ops/verdict.rs:1692`); its sweep is that leg.
                self.go(Trigger::CheckGreenBaseMoved);
                let key = format!("{}/{}", self.repo, self.now_ms);
                self.settle_by(SWEEP, sweep_unit(self.repo, self.now_ms), key, at);
            }
            Check::Red if self.too_soon(&self.rc.leg_batch, self.rc.leg_at_ms) => {
                self.rc.batch = None;
                self.go(Trigger::Nothing);
            }
            // The forge may not show the last re-run yet: neither spend a retry nor give up.
            Check::HarnessFault if self.too_soon(&self.rc.fault_batch, self.rc.fault_at_ms) => {
                self.rc.batch = None;
                self.go(Trigger::Nothing);
            }
            Check::Red => {
                self.go(Trigger::CheckRedBatcherOwned);
                self.start_judgement(repo, b, at, None);
            }
            Check::HarnessFault => {
                self.go(Trigger::CheckHarnessFault);
                if self.rc.fault_batch != self.rc.batch {
                    self.rc.fault_retries = 0;
                }
                self.rc.fault_at_ms = self.now_ms;
                self.rc.fault_batch = self.rc.batch.clone();
                if classify_fault_rerun(u64::from(self.rc.fault_retries), policy.infra_retries) {
                    self.rc.fault_retries += 1;
                    self.acts.push(
                        Step {
                            key: format!("{}/{}", self.repo, b.branch),
                            ..at
                        }
                        .act(RERUN),
                    );
                } else {
                    let (subject, head) = (
                        format!("batch {} harness fault — retries spent", b.id),
                        b.sealed_head.clone(),
                    );
                    self.acts.push(
                        Step {
                            key: format!("{}/{subject}/{head}", self.repo),
                            subject,
                            body: format!(
                                "CI on {} never tested the head after {} re-runs",
                                b.branch, self.rc.fault_retries
                            ),
                            ..at
                        }
                        .act(NOTIFY),
                    );
                }
            }
            _ => {
                self.rc.batch = None;
                self.go(Trigger::Nothing);
            }
        }
        self.rc.last_check = repo.check;
    }

    /// `w` with the start (and the count of re-reads) of the wait it continues.
    fn standing(&self, mut w: Waiting) -> Waiting {
        if let Some(p) = self.rc.waiting.as_ref().filter(|p| p.same_wait(&w)) {
            (w.since_ms, w.reads, w.read_at_ms) = (p.since_ms, p.reads, p.read_at_ms);
        }
        w
    }

    fn acted_at(&self, batch: &str, kind: WaitKind, run: &str) -> Option<u64> {
        self.rc
            .acted
            .iter()
            .find(|a| a.batch == batch && a.kind == kind && a.run == run)
            .map(|a| a.at_ms)
    }

    fn acted(&mut self, batch: &str, kind: WaitKind, run: &str) {
        self.rc.acted.push(Acted {
            batch: batch.into(),
            kind,
            run: run.into(),
            at_ms: self.now_ms,
        });
    }

    /// A batcher-owned batch whose check has not concluded: the wait it is, and what its bound asks.
    fn pending(&mut self, policy: &Policy, repo: &Repo, b: &OpenBatch, at: &Step) {
        let id = id_of(b);
        let (now, bound) = (self.now_ms, policy.wait_act_ms);
        let mut w = self.waiting("check", id.clone(), b.pr, &b.owner, "CI run to start", now);
        match &repo.pending {
            Pending::Run(run) => {
                w.kind = Some(WaitKind::CiRun);
                w.run = run.id.clone();
                w.ends_by = "CI check conclusion".into();
                w = self.standing(w);
                self.watch_run(policy, b, run, at, &mut w);
            }
            Pending::NoRun => {
                w.kind = Some(WaitKind::CiNotStarted);
                w = self.standing(w);
                let first = w.since_ms + bound;
                w.look_ms = match self.acted_at(&id, WaitKind::CiNotStarted, "") {
                    Some(dispatched) => Some(dispatched + bound),
                    None if now >= first => {
                        self.acts.push(
                            Step {
                                key: format!("{}/{}/dispatch", self.repo, b.branch),
                                ..at.clone()
                            }
                            .act(DISPATCH),
                        );
                        self.acted(&id, WaitKind::CiNotStarted, "");
                        Some(now + bound)
                    }
                    None => Some(first),
                };
            }
            Pending::ListFailed => {
                w.kind = Some(WaitKind::CiNotStarted);
                w = self.standing(w);
                let due = match w.reads {
                    0 => Some(w.since_ms + bound),
                    n => decider::retry_at_ms(n, w.read_at_ms),
                };
                w.look_ms = match due {
                    Some(due) if now >= due => {
                        w.reads += 1;
                        w.read_at_ms = now;
                        decider::retry_at_ms(w.reads, now)
                    }
                    due => due,
                };
            }
        }
        self.wait = Some(w);
    }

    /// The stuck-run rule for a run in progress: when to look again, or cancel it once.
    fn watch_run(&mut self, policy: &Policy, b: &OpenBatch, run: &RunRead, at: &Step, w: &mut Waiting) {
        let start = run.started.or((b.opened_s > 0).then_some(b.opened_s));
        let Some(start) = start else { return };
        let now_s = self.now_ms / 1000;
        let maxsec = policy.ci_maxsec.max(run.timeout_sec);
        let idle_max = policy.ci_idle_sec;
        let progressing = run
            .last_activity
            .filter(|last| now_s.saturating_sub(*last) < idle_max);
        w.look_ms = match progressing {
            _ if now_s.saturating_sub(start) < maxsec => Some((start + maxsec) * 1000),
            Some(last) => Some((last + idle_max) * 1000),
            None => {
                let id = id_of(b);
                if self.acted_at(&id, WaitKind::CiRun, &run.id).is_none() {
                    self.acts.push(
                        Step {
                            key: format!("{}/{}/cancel/{}", self.repo, b.branch, run.id),
                            ..at.clone()
                        }
                        .act(CANCEL_RUNS),
                    );
                    self.acted(&id, WaitKind::CiRun, &run.id);
                }
                None
            }
        };
    }

    /// Whether a green batch the forge was asked to merge still waits for it. Past the bound the
    /// queue settles it as it settles any green batch, once.
    fn auto_merge_waits(&mut self, policy: &Policy, b: &OpenBatch) -> bool {
        let id = id_of(b);
        let mut w = self.waiting("check", id.clone(), b.pr, &b.owner, "forge auto-merge", self.now_ms);
        w.kind = Some(WaitKind::AutoMerge);
        let mut w = self.standing(w);
        let due = w.since_ms + policy.wait_act_ms;
        let tried = self.acted_at(&id, WaitKind::AutoMerge, "").is_some();
        let waits = tried || self.now_ms < due;
        if !tried {
            w.look_ms = Some(due);
            if !waits {
                self.acted(&id, WaitKind::AutoMerge, "");
            }
        }
        self.wait = Some(w);
        waits
    }

    /// The verdict leg for a red batch; `ended` is the batch's identity when it is driven because its judgement ended.
    fn start_judgement(&mut self, repo: &Repo, b: &OpenBatch, at: Step, ended: Option<&str>) {
        let inputs = inputs_of(repo);
        let round = match ended {
            Some(_) => format!("{}/{}/{}/{inputs}", b.id, b.sealed_head, b.judgement),
            None => format!("{}/{}", b.id, b.sealed_head),
        };
        let unit = unit_key(self.repo, &round, "judgement", 1);
        self.rc.driven = ended.map(|batch| Driven {
            batch: batch.to_string(),
            judgement: b.judgement.clone(),
            inputs,
            leg: unit.clone(),
            failed: false,
        });
        self.rc.leg = Some(unit.clone());
        self.rc.leg_at_ms = self.now_ms;
        self.rc.leg_batch = self.rc.batch.clone();
        self.rc.base = repo.base_sha.clone();
        self.rc.mode = self.mode.clone();
        self.acts.push(
            Step {
                key: unit.clone(),
                unit,
                ..at
            }
            .act(JUDGEMENT),
        );
    }

    /// A leg already failed for this batch, judgement and inputs: only a new input drives it again.
    fn judgement_spent(&self, id: &str, b: &OpenBatch, inputs: &str) -> bool {
        self.rc.driven.as_ref().is_some_and(|d| {
            d.failed && d.batch == id && d.judgement == b.judgement && d.inputs == inputs
        })
    }

    fn outcome(&mut self, effect: &str, ok: bool, body: &str, s: &Step) {
        let lost = !ok && body == task_names::LOST_AT_RESTART;
        match (self.rc.state, effect) {
            // Whether it ran is unknown, so it is no refusal. Both are safe to repeat.
            (State::Pushing, PUSH) | (State::Landing, LAND) if lost => {
                self.acts.push(s.act(effect))
            }
            (State::Judging, JUDGEMENT) if lost => {}
            (State::Pushing, PUSH) if ok && body.trim() == LANDED_ELSEWHERE => {
                self.go(Trigger::EffectFailed);
                self.rc.batch = None;
            }
            (State::Pushing, PUSH) if ok => {
                self.go(Trigger::EffectSucceeded);
                self.acts.push(
                    Step {
                        key: format!("{}/{}", s.batch, s.version),
                        ..s.clone()
                    }
                    .act(LAND),
                );
            }
            (State::Pushing, PUSH) => {
                self.go(Trigger::EffectFailed);
                if !s.armed {
                    self.notify(
                        format!(
                            "batch {} not landed — the fast-forward was refused",
                            s.batch
                        ),
                        body.trim().to_string(),
                        &s.head,
                    );
                }
                self.rc.batch = None;
            }
            (State::Landing, LAND) if ok => {
                self.go(Trigger::EffectSucceeded);
                if let Some(pr) = s.pr {
                    self.say(pr, told::MERGED, "");
                }
                for m in &s.members {
                    self.acts.push(
                        Step {
                            bead: m.clone(),
                            key: format!("{m}/{}", s.head),
                            ..s.clone()
                        }
                        .act(CLOSE_BEAD),
                    );
                }
                self.cut(&s.head);
                self.settle();
            }
            (State::Landing, LAND) => {
                self.go(Trigger::EffectFailed);
                if !s.armed {
                    self.rc.unlanded = self.rc.batch.clone().map(|batch| Unlanded {
                        batch,
                        head: s.head.clone(),
                        why: body.trim().to_string(),
                        since_ms: self.now_ms,
                    });
                }
                self.rc.batch = None;
            }
            (State::Judging, JUDGEMENT) if !ok => {
                self.judgement_failed(&format!("did not start: {}", body.trim()))
            }
            (State::Settling, RERUN) => {
                self.go(Trigger::RerunAnswered);
                self.release();
            }
            // Started, or unknown: the unit's end says the rest.
            (State::Settling, RECONCILE | SWEEP) if ok || lost => {}
            (State::Settling, RECONCILE | SWEEP) => self.settling_failed(),
            (State::Settling, NOTIFY) => {
                self.go(Trigger::Outcome);
                self.cut(&s.head);
                self.settle();
            }
            _ => {}
        }
    }
}

fn store(carry: &mut Carry, repo: &str, rc: RepoCarry) {
    if rc == RepoCarry::default() {
        carry.repos.remove(repo);
    } else {
        carry.repos.insert(repo.to_string(), rc);
    }
}

/// A repo not yet carried waits a pass rather than push the record past [`CARRY_BYTES`].
pub fn admits<T: Serialize>(carry: &T) -> bool {
    serde_json::to_string(carry).is_ok_and(|s| s.len() <= CARRY_BYTES)
}

pub fn decide(carry: &Carry, snap: &Snapshot) -> (Carry, Vec<Act>) {
    decide_with(&Policy::default(), carry, snap, 0)
}

/// `decide` with the pinned policy and the observe's time.
pub fn decide_with(
    policy: &Policy,
    carry: &Carry,
    snap: &Snapshot,
    now_ms: u64,
) -> (Carry, Vec<Act>) {
    let (mut next, mut acts) = (carry.clone(), vec![]);
    if !snap.world_running {
        return (next, acts);
    }
    for (name, repo) in snap.repos.iter().filter(|(_, r)| r.lc_ok) {
        let mut m = Machine {
            repo: name,
            mode: repo.mode.clone(),
            rc: carry.repos.get(name).cloned().unwrap_or_default(),
            acts: vec![],
            now_ms,
            wait: None,
        };
        m.say_batch(repo);
        m.observe(policy, repo, snap.batches_on_store);
        m.rc.held_check =
            held_batch(repo).map(|(b, check)| (format!("{}:{}", b.id, b.version), check));
        let publish = repo
            .publish_rec
            .as_ref()
            .filter(|_| repo.mode == "queue.local");
        let concluded = publish
            .filter(|_| matches!(repo.publish_check, Check::Red | Check::HarnessFault))
            .map(|rec| (rec.pr, repo.publish_check));
        // Green is said every tick until publish settles it; any other verdict once.
        let wanted = publish.filter(|_| {
            repo.publish_check == Check::Green
                || (concluded.is_some() && concluded != m.rc.publish_told)
        });
        m.rc.publish_told = concluded;
        let before = next.clone();
        store(&mut next, name, m.rc);
        if !carry.repos.contains_key(name) && !admits(&next) {
            next = before;
            continue;
        }
        acts.extend(m.acts);
        if let Some(rec) = wanted {
            let input = serde_json::json!({ "repo": name, "mode": repo.mode }).to_string();
            acts.push(
                Act::new(
                    PUBLISH_WANTED,
                    format!("{name}/publish/{}/{now_ms}", rec.pr),
                )
                .with_input(input),
            );
        }
    }
    let mut held: Vec<Standing> = next
        .watch
        .held
        .iter()
        .filter(|h| snap.repos.get(&h.subject).is_some_and(|r| !r.lc_ok))
        .cloned()
        .collect();
    for (name, repo) in snap.repos.iter().filter(|(_, r)| r.lc_ok) {
        if let Some((b, check)) = held_batch(repo) {
            let id = format!("{}:{}:{}", b.id, b.version, b.owner);
            held.push(next.watch.kept(&id, name, || held_line(name, b, check)));
        }
    }
    acts.extend(next.watch.pass(HELD_ROW, held, now_ms));
    (next, acts)
}

/// The open batch of `repo` that waits on an owner other than the batcher, once its CI has answered.
fn held_batch(repo: &Repo) -> Option<(&OpenBatch, Check)> {
    let b = repo
        .open_batch
        .as_ref()
        .filter(|b| !b.batcher_owned && b.pr.is_some() && repo.pr_state == PrState::Open)?;
    matches!(repo.check, Check::Green | Check::Red | Check::HarnessFault).then_some((b, repo.check))
}

fn held_line(repo: &str, b: &OpenBatch, check: Check) -> String {
    let answer = match check {
        Check::Green => "green",
        Check::Red => "red",
        _ => "harness_fault",
    };
    let release = if concierge_claimed(&b.owner, VERDICT_LEG_ACTOR) {
        format!(", or queue release {repo}")
    } else {
        String::new()
    };
    format!("batch {} PR #{} CI {answer}: held for {} — settle with queue verdict {repo} as {}{release}", b.id, b.pr.unwrap_or_default(), b.owner, b.owner)
}

/// When a clock the carry holds next runs out: the cap past a running leg's start, a failed settling leg's retry,
/// and the spacing after the last harness fault of the batch still waiting. A leg's spacing arms no look: a delivery wakes the batch.
pub fn next_due(carry: &Carry, now_ms: u64) -> Option<u64> {
    carry
        .repos
        .values()
        .flat_map(|rc| {
            let running = leg_running(rc).map(|_| rc.leg_at_ms + JUDGEMENT_CAP_MS + 1);
            let retry = rc.leg_retry.as_ref().and_then(|r| r.at_ms);
            let spaced = |last: &Option<String>, at: u64| {
                (*last == rc.batch && rc.batch.is_some()).then_some(at + CADENCE_MS)
            };
            let waiting = rc.waiting.as_ref().and_then(|w| w.look_ms);
            let unlanded = rc.unlanded.as_ref().map(|u| u.since_ms + LAND_DEADLINE_MS);
            let fault = spaced(&rc.fault_batch, rc.fault_at_ms);
            [running, retry, fault, waiting, unlanded]
        })
        .flatten()
        .filter(|at| *at > now_ms)
        .min()
}

/// Whether the store, or the carry when the store is unread, holds a batch still open.
fn batch_open(input: &Input<'_, Carry, Config>) -> bool {
    let listed = input.facts.ok().and_then(|f| f.read(BATCHES).ok());
    match listed.and_then(|l| open_batches(l).ok()) {
        Some(open) => !open.is_empty(),
        None => input.carried.repos.values().any(|rc| rc.batch.is_some()),
    }
}

/// The unit key of the judgement or settling leg in flight.
fn leg_running(rc: &RepoCarry) -> Option<&str> {
    rc.leg
        .as_deref()
        .filter(|_| matches!(rc.state, State::Judging | State::Settling))
}

/// A leg's end, delivered on this task's stream: the repo it runs for moves at once.
pub fn on_ran(carry: &Carry, ran: &UnitRan, now_ms: u64) -> Option<(Carry, Vec<Act>)> {
    let key = ran.key_for(NAME)?;
    let (repo, rc) = carry
        .repos
        .iter()
        .find(|(_, rc)| leg_running(rc) == Some(key.as_str()))?;
    let mut next = carry.clone();
    let mut m = Machine {
        repo,
        mode: rc.mode.clone(),
        rc: rc.clone(),
        acts: vec![],
        now_ms,
        wait: None,
    };
    match rc.state {
        State::Judging => m.judged(ran.exit),
        _ if green(ran.exit) => m.settling_done(),
        _ => m.settling_failed(),
    }
    let acts = m.acts;
    store(&mut next, repo, m.rc);
    Some((next, acts))
}

pub fn on_outcome(
    carry: &Carry,
    effect: &str,
    ok: bool,
    body: &str,
    s: &Step,
    now_ms: u64,
) -> (Carry, Vec<Act>) {
    let mut next = carry.clone();
    let mut m = Machine {
        repo: &s.repo,
        mode: s.mode.clone(),
        rc: carry.repos.get(&s.repo).cloned().unwrap_or_default(),
        acts: vec![],
        now_ms,
        wait: None,
    };
    m.outcome(effect, ok, body, s);
    let acts = m.acts;
    store(&mut next, &s.repo, m.rc);
    (next, acts)
}

// ---------------------------------------------------------------------------------------------
// What the queue's verdict pass and the kit decide the same way, from plain text.

/// `provision_fault` means the branch was never tested: a harness fault, retried rather than
/// judged.
pub fn normalize_status(s: &str) -> &str {
    match s {
        "provision_fault" => "harness_fault",
        s => s,
    }
}

/// The red suites of a check-status answer, de-duplicated, as a CSV.
pub fn red_suites_csv(out: &str) -> String {
    let mut seen: Vec<&str> = Vec::new();
    for l in out.lines().filter_map(|l| l.strip_prefix("red-suite: ")) {
        for s in l.split_whitespace() {
            if !seen.contains(&s) {
                seen.push(s);
            }
        }
    }
    seen.join(",")
}

/// The harness-fault branch's decision: re-run while the budget lasts.
pub fn classify_fault_rerun(retries: u64, max_retries: u64) -> bool {
    retries < max_retries
}

/// A Concierge claim binds every actor but the Concierge.
pub fn concierge_claimed(owner: &str, actor: &str) -> bool {
    owner == "concierge" && actor != "concierge"
}

/// A leg's `unit.ran` exit is green when it exited 0.
fn green(exit: Exit) -> bool {
    exit == Exit::Code(0)
}

/// The unit key of a leg: repo, round, what, run. Parsed back from `unit.ran` by `key_for`.
pub fn unit_key(repo: &str, round: &str, what: &str, run: u32) -> String {
    format!("{}.{what}{run}", unit_model::round_stem(repo, round))
}

/// The row of `table` for `(state, event)`, or a refusal naming the state.
fn table_step<S: Copy + PartialEq + std::fmt::Debug, T: Copy + PartialEq + std::fmt::Debug>(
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

pub(crate) fn fnv1a(plain: &str) -> u64 {
    plain.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ b as u64).wrapping_mul(0x0100_0000_01b3)
    })
}

// ---------------------------------------------------------------------------------------------
// The contract: what each turn asks and what an answer makes of it.

pub use told::Topics;

/// The store read that says the lifecycle store answers.
pub const IN_DELIVERY: &str = "in_delivery";
/// The open rounds of every repository, as the store lists them.
pub const BATCHES: &str = "batches";
pub const SETTLE_WANTED: EventKindTag = "batch.settle_wanted";

const OPEN_STATES: [&str; 12] = [
    "Staged",
    "Open",
    "CiRunning",
    "Green",
    "Attributing",
    "Rebuilding",
    "STAGED",
    "OPEN",
    "CI_RUNNING",
    "GREEN",
    "ATTRIBUTING",
    "REBUILDING",
];
const OPEN_MAX: usize = 512;
pub const FORGE_PHASE: &str = "forge.phase";
const UNIT_FACTS_DEADLINE_MS: u64 = 10_000;

/// What the observe is asked: the open pull-request topics the carry holds, for the publisher,
/// and the turn's time.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ObserveIn {
    pub now_ms: u64,
    pub tracked: Topics,
    /// Each repository's open batch's judgement, whose lifecycle row the observe reads.
    pub judgements: BTreeMap<String, String>,
    /// That batch's members, read for [`Repo::mended_inputs`].
    pub judged_members: BTreeMap<String, Vec<String>>,
}

/// What of one repository's forge the decider plans to read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RepoReads {
    pub batch: Option<ForgePlan>,
    pub flip: FlipRecord,
    /// The standing publish record's pull request and branch, whose check is read.
    pub publish: Option<(u64, String)>,
}

/// What the forge read is asked: the snapshot as far as the store, the registry, files and git
/// made it, and what to read for each repository.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ForgeAsk {
    pub snapshot: Snapshot,
    pub repos: BTreeMap<String, RepoReads>,
}

/// What the forge said of one repository, as it said it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RepoAnswer {
    pub pr_state: Option<String>,
    pub status: Option<String>,
    /// The check's failures are named tests the flip rerun takes.
    pub candidate: bool,
    pub publish_status: Option<String>,
    /// The run of a pending check, when one is listed.
    pub run: Option<RunRead>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ForgeAnswer {
    pub repos: BTreeMap<String, RepoAnswer>,
}

/// An open round of the store's list, by where it sorts.
struct Found {
    created: u64,
    opened: i64,
    id: String,
    repo: String,
    fields: BTreeMap<String, String>,
}

/// One repository's open forge batch and the flip its record owes.
pub type Round = (OpenBatch, FlipRecord);

/// The open forge batch of each repository in the store's `rc list` answer for the open rounds:
/// the oldest round whose record carries a forge phase and no end. A round that cannot be read is
/// an error naming it, never a skipped batch.
pub fn open_batches(listed: &str) -> Result<BTreeMap<String, Round>, String> {
    let v: serde_json::Value = serde_json::from_str(listed.trim())
        .map_err(|e| format!("the open rounds are not JSON: {e}"))?;
    let items = v["ok"]["items"]
        .as_array()
        .ok_or_else(|| format!("the open rounds list no items: {v}"))?;
    let mut rounds: Vec<Found> = vec![];
    for item in items {
        let key = item["key"].as_str().unwrap_or_default();
        let Some((repo, _)) = key
            .strip_prefix("batches/")
            .and_then(|k| k.split_once('/'))
            .filter(|(r, id)| !r.is_empty() && !id.is_empty() && !id.contains('/'))
        else {
            continue;
        };
        let data = &item["value"]["data"];
        let id = data["batch_id"]
            .as_str()
            .ok_or_else(|| format!("{key}: undecodable round: no batch_id"))?;
        let Some(round) = data["round"].as_object().filter(|m| !m.is_empty()) else {
            continue;
        };
        let mut fields = BTreeMap::new();
        for (k, f) in round
            .iter()
            .filter(|(k, _)| !matches!(k.as_str(), "batch_id" | "repo"))
        {
            let text = f
                .as_str()
                .ok_or_else(|| format!("{key}: undecodable round: no text for {k}"))?;
            fields.insert(k.clone(), text.to_string());
        }
        if !fields.contains_key(FORGE_PHASE) || fields.get("ended").is_some_and(|e| !e.is_empty()) {
            continue;
        }
        let opened = fields
            .get("opened")
            .and_then(|o| o.parse().ok())
            .unwrap_or(0);
        let created = item["create_rev"]["main"].as_u64().unwrap_or(0);
        rounds.push(Found {
            created,
            opened,
            id: id.to_string(),
            repo: repo.to_string(),
            fields,
        });
    }
    rounds.sort_by(|a, b| (a.created, a.opened, &a.id).cmp(&(b.created, b.opened, &b.id)));
    let mut open = BTreeMap::new();
    for f in rounds {
        open.entry(f.repo)
            .or_insert_with(|| round_of(f.id, &f.fields));
    }
    Ok(open)
}

fn round_of(id: String, fields: &BTreeMap<String, String>) -> Round {
    let get = |k: &str| fields.get(k).map(String::as_str);
    let flip = FlipRecord {
        rerun: get("flip_rerun").is_some(),
        owed: get("flip_tests").is_some(),
        judged: get("mender").is_some(),
        candidate: false,
    };
    let batch = OpenBatch {
        version: get("version")
            .and_then(|v| v.parse().ok())
            .unwrap_or_default(),
        pr: get("pr").and_then(|v| v.trim_start_matches('#').parse().ok()),
        branch: get("branch").unwrap_or_default().to_string(),
        sealed_head: get("head").unwrap_or_default().to_string(),
        members: get("members")
            .unwrap_or_default()
            .split([' ', ','])
            .filter(|m| !m.is_empty())
            .map(|m| m.split([':', '@']).next().unwrap_or(m).to_string())
            .collect(),
        batcher_owned: get("owner") == Some("batcher"),
        armed: get(FORGE_PHASE) == Some("armed"),
        owner: get("owner").unwrap_or_default().to_string(),
        opened_s: get("opened").and_then(|o| o.parse().ok()).unwrap_or(0),
        flip: Flip::No,
        judged: flip.judged,
        judgement: get("mender").unwrap_or_default().to_string(),
        fail: String::new(),
        id,
    };
    (batch, flip)
}

/// The config keys' values, as the decider takes them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub pinned: BTreeMap<String, String>,
    pub policy: Policy,
}

impl Config {
    pub fn new(pinned: BTreeMap<String, String>) -> Config {
        Config {
            policy: Policy::pinned(&pinned),
            pinned,
        }
    }
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        let body = serde_json::json!({
            "prefixes": ["batches/"],
            "selector": "everything",
            "states": OPEN_STATES,
            "limit": OPEN_MAX,
        })
        .to_string();
        Decide {
            asks: vec![
                Ask::read(
                    IN_DELIVERY,
                    vec![
                        Arg::text("list"),
                        Arg::text("--state"),
                        Arg::text("IN_DELIVERY"),
                    ],
                ),
                Ask::read(
                    BATCHES,
                    vec![
                        Arg::text("rc"),
                        Arg::text("list"),
                        Arg::text("--json"),
                        Arg::Text(body),
                    ],
                ),
            ],
        }
    }
}

fn deadline_of(name: &str) -> u64 {
    ACTS.iter()
        .find(|(n, _)| *n == name)
        .map_or(OBSERVE_DEADLINE_MS, |(_, d)| *d)
}

pub fn hand_off_targets(tag: &str) -> &'static [&'static str] {
    match tag {
        CUT_WANTED => &[BATCHER_LOCAL_STREAM, BATCHER_FORGE_STREAM],
        PUBLISH_WANTED => &[PUBLISH_STREAM],
        _ => &[],
    }
}

/// An act as the effect the contract runs it as: a hand-off to the streams it wakes, the held
/// row's change as a publish, anything else a request under its deadline.
fn effects_of(acts: Vec<Act>) -> Vec<Effect> {
    let mut out = vec![];
    for a in acts {
        if EMITS.contains(&a.effect.as_str()) {
            out.extend(
                hand_off_targets(&a.effect)
                    .iter()
                    .map(|stream| Effect::Emit {
                        stream: stream.to_string(),
                        tag: a.effect.clone(),
                        body: a.input.clone(),
                    }),
            );
        } else if a.effect == WATCH_PUBLISH {
            out.extend(serde_json::from_str(&a.input).ok().map(Effect::Publish));
        } else if a.effect == CLOSE_BEAD {
            out.extend(close_call(&a));
        } else {
            out.push(Effect::Request(Request {
                deadline_ms: deadline_of(&a.effect),
                name: a.effect,
                key: a.key,
                input: a.input,
            }));
        }
    }
    out
}

/// A landed member's bead closed with the landing's reason, as the store call the scheduler runs
/// under this task's name.
fn close_call(a: &Act) -> Option<Effect> {
    let s: Step = serde_json::from_str(&a.input).ok()?;
    Some(Effect::Request(Request::store_call_with_body(
        &a.key,
        &["close", &s.bead, "--reason-file", "-", "--actor", NAME],
        &round_codes::land_close_reason(&s.head),
        deadline_of(CLOSE_BEAD),
    )))
}

fn ran_from_facts(input: &str, body: &str) -> Option<UnitRan> {
    let handle: UnitHandle = serde_json::from_str(input).ok()?;
    let facts: UnitFacts = serde_json::from_str(body).ok()?;
    let ended = matches!(facts.state, UnitState::Inactive | UnitState::Failed);
    Some(UnitRan {
        handle,
        exit: facts.exit.filter(|_| ended)?,
        duration_ms: 0,
    })
}

impl Decide {
    fn unchanged(&self, input: &Input<'_, Carry, Config>, wake: Option<u64>) -> Decision<Carry> {
        Decision {
            effects: vec![],
            carry: input.carried.clone(),
            next_wake_ms: wake,
        }
    }

    /// The observe, and a `unit.facts` read for each leg in flight, so a leg whose
    /// `unit.ran` was lost still ends.
    fn observe(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let judged: BTreeMap<String, OpenBatch> = input
            .facts
            .ok()
            .and_then(|f| f.read(BATCHES).ok())
            .and_then(|listed| open_batches(listed).ok())
            .map(|open| {
                open.into_iter()
                    .filter(|(_, (b, _))| !b.judgement.is_empty())
                    .map(|(repo, (b, _))| (repo, b))
                    .collect()
            })
            .unwrap_or_default();
        let ask = ObserveIn {
            now_ms: input.now_ms,
            judgements: judged
                .iter()
                .map(|(repo, b)| (repo.clone(), b.judgement.clone()))
                .collect(),
            judged_members: judged
                .into_iter()
                .map(|(repo, b)| (repo, b.members))
                .collect(),
            tracked: input
                .carried
                .repos
                .iter()
                .flat_map(|(repo, rc)| rc.told.open_topics(repo))
                .collect(),
        };
        let mut effects = vec![Effect::Probe(Request {
            name: OBSERVE.into(),
            key: OBSERVE.into(),
            input: serde_json::to_string(&ask).unwrap_or_default(),
            deadline_ms: OBSERVE_DEADLINE_MS,
        })];
        effects.extend(
            input
                .carried
                .repos
                .values()
                .filter_map(leg_running)
                .filter_map(|key| UnitHandle::of(NAME, key).ok())
                .map(|handle| {
                    Effect::Probe(Request {
                        name: UNIT_FACTS.into(),
                        key: format!("{UNIT_FACTS}/{}", handle.name),
                        input: serde_json::to_string(&handle).unwrap_or_default(),
                        deadline_ms: UNIT_FACTS_DEADLINE_MS,
                    })
                }),
        );
        Decision {
            effects,
            carry: input.carried.clone(),
            next_wake_ms: None,
        }
    }

    /// The store, registry, file and git facts are in: plan what of the forge to read.
    fn observed(&self, input: &Input<'_, Carry, Config>, mut snap: Snapshot) -> Decision<Carry> {
        let rounds = input.facts.map_err(str::to_string).and_then(|f| {
            f.read(IN_DELIVERY)?;
            open_batches(f.read(BATCHES)?)
        });
        let mut ask = ForgeAsk::default();
        for (name, repo) in snap.repos.iter_mut() {
            repo.lc_ok = rounds.is_ok();
            repo.open_batch = None;
            if !repo.lc_ok {
                continue;
            }
            let mut reads = RepoReads::default();
            if let Some((batch, flip)) = rounds.as_ref().ok().and_then(|r| r.get(name)) {
                reads.flip = *flip;
                reads.batch = Some(plan_forge(batch, flip, input.carried.repos.get(name)));
                repo.open_batch = Some(batch.clone());
            }
            reads.publish = repo
                .publish_rec
                .as_ref()
                .map(|rec| (rec.pr, rec.branch.clone()));
            ask.repos.insert(name.clone(), reads);
        }
        ask.snapshot = snap;
        let reads = ask
            .repos
            .values()
            .any(|r| r.publish.is_some() || matches!(r.batch, Some(ForgePlan::Read(_))));
        if !reads {
            return self.settled(input, &ask, &ForgeAnswer::default());
        }
        Decision {
            effects: vec![Effect::Probe(Request {
                name: FORGE_READ.into(),
                key: FORGE_READ.into(),
                input: serde_json::to_string(&ask).unwrap_or_default(),
                deadline_ms: deadline_of(FORGE_READ),
            })],
            carry: input.carried.clone(),
            next_wake_ms: None,
        }
    }

    /// The forge's answer is in: the pass over the whole snapshot.
    fn settled(
        &self,
        input: &Input<'_, Carry, Config>,
        ask: &ForgeAsk,
        answer: &ForgeAnswer,
    ) -> Decision<Carry> {
        let mut snap = ask.snapshot.clone();
        for (name, repo) in snap.repos.iter_mut() {
            let (Some(reads), said) = (ask.repos.get(name), answer.repos.get(name)) else {
                continue;
            };
            match (&reads.batch, repo.open_batch.as_mut()) {
                (Some(ForgePlan::Known(pr_state, check)), _) => {
                    repo.pr_state = *pr_state;
                    repo.check = *check;
                }
                (Some(ForgePlan::Read(plan)), Some(batch)) => {
                    let said = said.cloned().unwrap_or_default();
                    let flip = FlipRecord {
                        candidate: said.candidate,
                        ..reads.flip
                    };
                    let pr_state = pr_state_of(said.pr_state.as_deref().unwrap_or_default());
                    (repo.pr_state, repo.check) = settle_forge(
                        batch,
                        &flip,
                        &repo.mode,
                        plan,
                        pr_state,
                        said.status.as_deref(),
                    );
                    repo.pending = pending_of(said.status.as_deref(), said.run);
                    repo.missing_workflow = missing_workflow_of(said.status.as_deref());
                }
                _ => {}
            }
            if reads.publish.is_some() {
                repo.publish_check = Check::of(
                    said.and_then(|s| s.publish_status.as_deref())
                        .unwrap_or_default(),
                );
            }
        }
        let (next, acts) = decide_with(&input.config.policy, input.carried, &snap, input.now_ms);
        let next_wake_ms = next_due(&next, input.now_ms);
        Decision {
            effects: effects_of(acts),
            carry: next,
            next_wake_ms,
        }
    }

    /// A leg ended: the repo it runs for moves at once and the next look is now.
    fn ran(&self, input: &Input<'_, Carry, Config>, ran: &UnitRan) -> Decision<Carry> {
        let Some((next, acts)) = on_ran(input.carried, ran, input.now_ms) else {
            return self.unchanged(input, None);
        };
        // A failed settling leg waits out its backoff: an immediate look would run it unspaced once that is spent.
        let failed = next.repos.iter().any(|(repo, rc)| {
            let before = input.carried.repos.get(repo).and_then(|r| r.leg_retry.as_ref());
            rc.leg_retry.is_some() && rc.leg_retry.as_ref() != before
        });
        let next_wake_ms = if failed {
            next_due(&next, input.now_ms)
        } else {
            Some(input.now_ms)
        };
        Decision {
            effects: effects_of(acts),
            carry: next,
            next_wake_ms,
        }
    }

    /// `answer`, with the backoff a failure arms; a success that asks nothing more ends the run.
    fn answered(
        &self,
        input: &Input<'_, Carry, Config>,
        asked: &Asked,
        outcome: &Answer,
    ) -> Decision<Carry> {
        let mut decision = self.answer(input, asked, outcome);
        let name = asked.name.as_str();
        if name == UNIT_FACTS || name == WATCH_PUBLISH {
            return decision;
        }
        let garbled = |body: &str| match name {
            OBSERVE => serde_json::from_str::<Snapshot>(body).is_err(),
            FORGE_READ => serde_json::from_str::<ForgeAnswer>(body).is_err(),
            _ => false,
        };
        let failed = match outcome {
            Answer::Succeeded(body) => garbled(body),
            other => other.failed(),
        };
        if failed {
            decision.carry.failures = decision.carry.failures.saturating_add(1);
            // An open batch is awaited, so the look at it is spaced out and never given up.
            let failures = match batch_open(input) {
                true => decision.carry.failures.min(decider::RETRIES),
                false => decision.carry.failures,
            };
            if let Some(at) = decider::retry_at_ms(failures, input.now_ms) {
                decision.next_wake_ms = Some(decision.next_wake_ms.map_or(at, |w| w.min(at)));
            }
        } else if matches!(outcome, Answer::Succeeded(_)) && decision.effects.is_empty() {
            decision.carry.failures = 0;
        }
        decision
    }

    fn answer(
        &self,
        input: &Input<'_, Carry, Config>,
        asked: &Asked,
        outcome: &Answer,
    ) -> Decision<Carry> {
        let lost = matches!(
            outcome,
            Answer::TimedOut {
                lost_at_restart: true
            }
        );
        let name = asked.name.as_str();
        if name == UNIT_FACTS {
            return match outcome {
                Answer::Succeeded(body) => ran_from_facts(&asked.input, body)
                    .map_or_else(|| self.unchanged(input, None), |ran| self.ran(input, &ran)),
                _ => self.unchanged(input, None),
            };
        }
        if name == decider::STORE_CALL {
            return self.unchanged(input, next_due(input.carried, input.now_ms));
        }
        if name == WATCH_PUBLISH {
            let again = lost
                .then(|| serde_json::from_str::<conditions::Change>(&asked.input).ok())
                .flatten()
                .and_then(|change| conditions::resend(&change, &input.carried.watch.published));
            return Decision {
                effects: again.map(Effect::Publish).into_iter().collect(),
                carry: input.carried.clone(),
                next_wake_ms: None,
            };
        }
        match (name, outcome) {
            (OBSERVE, Answer::Succeeded(body)) => {
                return match serde_json::from_str::<Snapshot>(body) {
                    Ok(snap) => self.observed(input, snap),
                    Err(_) => self.unchanged(input, None),
                };
            }
            (FORGE_READ, Answer::Succeeded(body)) => {
                let read = serde_json::from_str::<ForgeAsk>(&asked.input)
                    .ok()
                    .zip(serde_json::from_str::<ForgeAnswer>(body).ok());
                return match read {
                    Some((ask, answer)) => self.settled(input, &ask, &answer),
                    None => self.unchanged(input, None),
                };
            }
            (OBSERVE | FORGE_READ, _) => return self.unchanged(input, None),
            _ => {}
        }
        let Ok(step) = serde_json::from_str::<Step>(&asked.input) else {
            return self.unchanged(input, None);
        };
        let (ok, body) = match outcome {
            Answer::Succeeded(body) => (true, body.clone()),
            Answer::Failed(why) => (false, why.clone()),
            Answer::TimedOut { .. } if lost => (false, task_names::LOST_AT_RESTART.to_string()),
            Answer::Shadowed => (false, task_names::SHADOWED.to_string()),
            Answer::TimedOut { .. } => (false, format!("timed out after {} ms", deadline_of(name))),
        };
        let (next, acts) = on_outcome(input.carried, name, ok, &body, &step, input.now_ms);
        let wake = next_due(&next, input.now_ms);
        Decision {
            effects: effects_of(acts),
            carry: next,
            next_wake_ms: wake,
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;
    const ROWS: &'static [Row] = &[
        Row::Map("repos"),
        Row::Field("watch"),
        Row::Field("failures"),
    ];
    const WATCHES: &'static [Watch] = &[
        Watch::UnderTo(Root::Run, "", 0),
        Watch::UnderTo(Root::Run, "stack-conflict", 0),
        Watch::RepoMap,
        Watch::EachRepo(Root::Queue, ""),
    ];
    const TOPICS: &'static [&'static str] = &["ref/@land", "world/state", "stop/#"];
    const FORGE: &'static [ForgeKind] = &[ForgeKind::Check, ForgeKind::PullRequest];
    const HEARS: &'static [&'static str] = &[SETTLE_WANTED, UNIT_RAN];

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let pinned = KEYS
            .iter()
            .map(|k| values.get(k).map(|v| (k.to_string(), v.to_string())))
            .collect::<Result<_, _>>()?;
        Ok(Config::new(pinned))
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        match input.event {
            Event::Woke => self.observe(input),
            Event::Heard { tag, .. } if tag == SETTLE_WANTED => self.observe(input),
            Event::Heard { tag, body } if tag == UNIT_RAN => {
                match UnitRan::from_event_kind(&unit_model::EventKind::new(UNIT_RAN, body)) {
                    Some(ran) => self.ran(input, &ran),
                    None => self.unchanged(input, None),
                }
            }
            Event::Heard { .. } => self.unchanged(input, None),
            Event::Answered { asked, outcome } => self.answered(input, asked, outcome),
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod decisions;
