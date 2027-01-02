//! The in-process executor's core, synchronous and clock-agnostic: one FIFO of events, each
//! dispatched to its handlers, then one store transaction for the turn. Every id it writes is
//! derived from the event that caused it. History is shipped, never read back; a restart finds
//! only what the store kept (carried state, open effects, unfired schedule rows, the halt).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;
use std::time::Instant;
pub use task_names::LOST_AT_RESTART;

use serde::{Deserialize, Serialize};

use crate::changes::Changes;
use crate::event::*;
use crate::firings::{CauseKind, RunCause};
use crate::journal::{
    is_outcome, EffectRow, Journal, Poison, ScheduleRow, StateRow, Turn, CARRY_KEY, HALTED_KEY,
    HALT_NOTE_KEY, HELD_KEY, SCHEDULER_TASK,
};
use crate::marker::{Mark, Marker, NullMarker};
use crate::offload::{Busy, Steps};
use crate::owed::{Owed, OwedDelivery};
use crate::ports::Clock;
use crate::scheduler::Scheduler;
use crate::wide::{Fields, NullSink, TurnRss, Value, Wide, WideSink};
use crate::{Result, RuntimeError};
use spira_pub::topics::filter_selects;

/// While any stream is quarantined the rows are read again after this long, so a cleared row resumes it.
const POISON_RECHECK_MS: u64 = 300_000;

/// Memory-only events a stream keeps in the projection; older ones are dropped.
pub const LOCAL_KEEP: usize = 64;

/// Bytes of an effect's failure text its wide event keeps.
pub const EFFECT_DETAIL_MAX: usize = 512;

fn clip(s: &str, max: usize) -> &str {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Hears whether a submitted event's turn was committed.
pub type Reply = tokio::sync::oneshot::Sender<std::result::Result<(), String>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Succeeded(String),
    Failed(String),
    TimedOut,
    /// The process that launched the effect ended before it answered; whether it ran is unknown.
    Lost,
}

impl Outcome {
    fn tag(&self) -> &'static str {
        match self {
            Outcome::Succeeded(_) => EFFECT_SUCCEEDED,
            Outcome::Failed(_) => EFFECT_FAILED,
            Outcome::TimedOut | Outcome::Lost => EFFECT_TIMED_OUT,
        }
    }

    fn detail(&self) -> String {
        match self {
            Outcome::Succeeded(d) | Outcome::Failed(d) => d.clone(),
            Outcome::TimedOut => String::new(),
            Outcome::Lost => LOST_AT_RESTART.into(),
        }
    }
}

/// What running one effect cost the host.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Spent {
    /// Programs started, per file name.
    pub children: BTreeMap<String, u64>,
    /// Thread CPU on the offload thread; `None` when the runner had not returned.
    pub cpu_us: Option<u64>,
    /// Read calls made for the effect; `None` when the runner had not returned.
    pub read_calls: Option<u64>,
}

/// What a runner written off at its deadline had spent when it returned.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LateReturn {
    pub key: String,
    pub task: String,
    /// The effect's name, and the key its request carried.
    pub effect: String,
    pub effect_key: String,
    pub cpu_us: Option<u64>,
    pub read_calls: Option<u64>,
}

/// An effect requested and not yet answered. `key` is the idempotency key: the id of the
/// request event, derived from the causing event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingEffect {
    pub key: String,
    /// The task that asked.
    pub task: String,
    pub stream: StreamKey,
    pub spec: EffectSpec,
    pub deadline_at: u64,
    pub requested_at: u64,
    pub correlation: CorrelationId,
}

#[derive(Serialize, Deserialize)]
struct RequestBody {
    spec: EffectSpec,
    deadline_at: u64,
    /// The task that asked: the one handler its outcome is offered to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    task: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct HeldBody {
    stream: StreamKey,
    task: String,
    spec: EffectSpec,
}

/// The wide unit of one run's start: counted by the metrics sink, never written to the log.
pub const RUN_UNIT: &str = "task.run";

/// The wide unit of a woken task's first act for a forge delivery: the time since it was journaled and the parts of it, and of the wait before the journal.
pub const FORGE_ACT_UNIT: &str = "forge.act";

/// The wide unit of a committed turn, with the turn's clock time in `turn.at_ms`: pushed by the metrics sink, never written to the log.
pub const TURN_UNIT: &str = "scheduler.turn";

/// The ids of submitted events remembered, so the same id submitted twice dispatches once.
const SUBMITTED_KEEP: usize = 10_000;

/// The events whose wake is remembered, so an outcome that arrives long after its request still says what woke the run.
const WAKES_KEEP: usize = 10_000;

/// What started a run: the row's own periodic tick, any other timer or schedule row, or an event from outside or from another task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wake {
    Sweep,
    Timer,
    Signal,
}

impl Wake {
    pub fn as_str(self) -> &'static str {
        match self {
            Wake::Sweep => "sweep",
            Wake::Timer => "timer",
            Wake::Signal => "signal",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum LastOutcome {
    Succeeded,
    Failed,
    TimedOut,
    /// Its effector class was full; the effect is still waiting to run.
    Deferred,
    /// It was fired and its handler answered with nothing to do.
    Quiet,
}

/// The newest event a task emitted or noted: what it carries forward.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CarriedState {
    pub stream: String,
    pub tag: String,
    pub body_len: usize,
    /// The emitted body, for a reader that decodes it; never part of the status document.
    #[serde(skip)]
    pub body: String,
}

/// What a task waits on outside the scheduler, decoded from its carry when the task table is read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wait {
    /// `pr`, `check`, `run`, `batch`, `unit`, `vm`, `bead`, `verdict` or `host`.
    pub on: String,
    pub id: String,
    pub pr: Option<u64>,
    pub repo: Option<String>,
    pub since_ms: Option<u64>,
    /// The party or event that ends the wait, in words.
    pub ends_by: String,
}

/// The commands a handler returned for one event, and how many the engine admitted: a refused
/// or held effect is returned and not admitted, an empty fire is neither.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct FireCommands {
    pub returned: usize,
    pub admitted: usize,
}

/// The last effect of a task that failed, timed out or was lost, and why; a later success does not clear it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EffectFailure {
    pub effect: String,
    pub detail: String,
    pub at: u64,
}

/// An unbroken run of turns on which a task's declared facts were unavailable.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FactsRun {
    /// Engine clock at the run's first turn.
    pub since: u64,
    /// Engine clock at its latest turn.
    pub at: u64,
    pub turns: u64,
    pub why: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TaskStatus {
    pub name: String,
    pub mode: Mode,
    pub plane: Plane,
    /// Each declared effect and the plane a halt reads for it.
    pub effects: Vec<(String, Plane)>,
    pub state: Option<CarriedState>,
    /// Engine clock when the task last handled an event, and that event's own time.
    pub last_fired_at: Option<u64>,
    pub last_due_at: Option<u64>,
    pub lag_ms: Option<u64>,
    /// The earliest schedule row or timer waiting for a tag the task handles.
    pub next_due_at: Option<u64>,
    /// Engine clock when the task's own `<task>.observe` probe last answered `Ok`.
    pub observed_at: Option<u64>,
    pub last_outcome: Option<LastOutcome>,
    pub last_failure: Option<EffectFailure>,
    /// What its last fire returned and how much of it the engine took up.
    pub last_commands: Option<FireCommands>,
    /// Idempotency keys of its effects and probes with no outcome yet.
    pub in_flight: Vec<String>,
    /// Runs begun by an event of this wake, counting the events that started a run and not those it derived.
    pub runs_by_wake: BTreeMap<String, u64>,
    /// Runs the engine's sweep began, with no `store.changed` having named the row's reads, that went on to admit an act: the work a swallowed wake-up left behind.
    pub sweep_found: u64,
    /// The task's own refusal of its resolved config, which leaves it inert.
    pub refused: Option<String>,
    /// Why a restart left the task unwoken: its saved revision was absent, unreadable or ahead of the store. Its tick clears it.
    pub stalled: Option<String>,
    /// Set while the task's latest turn had no facts to decide from; the first turn that gets them clears it.
    pub facts_unavailable: Option<FactsRun>,
}

/// An engine check's report: when it last ran, how that ended and when it is next due.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CheckStatus {
    pub name: String,
    pub last_run_at: Option<u64>,
    /// `ok`, or the reason the last run failed; none before its first run.
    pub outcome: Option<String>,
    pub next_due_at: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ClassStatus {
    pub class: String,
    pub depth: usize,
    pub refusals: u64,
}

/// What the event shipper has lost: a full queue drops, a failed POST counts, neither is retried.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ShipStatus {
    #[serde(rename = "ship.dropped")]
    pub dropped: u64,
    #[serde(rename = "ship.failed")]
    pub failed: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SchedulerStatus {
    pub at: u64,
    /// When `run_slice` last returned `Ok` while the last commit the store answered was not a refusal; an idle
    /// slice counts, and `at` moves on failed turns too.
    pub passed_at: Option<u64>,
    #[serde(flatten)]
    pub ship: Option<ShipStatus>,
    pub halted: bool,
    /// Why and when the halt in force was given; none while running.
    pub halt: Option<HaltNote>,
    pub held: usize,
    pub store_views: StoreViewsStatus,
    pub tasks: Vec<TaskStatus>,
    pub checks: Vec<CheckStatus>,
    pub classes: Vec<ClassStatus>,
}

/// The reason a halt was given with, and the engine clock when it was taken.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct HaltNote {
    pub reason: String,
    pub at: u64,
}

/// Whether the store views are installed, and when they are not, why.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct StoreViewsStatus {
    pub installed: bool,
    pub error: Option<String>,
}

pub use crate::status_board::StatusBoard;

/// See [`Engine::restorable`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Restorable {
    /// (task, key) to what the carry holds under it.
    pub carries: BTreeMap<(String, String), String>,
    /// (task, timer or schedule id, or `due`) to the time it is armed for.
    pub deadlines: BTreeMap<(String, String), u64>,
}

/// The longest effect input, in bytes: a journal turn must commit inside spira-lc's 3 s service
/// deadline, and a bigger payload goes by path.
pub const EFFECT_INPUT_MAX: usize = 1 << 20;

pub type Classifier = Arc<dyn Fn(&EffectSpec) -> String + Send + Sync>;

/// The class an effect runs under when no classifier is given.
pub const DEFAULT_CLASS: &str = "host";

#[derive(Default)]
struct Track {
    state: Option<CarriedState>,
    fired_at: Option<u64>,
    due_at: Option<u64>,
    observed_at: Option<u64>,
    outcome: Option<LastOutcome>,
    failure: Option<EffectFailure>,
    commands: Option<FireCommands>,
    runs_by_wake: BTreeMap<String, u64>,
    sweep_found: u64,
    facts_run: Option<FactsRun>,
}

/// A task that declared its reads: what the engine knows of its tick, once the tick has run.
struct Ticking {
    wake: crate::event::Wake,
    stream: Option<StreamKey>,
    tag: String,
    body: String,
    last_tick_at: u64,
    /// Whether it has ever run: a min-gap counts from a run, never from the clock's zero.
    ran: bool,
    last_rev: Option<u64>,
    signal_at: Option<u64>,
    signal_cause: Option<RunCause>,
    /// A forge delivery that came while an effect of the task was in flight: it runs once none is.
    forge_deferred: Option<(u64, RunCause)>,
    /// When the effect in flight ended that held a forge delivery's run back.
    forge_ready: Option<u64>,
    due_at: Option<u64>,
    sweep_run: Option<EventId>,
    /// The row's `last_rev` before the sweep's run, and the revision that run was begun at.
    sweep_from: Option<u64>,
    sweep_at_rev: Option<u64>,
    /// A sweep's find, held until the next change or sweep says whether a wake was already carrying it.
    held: Option<Held>,
    /// Prefixes of the keys heard since the row's previous tick, and those heard before the sweep's own tick.
    heard: BTreeSet<String>,
    sweep_heard: BTreeSet<String>,
    /// Declared files heard since the task's previous tick: the delivery its next run carries.
    pending_files: BTreeSet<String>,
    /// The newest payload of each declared topic heard since the task's previous tick, and a wake held while an effect of the task was in flight.
    pending_topics: BTreeMap<String, String>,
    topic_deferred: Option<RunCause>,
    /// When each kind of forge delivery first woke the row, until a run decides and takes it.
    forge_heard: BTreeMap<ForgeKind, ForgeHeard>,
    /// The delivery not yet run: whichever run takes its keys is its run.
    forge_cause: Option<RunCause>,
    owed: Owed,
    /// Ids of the timers this task armed, whose rows are kept with its wake row.
    armed: BTreeSet<String>,
    /// Why the saved wake row could not be trusted: the task is not woken until its tick has run.
    stalled: Option<String>,
    /// Declared reads moved since the previous tick, for a task that asks for them: [`STORE_KEY_PREFIX`] each, or [`STORE_KEYS_OVERFLOW`] when there are more than the window.
    pending_keys: BTreeSet<String>,
}

const NEVER_SAVED: &str = "saved revision absent";

/// What a task that declared its reads keeps across a restart, under [`WAKE_KEY_PREFIX`] and its name.
#[derive(Serialize, Deserialize)]
struct WakeRow {
    rev: Option<u64>,
    stream: String,
    tag: String,
    body: String,
    due_at: Option<u64>,
    timers: Vec<ScheduleRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ran_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    owed: Vec<OwedDelivery>,
}

impl WakeRow {
    /// Whether a restart at the store's revision `now` would refuse this row's revision: it has none, or is ahead.
    fn stalls_against(&self, now: Option<u64>) -> bool {
        now.is_some_and(|now| self.rev.is_none_or(|saved| saved > now))
    }

    /// Whether `other` arms the same things; a changed body, a timer that fired, or one re-armed no more than `slack_ms` later is the same, and so is a due time moved no more than `slack_ms` later: a fire rides the next commit, and a restart before it re-fires the timer or the due time once.
    fn same_arming(&self, other: &WakeRow, slack_ms: u64) -> bool {
        let later = |r: &WakeRow| {
            r.timers
                .iter()
                .map(|t| (t.id.clone(), t.at))
                .collect::<BTreeMap<_, _>>()
        };
        let (mine, theirs) = (later(self), later(other));
        let due = match (self.due_at, other.due_at) {
            (Some(saved), Some(new)) => (saved..=saved.saturating_add(slack_ms)).contains(&new),
            (saved, new) => saved == new,
        };
        (&self.stream, &self.tag) == (&other.stream, &other.tag)
            && self.owed == other.owed
            && due
            && theirs.iter().all(|(id, new)| {
                mine.get(id).is_some_and(|at| {
                    (at.saturating_sub(slack_ms)..=at.saturating_add(slack_ms)).contains(new)
                })
            })
    }
}

/// A timer re-armed under its id up to this much later keeps its saved time: a restart fires it once early, as it would after any long gap.
const REARM_SLACK_MS: u64 = 60_000;

const WAKE_KEY_PREFIX: &str = "wake/";

struct Held {
    ev: Event,
    rev: u64,
    from: Option<u64>,
}

/// A name a writer stages a file under before the rename that lands it: a write to it is not the change.
fn is_staged_name(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once(".tmp").is_some_and(|(_, tail)| {
        tail.is_empty() || tail.len() >= 3 && tail.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

/// A unit's end is recorded under the unit that ended, every other message under its topic.
fn topic_cause(topic: &str) -> RunCause {
    match spira_pub::units::unit_of(topic) {
        Some(unit) => RunCause::new(CauseKind::Unit, unit),
        None => RunCause::new(CauseKind::Topic, topic),
    }
}

/// What a run's `Ctx::delivered` carries for each key a `Wake::keys` task declared that moved: this, then the key.
pub const STORE_KEY_PREFIX: &str = "store:";
/// What it carries instead when more keys moved than the window, or every view was reloaded.
pub const STORE_KEYS_OVERFLOW: &str = "store:*";
/// What the engine learned of a forge delivery when it heard it.
#[derive(Clone, Copy, Debug)]
struct ForgeHeard {
    journaled: u64,
    dispatched: u64,
    /// Whether an effect of the task was in flight when it was heard.
    held: bool,
    /// The milliseconds from made to journal that fell before the runtime had started, and the rest; none for a delivery that did not say when it was made.
    before: Option<(u64, u64)>,
}

/// A heard delivery as the run that carries it decided.
#[derive(Clone, Copy, Debug)]
struct ForgeRun {
    heard: ForgeHeard,
    ready: u64,
    due: u64,
    started: u64,
}

/// What it carries for a `forge.changed` the task declared a kind of: this, then the kind.
pub const FORGE_KIND_PREFIX: &str = "forge:";

/// The key a task hears for a forge change of `kind` on `repository`.
pub fn forge_delivery(kind: ForgeKind, repository: &str) -> String {
    format!("{FORGE_KIND_PREFIX}{}:{repository}", kind.as_str())
}

/// Adds the key saying what was last done to issue `number`, dropping what it replaces.
fn hear_issue(keys: &mut BTreeSet<String>, repository: &str, number: u64, action: &str) {
    let issue = format!("{}#{number}:", forge_delivery(ForgeKind::Issue, repository));
    keys.retain(|k| !k.starts_with(&issue));
    keys.insert(issue + action);
}

/// The part of `key` up to and including its first `/`.
fn key_prefix(key: &str) -> String {
    key.split_inclusive('/').next().unwrap_or(key).to_string()
}

/// The in-process sweep: every `every_ms`, run the ticks of tasks whose reads moved unseen.
struct Sweep {
    every_ms: u64,
    changes: Arc<dyn Changes>,
    at: u64,
}

pub trait Executor {
    fn submit(&mut self, id: &str, stream: &str, kind: EventKind) -> Result<()>;
    fn run_until_idle(&mut self) -> Result<()>;
    fn pending_effects(&self) -> Vec<PendingEffect>;
    /// `false` when the effect already has an outcome: the first outcome wins.
    fn complete(&mut self, key: &str, outcome: Outcome) -> Result<bool>;
}

pub struct Engine {
    journal: Arc<dyn Journal>,
    clock: Arc<dyn Clock>,
    regs: Vec<Registration>,
    seed: u64,
    projection: Projection,
    scheduler: Scheduler,
    pending: BTreeMap<String, PendingEffect>,
    sink: Arc<dyn WideSink>,
    marker: Arc<dyn Marker>,
    busy: Arc<Busy>,
    steps: Arc<Steps>,
    stall_limit: u32,
    suspects: BTreeMap<(EventId, String), u32>,
    attempts: BTreeMap<String, u32>,
    spent: BTreeMap<String, Spent>,
    baseline: Vec<(String, Value)>,
    started: Instant,
    /// The streams refused a dispatch.
    poison_seen: BTreeSet<StreamKey>,
    quarantined_here: BTreeSet<StreamKey>,
    set_aside: BTreeSet<EventId>,
    poison_read_at: Option<u64>,
    /// Every event waiting for its handlers, in the order it was made; `true` is memory-only.
    queue: VecDeque<(Event, bool)>,
    queued_ids: BTreeSet<EventId>,
    /// Submitters waiting to hear their event's turn committed, by submission id.
    replies: BTreeMap<String, Reply>,
    /// Submissions dispatched whose turn is not yet committed.
    uncommitted: Vec<String>,
    /// Journaled events made since the last committed turn.
    turn_events: Vec<String>,
    submitted: VecDeque<String>,
    submitted_ids: BTreeSet<String>,
    seq: u64,
    timers: BTreeMap<String, ScheduleRow>,
    memory_only: BTreeSet<String>,
    local_seq: u64,
    halted: bool,
    halt_note: Option<HaltNote>,
    /// The lease is not held. Never stored: a start learns it anew, and the halt is the operator's.
    standby: bool,
    /// The writes held since the halt, each an [`EFFECT_HELD`] event, in the order they were held.
    held: Vec<Event>,
    tracks: BTreeMap<String, Track>,
    owners: BTreeMap<String, String>,
    refusals: BTreeMap<String, u64>,
    classifier: Option<Classifier>,
    board: Option<Arc<StatusBoard>>,
    passed_at: Option<u64>,
    /// The last commit the store answered was a refusal.
    commit_refused: bool,
    /// Events in the projection ahead of their own dispatch: what a handler wrote on its own
    /// stream, placed right after the event that caused it.
    early: BTreeSet<EventId>,
    /// What the event being dispatched has had written on its stream so far; `true` is local.
    written: Vec<(Event, bool)>,
    /// The task that requested each effect not yet answered, as far as this run has seen.
    requesters: BTreeMap<String, String>,
    /// Effects an executor has taken and not yet started: waiting for a permit or a worker.
    /// Their deadline is not running, so `tick` never times them out.
    queued: BTreeSet<String>,
    rss: TurnRss,
    /// Each task's newest own-stream emit per (stream, kind): the carry stored under [`CARRY_KEY`], or as the rows of its codec.
    carries: BTreeMap<String, BTreeMap<(String, String), Event>>,
    dirty_carry: BTreeSet<String>,
    /// Each task's carry noted under its codec's tag since it last emitted one: what its next
    /// fetch reads its own carry from. Memory only, so a restart reads the emitted carry again.
    noted_carry: BTreeMap<String, String>,
    codecs: BTreeMap<String, RowCodec>,
    dirty_halt: bool,
    /// What every state key last committed says, as [`carry_signature`] reads it: a key is
    /// written only when this changes.
    kept: BTreeMap<(String, String), String>,
    /// The signatures of the state rows the turn in progress will commit.
    staged: BTreeMap<(String, String), String>,
    /// What the turn in progress will commit.
    turn: Turn,
    /// Requests whose row has committed: only these are offered to an executor.
    committed: BTreeSet<String>,
    /// The schedule row a fired event came from, and the request an outcome answers: both are
    /// recorded in the turn that dispatches the event.
    fire_of: BTreeMap<EventId, String>,
    /// The timer behind each queued local tick.
    tick_of: BTreeMap<EventId, ScheduleRow>,
    resolves: BTreeMap<EventId, String>,
    /// The wake of each recent event, and whether the event began a run (`true`) or derives from one.
    wakes: BTreeMap<EventId, (Wake, bool)>,
    wake_order: VecDeque<EventId>,
    /// The tick each stream was booted with: its later fires are sweeps.
    boot_tags: BTreeMap<String, String>,
    /// The boot tick each stream was started with, which a look hands again.
    boot_kinds: BTreeMap<String, EventKind>,
    ticking: BTreeMap<String, Ticking>,
    /// The wake rows the journal held at boot, applied once the store's revision is known.
    saved_wake: BTreeMap<String, String>,
    forgotten: BTreeSet<String>,
    dirty_wake: BTreeSet<String>,
    /// Tasks that ran and keep when: the saved time is brought forward if it lags past the slack.
    dirty_ran: BTreeSet<String>,
    /// Tasks whose last revision moved: it rides the next turn that commits anything.
    rev_pending: BTreeSet<String>,
    /// Tasks a timer or a due time fired for: their row is judged once the handler has run, when it has had its say on re-arming.
    fired_wake: BTreeSet<String>,
    restore_stalled: BTreeMap<String, String>,
    /// Every ticking task's declared files, each with the task's name and its delay for that file.
    file_index: crate::event::FileIndex<(String, Option<u64>, bool)>,
    sweep: Option<Sweep>,
    store_views: StoreViewsStatus,
    facts: Option<Arc<dyn crate::facts::FactSource>>,
    routine_units: Vec<String>,
    /// The repositories a `forge.changed` may wake rows for; every repository when `None`.
    forge_repos: Option<BTreeSet<String>>,
    /// When this engine finished opening: a delivery made before it waited out a restart.
    booted_ms: u64,
    /// The sweep-woken run each event belongs to, and the runs already counted as having found work.
    sweep_run: BTreeMap<EventId, EventId>,
    /// The highest `StoreChanged.rev` dispatched: what the source is known to have said.
    heard_rev: Option<u64>,
    /// The newest revision the source applied whose announcement never arrived, learned from the `after` of the next one.
    lost_rev: Option<u64>,
    sweep_counted: BTreeSet<EventId>,
    /// What began each run, for the events whose wake is remembered.
    causes: BTreeMap<EventId, RunCause>,
    /// The deliveries each deciding run took, by its tick, until the task first acts for them.
    forge_runs: BTreeMap<EventId, (String, BTreeMap<ForgeKind, ForgeRun>)>,
    /// The run in `forge_runs` each event descends from.
    forge_run_of: BTreeMap<EventId, EventId>,
}

impl Ticking {
    /// Arms the tick for what the subscription heard: the first thing heard sets when the one delivery runs, and what arrives before then joins it.
    fn arm(&mut self, now: u64, delay_ms: u64, cause: RunCause) {
        if self.stream.is_none() || self.signal_at.is_some() {
            return;
        }
        self.signal_cause = Some(cause);
        let paced = if self.ran {
            self.last_tick_at.saturating_add(self.wake.min_gap_ms)
        } else {
            0
        };
        self.signal_at = Some(now.saturating_add(delay_ms).max(paced));
    }

    /// Waits only the delay, never the min-gap, and brings forward a run armed for later.
    fn arm_past_gap(&mut self, now: u64, delay_ms: u64, cause: RunCause) {
        let at = now.saturating_add(delay_ms);
        if self.stream.is_none() || self.signal_at.is_some_and(|armed| armed <= at) {
            return;
        }
        self.signal_cause = Some(cause);
        self.signal_at = Some(at);
    }

    /// Arms one run, at once, for the deliveries a restart found owed: their keys and times are what hearing them left.
    fn owe_again(&mut self, owed: Vec<OwedDelivery>, now: u64) {
        for delivery in owed {
            let kind = delivery.kind;
            if !self.wake.forge.contains(&kind) || self.wake.delivery.delay_ms().is_none() {
                continue;
            }
            let heard = ForgeHeard {
                journaled: delivery.journaled,
                dispatched: now,
                held: false,
                before: delivery.before,
            };
            let first = self.forge_heard.entry(kind).or_insert(heard);
            if heard.journaled < first.journaled {
                *first = heard;
            }
            if self.wake.keys {
                self.pending_keys
                    .insert(forge_delivery(kind, &delivery.repository));
                for (number, action) in &delivery.issues {
                    hear_issue(
                        &mut self.pending_keys,
                        &delivery.repository,
                        *number,
                        action,
                    );
                }
            }
            let cause = RunCause::new(CauseKind::Forge, &delivery.repository);
            self.forge_cause = Some(cause.clone());
            self.signal_cause = Some(cause);
            self.signal_at = Some(now);
            self.owed.hear(delivery);
        }
    }

    /// The deliveries heard so far, for the run deciding at `now`. One still held by an effect waited behind it until now, and `window` never passes the delivery's own.
    fn take_forge(&mut self, now: u64) -> BTreeMap<ForgeKind, ForgeRun> {
        let released = self.forge_ready.take();
        let delay = self.wake.delivery.delay_ms().unwrap_or(0);
        std::mem::take(&mut self.forge_heard)
            .into_iter()
            .map(|(kind, heard)| {
                let ready = if heard.held {
                    released.unwrap_or(now)
                } else {
                    heard.dispatched
                }
                .max(heard.dispatched);
                let due = heard
                    .dispatched
                    .saturating_add(delay)
                    .clamp(ready, now.max(ready));
                let run = ForgeRun {
                    heard,
                    ready,
                    due,
                    started: now,
                };
                (kind, run)
            })
            .collect()
    }

    /// Whether the sweep may run this task for a store move: not when it reads no store key, and not when everything it heard under its reads was heard on demand.
    fn sweepable(&self) -> bool {
        if self.wake.reads.is_empty() {
            return false;
        }
        let on_demand = |p: &str| self.wake.delivery_of_read(p) == Delivery::OnDemand;
        if self.wake.reads.iter().all(|p| on_demand(p)) {
            return false;
        }
        let under = |h: &str, p: &str| h.starts_with(p) || p.starts_with(h);
        let mut related = self
            .heard
            .iter()
            .filter(|h| self.wake.reads.iter().any(|p| under(h, p)))
            .peekable();
        related.peek().is_none()
            || !related.all(|h| {
                self.wake
                    .reads
                    .iter()
                    .filter(|p| under(h, p))
                    .all(|p| on_demand(p))
            })
    }

    /// Whether the end of `unit` is a cause for this task. A clean end of a routine unit is a cause only for a task that names it, never for one declaring `*`.
    fn declares_unit(&self, unit: &str, clean: bool, routine: &[String]) -> bool {
        let quiet = clean && routine.iter().any(|r| crate::units::glob_match(r, unit));
        self.wake
            .units
            .iter()
            .any(|u| crate::units::glob_match(u, unit) && !(quiet && u == "*"))
    }

    fn pending_at(&self) -> Option<u64> {
        self.signal_at
            .into_iter()
            .chain(self.due_at)
            .chain(self.backstop_at())
            .min()
    }

    /// When the backstop pass falls due: one backstop period after the last tick of any cause.
    fn backstop_at(&self) -> Option<u64> {
        self.stream.as_ref()?;
        self.wake
            .backstop_ms
            .map(|b| self.last_tick_at.saturating_add(b))
    }

    /// The last run a restart must keep: only a min-gap or a backstop counts from it, and one no longer than the slack the saved time may lag by has passed anyway.
    fn ran_at(&self) -> Option<u64> {
        (self.wake.min_gap_ms.max(self.wake.backstop_ms.unwrap_or(0)) > REARM_SLACK_MS)
            .then_some(self.last_tick_at)
    }
}

/// What a whole-carry row holds once its task is kept as rows: no events.
const LEGACY_SPENT: &str = "[]";

/// What a carry says without the ids, causes and times of the events that carry it: the same
/// state emitted again is no change, and writes nothing.
fn carry_signature<'a>(events: impl Iterator<Item = &'a Event>) -> String {
    let parts: Vec<(&str, &str, &str)> = events
        .map(|e| {
            (
                e.stream.0.as_str(),
                e.kind.tag.as_str(),
                e.kind.body.as_str(),
            )
        })
        .collect();
    serde_json::to_string(&parts).unwrap_or_default()
}

fn mix(seed: u64, parts: &[&str]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64 ^ seed;
    for p in parts {
        for b in p.bytes().chain(std::iter::once(0xff)) {
            h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

fn panic_message(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "handler panicked".into())
}

/// How `Engine::open` treats a journal that cannot tell. Each ask has a slot of `call_ms`: one that
/// failed sooner waits out the rest of its slot on `ready`, and one that used its slot is asked again
/// at once. Asking stops once `bound_ms` is spent, waits and asks together (the last wait is cut short
/// to fit); the error names `store`, the attempts, the time spent and the journal's last words.
#[derive(Clone)]
pub struct BootRetry {
    pub call_ms: u64,
    pub bound_ms: u64,
    pub store: String,
    /// Returns when the store says it is ready to answer, or once the milliseconds given have passed.
    pub ready: Arc<dyn Fn(u64) + Send + Sync>,
}

impl BootRetry {
    /// Ask once: the policy of a caller that has no store to wait for.
    pub fn once() -> Self {
        BootRetry {
            call_ms: 0,
            bound_ms: 0,
            store: String::new(),
            ready: Arc::new(|_| {}),
        }
    }

    fn read<T>(&self, clock: &dyn Clock, mut ask: impl FnMut() -> Result<T>) -> Result<T> {
        let began = clock.now_ms();
        let spent = || clock.now_ms().saturating_sub(began);
        let mut attempts = 0u32;
        loop {
            let asked = clock.now_ms();
            let answer = ask();
            attempts += 1;
            let took = clock.now_ms().saturating_sub(asked);
            match answer {
                Err(e) if e.is_cannot_tell() => {
                    if spent() >= self.bound_ms {
                        return Err(RuntimeError::new(format!(
                            "{}: still cannot tell after {attempts} attempt(s) over {} ms: {}",
                            self.store,
                            spent(),
                            e.0
                        )));
                    }
                    let wait = self
                        .call_ms
                        .saturating_sub(took)
                        .min(self.bound_ms - spent());
                    if wait > 0 {
                        (self.ready)(wait);
                    }
                }
                other => return other,
            }
        }
    }
}

impl Engine {
    pub fn open(
        journal: Arc<dyn Journal>,
        clock: Arc<dyn Clock>,
        regs: Vec<Registration>,
        seed: u64,
    ) -> Result<Self> {
        Self::open_with(journal, clock, regs, seed, BootRetry::once())
    }

    /// Rebuild from what the store kept: each task's carry, the halt, the effects still waiting
    /// for an outcome and the schedule rows not yet fired. No event is replayed.
    pub fn open_with(
        journal: Arc<dyn Journal>,
        clock: Arc<dyn Clock>,
        regs: Vec<Registration>,
        seed: u64,
        retry: BootRetry,
    ) -> Result<Self> {
        if let Some((r, c)) = regs.iter().find_map(|r| {
            r.wake
                .as_ref()
                .and_then(|w| w.undeclared_cause())
                .map(|c| (r, c))
        }) {
            return Err(RuntimeError::refused(format!("task {} sets a delivery for {c:?}, which it does not declare in its reads or files", r.name)));
        }
        let codecs = regs
            .iter()
            .filter_map(|r| r.rows.map(|c| (r.name.clone(), c)))
            .collect();
        let ticking: BTreeMap<String, Ticking> = regs
            .iter()
            .filter_map(|r| {
                r.wake.clone().map(|wake| {
                    (
                        r.name.clone(),
                        Ticking {
                            wake,
                            stream: None,
                            tag: String::new(),
                            body: String::new(),
                            last_tick_at: 0,
                            ran: false,
                            last_rev: None,
                            signal_at: None,
                            signal_cause: None,
                            forge_deferred: None,
                            forge_ready: None,
                            pending_topics: BTreeMap::new(),
                            topic_deferred: None,
                            due_at: None,
                            sweep_run: None,
                            sweep_from: None,
                            sweep_at_rev: None,
                            held: None,
                            heard: BTreeSet::new(),
                            sweep_heard: BTreeSet::new(),
                            pending_files: BTreeSet::new(),
                            pending_keys: BTreeSet::new(),
                            forge_heard: BTreeMap::new(),
                            forge_cause: None,
                            owed: Owed::default(),
                            armed: BTreeSet::new(),
                            stalled: None,
                        },
                    )
                })
            })
            .collect();
        let file_index = crate::event::FileIndex::new(ticking.iter().flat_map(
            |(name, t): (&String, &Ticking)| {
                t.wake.files.iter().map(move |f| {
                    (
                        f.clone(),
                        (
                            name.clone(),
                            t.wake.delivery_of_file(f).delay_ms(),
                            t.wake.arrivals.contains(f),
                        ),
                    )
                })
            },
        ));
        let mut e = Engine {
            journal,
            clock,
            regs,
            seed,
            projection: Projection::default(),
            scheduler: Scheduler::new(seed),
            pending: BTreeMap::new(),
            sink: Arc::new(NullSink),
            marker: Arc::new(NullMarker),
            busy: Arc::new(Busy::default()),
            steps: Arc::new(Steps::default()),
            stall_limit: 2,
            suspects: BTreeMap::new(),
            attempts: BTreeMap::new(),
            spent: BTreeMap::new(),
            baseline: vec![],
            started: Instant::now(),
            poison_seen: BTreeSet::new(),
            quarantined_here: BTreeSet::new(),
            set_aside: BTreeSet::new(),
            poison_read_at: None,
            queue: VecDeque::new(),
            queued_ids: BTreeSet::new(),
            replies: BTreeMap::new(),
            uncommitted: vec![],
            turn_events: vec![],
            submitted: VecDeque::new(),
            submitted_ids: BTreeSet::new(),
            seq: 0,
            timers: BTreeMap::new(),
            memory_only: BTreeSet::new(),
            local_seq: 0,
            halted: false,
            halt_note: None,
            standby: false,
            held: vec![],
            tracks: BTreeMap::new(),
            owners: BTreeMap::new(),
            refusals: BTreeMap::new(),
            classifier: None,
            board: None,
            passed_at: None,
            commit_refused: false,
            early: BTreeSet::new(),
            written: vec![],
            requesters: BTreeMap::new(),
            queued: BTreeSet::new(),
            rss: TurnRss::default(),
            carries: BTreeMap::new(),
            dirty_carry: BTreeSet::new(),
            noted_carry: BTreeMap::new(),
            codecs,
            dirty_halt: false,
            kept: BTreeMap::new(),
            staged: BTreeMap::new(),
            turn: Turn::default(),
            committed: BTreeSet::new(),
            fire_of: BTreeMap::new(),
            tick_of: BTreeMap::new(),
            resolves: BTreeMap::new(),
            wakes: BTreeMap::new(),
            wake_order: VecDeque::new(),
            boot_tags: BTreeMap::new(),
            boot_kinds: BTreeMap::new(),
            causes: BTreeMap::new(),
            forge_runs: BTreeMap::new(),
            forge_run_of: BTreeMap::new(),
            ticking,
            saved_wake: BTreeMap::new(),
            forgotten: BTreeSet::new(),
            dirty_wake: BTreeSet::new(),
            dirty_ran: BTreeSet::new(),
            rev_pending: BTreeSet::new(),
            fired_wake: BTreeSet::new(),
            restore_stalled: BTreeMap::new(),
            file_index,
            sweep: None,
            store_views: StoreViewsStatus::default(),
            facts: None,
            routine_units: Vec::new(),
            forge_repos: None,
            booted_ms: 0,
            sweep_run: BTreeMap::new(),
            heard_rev: None,
            lost_rev: None,
            sweep_counted: BTreeSet::new(),
        };
        let boot = retry.read(e.clock.as_ref(), || e.journal.boot())?;
        let mut legacy: BTreeMap<String, StateRow> = BTreeMap::new();
        let mut keyed: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        let known: BTreeSet<String> = e.regs.iter().map(|r| r.name.clone()).collect();
        for row in boot.state {
            let owner = row
                .task
                .eq(SCHEDULER_TASK)
                .then(|| row.skey.strip_prefix(WAKE_KEY_PREFIX))
                .flatten()
                .unwrap_or(&row.task);
            if owner != SCHEDULER_TASK && !known.contains(owner) {
                e.forgotten.insert(owner.to_string());
                e.turn.tasks.insert(row.task.clone());
                e.turn.cleared.push((row.task, row.skey));
                continue;
            }
            if let Some(name) = row
                .task
                .eq(SCHEDULER_TASK)
                .then(|| row.skey.strip_prefix(WAKE_KEY_PREFIX))
                .flatten()
            {
                e.kept
                    .insert((row.task.clone(), row.skey.clone()), row.value.clone());
                e.saved_wake.insert(name.to_string(), row.value);
                continue;
            }
            if e.codecs.contains_key(&row.task) {
                e.kept
                    .insert((row.task.clone(), row.skey.clone()), row.value.clone());
                if row.skey == CARRY_KEY {
                    legacy.insert(row.task.clone(), row);
                } else {
                    if row.value.is_empty() {
                        e.turn.cleared.push((row.task.clone(), row.skey));
                    } else {
                        keyed
                            .entry(row.task.clone())
                            .or_default()
                            .insert(row.skey, row.value);
                    }
                }
                continue;
            }
            e.restore(&row)?;
        }
        e.restore_keyed(legacy, keyed)?;
        let (stale, live): (Vec<EffectRow>, Vec<EffectRow>) = boot
            .effects
            .into_iter()
            .partition(|r| !known.contains(&r.task));
        for row in stale {
            e.forgotten.insert(row.task.clone());
            e.turn.tasks.insert(row.task);
            e.turn.resolved.push(row.request_id);
        }
        let lost: Vec<String> = live.iter().map(|r| r.request_id.clone()).collect();
        let boot_effects = live;
        for row in boot_effects {
            e.restore_effect(row)?;
        }
        for key in lost {
            e.complete(&key, Outcome::Lost)?;
        }
        for row in boot.schedules {
            e.scheduler.insert(row);
        }
        e.booted_ms = e.clock.now_ms();
        Ok(e)
    }

    fn restore(&mut self, row: &StateRow) -> Result<()> {
        let bad = |what: &str, err: serde_json::Error| {
            RuntimeError::new(format!(
                "kept {what} of {} is not readable: {err}",
                row.task
            ))
        };
        match (row.task.as_str(), row.skey.as_str()) {
            (SCHEDULER_TASK, HALTED_KEY) => self.halted = row.value == "1",
            (SCHEDULER_TASK, HALT_NOTE_KEY) => {
                self.halt_note = serde_json::from_str::<Option<HaltNote>>(&row.value)
                    .map_err(|e| bad(HALT_NOTE_KEY, e))?
            }
            (SCHEDULER_TASK, HELD_KEY) => {
                self.held = serde_json::from_str(&row.value).map_err(|e| bad(HELD_KEY, e))?;
                for held in &self.held {
                    self.projection.push(held);
                }
            }
            (_, CARRY_KEY) => {
                let events: Vec<Event> =
                    serde_json::from_str(&row.value).map_err(|e| bad(CARRY_KEY, e))?;
                for ev in events {
                    self.projection.push(&ev);
                    self.carry(&row.task, &ev.stream, &ev.kind);
                    self.carries
                        .entry(row.task.clone())
                        .or_default()
                        .insert((ev.stream.0.clone(), ev.kind.tag.clone()), ev);
                }
            }
            _ => {}
        }
        let sig = if row.skey == CARRY_KEY {
            carry_signature(
                self.carries
                    .get(&row.task)
                    .map(|c| c.values())
                    .into_iter()
                    .flatten(),
            )
        } else {
            row.value.clone()
        };
        self.kept.insert((row.task.clone(), row.skey.clone()), sig);
        Ok(())
    }

    /// A task kept as rows is rebuilt from its rows alone; the whole-carry row of an older
    /// store is read only while no row of the task exists. A task whose codec keeps none of its
    /// rows has them deleted by the first turn, whichever task it is.
    fn restore_keyed(
        &mut self,
        mut legacy: BTreeMap<String, StateRow>,
        mut keyed: BTreeMap<String, BTreeMap<String, String>>,
    ) -> Result<()> {
        for task in self.codecs.keys().cloned().collect::<Vec<_>>() {
            let codec = self.codecs[&task];
            let Some(rows) = keyed
                .remove(&task)
                .map(|r| {
                    r.into_iter()
                        .filter(|(_, v)| !v.is_empty())
                        .collect::<BTreeMap<_, _>>()
                })
                .filter(|r| !r.is_empty())
            else {
                if let Some(row) = legacy.remove(&task) {
                    self.restore(&row)?;
                    self.kept
                        .insert((task.clone(), CARRY_KEY.into()), row.value);
                    self.dirty_carry.insert(task);
                }
                continue;
            };
            if (codec.split)(&(codec.join)(&rows)).is_empty() {
                self.turn
                    .cleared
                    .extend(rows.into_keys().map(|skey| (task.clone(), skey)));
                continue;
            }
            let id = derive_id(format!("boot/{task}/{}/{}", codec.stream, codec.tag));
            let kind = EventKind::new(codec.tag, &(codec.join)(&rows));
            let ev = Event {
                id: EventId(id.clone()),
                stream: StreamKey(codec.stream.into()),
                kind,
                at: self.clock.now_ms(),
                cause: None,
                correlation: CorrelationId(id),
            };
            self.projection.push(&ev);
            self.carry(&task, &ev.stream, &ev.kind);
            self.carries
                .entry(task)
                .or_default()
                .insert((ev.stream.0.clone(), ev.kind.tag.clone()), ev);
        }
        Ok(())
    }

    fn restore_effect(&mut self, row: EffectRow) -> Result<()> {
        let class = self.class_of(&row.spec);
        self.refusals.entry(class).or_insert(0);
        self.owners.insert(row.request_id.clone(), row.task.clone());
        self.requesters
            .insert(row.request_id.clone(), row.task.clone());
        self.committed.insert(row.request_id.clone());
        let correlation = CorrelationId(row.request_id.clone());
        // A handler learns which effect an outcome answers by reading its request from the view.
        let body = RequestBody {
            spec: row.spec.clone(),
            deadline_at: row.deadline_at,
            task: Some(row.task.clone()),
        };
        let body = serde_json::to_string(&body).map_err(|e| {
            RuntimeError::new(format!(
                "kept effect {} of {} does not encode: {e}",
                row.request_id, row.task
            ))
        })?;
        let kind = EventKind::new(EFFECT_REQUESTED, &body);
        self.projection.push(&Event {
            id: EventId(row.request_id.clone()),
            stream: row.stream.clone(),
            kind,
            at: row.requested_at,
            cause: None,
            correlation: correlation.clone(),
        });
        self.pending.insert(
            row.request_id.clone(),
            PendingEffect {
                key: row.request_id,
                task: row.task,
                stream: row.stream,
                spec: row.spec,
                deadline_at: row.deadline_at,
                requested_at: row.requested_at,
                correlation,
            },
        );
        Ok(())
    }

    /// Names the effector class of an effect, for `status`.
    pub fn with_classifier(mut self, c: Classifier) -> Self {
        self.classifier = Some(c);
        self
    }

    /// Turns on the wake mechanism: a task with a [`crate::event::Wake`] runs when a
    /// `store.changed` names a key it reads, and every `every_ms` the engine runs, in memory,
    /// the ones whose reads moved since their last tick. Without it every task runs as today.
    pub fn with_sweep(mut self, every_ms: u64, changes: Arc<dyn Changes>) -> Self {
        let at = self.clock.now_ms().saturating_add(every_ms);
        let store_rev = changes.rev();
        self.sweep = Some(Sweep {
            every_ms,
            changes,
            at,
        });
        self.store_views = StoreViewsStatus {
            installed: true,
            error: None,
        };
        self.restore_wakes(store_rev);
        self
    }

    /// An engine without store views: a row is still woken by its files, units, topics and forge kinds and by its deadlines, and the status says why there are no store views.
    pub fn without_store_views(mut self, error: &str) -> Self {
        self.store_views = StoreViewsStatus {
            installed: false,
            error: Some(error.to_string()),
        };
        self.restore_wakes(None);
        self
    }

    /// Where the facts a task declares are fetched from before its handler is called; without one a declaring task is handed an error.
    pub fn with_facts(mut self, source: Arc<dyn crate::facts::FactSource>) -> Self {
        self.facts = Some(source);
        self
    }

    pub fn with_forge_repos(mut self, repos: BTreeSet<String>) -> Self {
        self.forge_repos = Some(repos);
        self
    }

    /// Gives each task its saved wake row back; a task whose saved revision is absent, unreadable or past the store's is named and left unwoken.
    /// Its deadlines are times, and its owed deliveries are GitHub's, which no revision decides, so a row that parses keeps both.
    fn restore_wakes(&mut self, store_rev: Option<u64>) {
        let (mut stalled, now) = (BTreeMap::new(), self.clock.now_ms());
        for name in self.ticking.keys().cloned().collect::<Vec<_>>() {
            let (row, distrust) = match self.saved_wake.remove(&name) {
                None => (None, Some(NEVER_SAVED.to_string())),
                Some(raw) => match serde_json::from_str::<WakeRow>(&raw) {
                    Err(e) => (None, Some(format!("saved revision unreadable: {e}"))),
                    Ok(row) => {
                        let why = match (row.rev, store_rev) {
                            (None, _) => Some("saved revision missing".to_string()),
                            (_, None) => Some(
                                "the store's revision is unreadable, so the saved one cannot be checked"
                                    .to_string(),
                            ),
                            (Some(saved), Some(store)) if saved > store => Some(format!(
                                "saved revision {saved} is ahead of the store's {store}"
                            )),
                            _ => None,
                        };
                        (Some(row), why)
                    }
                },
            };
            let Some(t) = self.ticking.get_mut(&name) else {
                continue;
            };
            if let Some(why) = &distrust {
                stalled.insert(name.clone(), why.clone());
                t.stalled = Some(why.clone());
            }
            let Some(row) = row else {
                continue;
            };
            if distrust.is_none() {
                let stream = StreamKey(row.stream);
                self.boot_tags.insert(stream.0.clone(), row.tag.clone());
                (t.stream, t.tag, t.body, t.last_rev) = (Some(stream), row.tag, row.body, row.rev);
            }
            t.due_at = row.due_at;
            t.last_tick_at = row.ran_at.map_or(0, |at| at.min(now));
            t.ran = row.ran_at.is_some();
            for mut timer in row.timers {
                timer.at = timer.at.max(now);
                t.armed.insert(timer.id.clone());
                self.timers.insert(timer.id.clone(), timer);
            }
            t.owe_again(row.owed, now);
        }
        self.restore_stalled = stalled;
    }

    fn wake_row_of(&self, name: &str) -> Option<WakeRow> {
        let t = self.ticking.get(name)?;
        let timers = t
            .armed
            .iter()
            .filter_map(|id| self.timers.get(id).cloned())
            .collect();
        Some(WakeRow {
            rev: t.last_rev,
            stream: t.stream.as_ref()?.0.clone(),
            tag: t.tag.clone(),
            body: t.body.clone(),
            due_at: t.due_at,
            timers,
            ran_at: t.ran_at(),
            owed: t.owed.saved(),
        })
    }

    /// Units that end on a timer whatever the world is doing: a clean end of one wakes only a task that names it.
    pub fn with_routine_units(mut self, patterns: Vec<String>) -> Self {
        self.routine_units = patterns;
        self
    }

    /// Receives `status()` at the end of every `run_until_idle`.
    pub fn with_status_board(mut self, board: Arc<StatusBoard>) -> Self {
        board.begin_record(self.clock.now_ms());
        self.board = Some(board);
        self
    }

    fn class_of(&self, spec: &EffectSpec) -> String {
        self.classifier
            .as_ref()
            .map_or_else(|| DEFAULT_CLASS.to_string(), |c| c(spec))
    }

    /// The host's effector class `class` was full when it offered effect `key`.
    pub fn note_deferred(&mut self, key: &str, class: &str) {
        *self.refusals.entry(class.into()).or_insert(0) += 1;
        if let Some(owner) = self.owners.get(key) {
            self.tracks.entry(owner.clone()).or_default().outcome = Some(LastOutcome::Deferred);
        }
    }

    /// What a restart is to hand back: each task's carry and its armed deadlines.
    pub fn restorable(&self) -> Restorable {
        let mut out = Restorable::default();
        for (task, events) in &self.carries {
            for ((stream, tag), ev) in events {
                match self.codecs.get(task) {
                    Some(codec) => out.carries.extend(
                        (codec.split)(&ev.kind.body)
                            .into_iter()
                            .map(|(k, v)| ((task.clone(), k), v)),
                    ),
                    None => {
                        out.carries.insert(
                            (task.clone(), format!("{stream}/{tag}")),
                            ev.kind.body.clone(),
                        );
                    }
                }
            }
        }
        for (name, t) in &self.ticking {
            let timers = t
                .armed
                .iter()
                .filter_map(|id| self.timers.get(id))
                .map(|r| ((name.clone(), r.id.clone()), r.at));
            out.deadlines
                .extend(timers.chain(t.due_at.map(|at| ((name.clone(), "due".to_string()), at))));
        }
        out.deadlines.extend(
            self.scheduler
                .rows()
                .map(|r| ((SCHEDULER_TASK.to_string(), r.id.clone()), r.at)),
        );
        out
    }

    pub fn status(&self) -> SchedulerStatus {
        let rows: Vec<&ScheduleRow> = self.scheduler.rows().chain(self.timers.values()).collect();
        let mut tasks: Vec<TaskStatus> = self
            .regs
            .iter()
            .map(|r| {
                let t = self.tracks.get(&r.name);
                let interests = r.handler.interests();
                TaskStatus {
                    name: r.name.clone(),
                    mode: r.mode,
                    plane: r.plane,
                    effects: r
                        .effects
                        .iter()
                        .map(|e| (e.to_string(), r.plane_of(e)))
                        .collect(),
                    state: t.and_then(|t| t.state.clone()),
                    last_fired_at: t.and_then(|t| t.fired_at),
                    last_due_at: t.and_then(|t| t.due_at),
                    lag_ms: t.and_then(|t| Some(t.fired_at?.saturating_sub(t.due_at?))),
                    next_due_at: rows
                        .iter()
                        .filter(|row| interests.contains(&row.kind.tag.as_str()))
                        .map(|row| row.at)
                        .chain(
                            self.ticking
                                .get(&r.name)
                                .filter(|t| t.stream.is_some())
                                .and_then(|t| t.pending_at()),
                        )
                        .chain(
                            self.ticking
                                .get(&r.name)
                                .filter(|t| t.wake.period_ms.is_none())
                                .and_then(|_| self.sweep.as_ref().map(|w| w.at)),
                        )
                        .min(),
                    observed_at: t.and_then(|t| t.observed_at),
                    last_outcome: t.and_then(|t| t.outcome),
                    last_failure: t.and_then(|t| t.failure.clone()),
                    last_commands: t.and_then(|t| t.commands),
                    in_flight: self
                        .pending
                        .keys()
                        .filter(|k| self.owners.get(*k) == Some(&r.name))
                        .cloned()
                        .collect(),
                    runs_by_wake: t.map(|t| t.runs_by_wake.clone()).unwrap_or_default(),
                    sweep_found: t.map_or(0, |t| t.sweep_found),
                    refused: r.refused.clone(),
                    stalled: self.ticking.get(&r.name).and_then(|t| t.stalled.clone()),
                    facts_unavailable: t.and_then(|t| t.facts_run.clone()),
                }
            })
            .collect();
        let is_check = |name: &str| self.regs.iter().any(|r| r.check && r.name == name);
        let checks = tasks
            .iter()
            .filter(|t| is_check(&t.name))
            .map(|t| CheckStatus {
                name: t.name.clone(),
                last_run_at: t.last_fired_at,
                outcome: t.last_outcome.map(|o| match (o, &t.last_failure) {
                    (LastOutcome::Failed | LastOutcome::TimedOut, Some(f)) => f.detail.clone(),
                    (LastOutcome::Failed, None) => "failed".into(),
                    (LastOutcome::TimedOut, None) => "timed out".into(),
                    _ => "ok".into(),
                }),
                next_due_at: t.next_due_at,
            })
            .collect();
        tasks.retain(|t| !is_check(&t.name));
        let mut classes: BTreeMap<String, ClassStatus> = self
            .refusals
            .iter()
            .map(|(c, n)| {
                (
                    c.clone(),
                    ClassStatus {
                        class: c.clone(),
                        depth: 0,
                        refusals: *n,
                    },
                )
            })
            .collect();
        for p in self.pending.values() {
            let c = self.class_of(&p.spec);
            classes
                .entry(c.clone())
                .or_insert_with(|| ClassStatus {
                    class: c,
                    depth: 0,
                    refusals: 0,
                })
                .depth += 1;
        }
        SchedulerStatus {
            at: self.clock.now_ms(),
            passed_at: self.passed_at,
            ship: self.ship_status(),
            halted: self.halted,
            halt: self.halt_note.clone().filter(|_| self.halted),
            held: self.held.len(),
            store_views: self.store_views.clone(),
            tasks,
            checks,
            classes: classes.into_values().collect(),
        }
    }

    fn ship_status(&self) -> Option<ShipStatus> {
        self.journal.shipped().map(|c| ShipStatus {
            dropped: c.dropped(),
            failed: c.failed(),
        })
    }

    fn publish(&self) {
        if let Some(b) = &self.board {
            b.put(self.status());
        }
    }

    pub fn with_sink(mut self, sink: Arc<dyn WideSink>) -> Self {
        self.sink = sink;
        for name in std::mem::take(&mut self.forgotten) {
            let w = self.unit("boot.forgot_task", None);
            w.set("task", name.as_str());
            self.finish(&w);
        }
        self
    }

    /// Fields every wide event carries (runtime version, config hash, ...).
    pub fn with_baseline(mut self, fields: Vec<(String, Value)>) -> Self {
        self.baseline = fields;
        self
    }

    /// The probe the host reads to tell a parked handler from a turn waiting on I/O.
    pub fn busy(&self) -> Arc<Busy> {
        self.busy.clone()
    }

    /// The step the turn is in, for the host to name when a turn overruns.
    pub fn steps(&self) -> Arc<Steps> {
        self.steps.clone()
    }

    pub fn with_busy(mut self, busy: Arc<Busy>) -> Self {
        self.busy = busy;
        self
    }

    /// Restarts a handler call may stall through before its stream is quarantined.
    pub fn with_stall_limit(mut self, limit: u32) -> Self {
        self.stall_limit = limit;
        self
    }

    /// Adopts the marker. One left by a previous run is a call that never returned: it counts
    /// as a stall of that (event, handler) and is reported as a restart.
    pub fn with_marker(mut self, marker: Arc<dyn Marker>) -> Result<Self> {
        self.marker = marker;
        if let Some(m) = self.marker.take()? {
            let stalls = m.stalls + 1;
            self.suspects
                .insert((m.event.clone(), m.handler.clone()), stalls);
            let w = self.unit("watchdog.restart", None);
            w.set("event.id", m.event.0.as_str());
            w.set("event.stream", m.stream.0.as_str());
            w.set("handler", m.handler.as_str());
            w.set("stall.count", stalls);
            w.set("outcome", "restarted");
            self.finish(&w);
        }
        Ok(self)
    }

    /// The executor has taken effect `key` and will start it once its class has a permit. Until
    /// [`note_attempt`](Self::note_attempt) its deadline does not run: queue wait never times
    /// an effect out.
    pub fn note_queued(&mut self, key: &str) {
        if self.pending.contains_key(key) {
            self.queued.insert(key.into());
        }
    }

    /// What the effect `key` spent, written on its `effect` record when it completes.
    pub fn note_spent(&mut self, key: &str, spent: Spent) {
        // An answer for an effect already completed has no record to go on, and would never leave.
        if self.pending.contains_key(key) {
            self.spent.insert(key.into(), spent);
        }
    }

    /// A second `effect` record for one that timed out: its `timed_out` record was written while
    /// its runner still ran, so what it spent is only known now.
    pub fn note_late_return(&mut self, late: &LateReturn) {
        let w = self.unit("effect", None);
        w.set("task", late.task.as_str());
        w.set("effect.kind", late.effect.as_str());
        w.set("effect.key", late.effect_key.as_str());
        w.set("effect.idempotency_key", late.key.as_str());
        w.set("effect.outcome", "returned_late");
        if let Some(us) = late.cpu_us {
            w.set("effect.cpu_us", us);
        }
        if let Some(n) = late.read_calls {
            w.set("effect.read_calls", n);
        }
        self.finish(&w);
    }

    /// The executor started the runner for effect `key`; its deadline counts from now.
    pub fn note_attempt(&mut self, key: &str) {
        *self.attempts.entry(key.into()).or_insert(0) += 1;
        self.queued.remove(key);
        let now = self.clock.now_ms();
        if let Some(p) = self.pending.get_mut(key) {
            p.deadline_at = now.saturating_add(p.spec.deadline_ms);
        }
    }

    /// The deadline of every effect whose deadline is running.
    fn running_deadlines(&self) -> impl Iterator<Item = (u64, &String)> {
        self.pending
            .values()
            .filter(|p| !self.queued.contains(&p.key))
            .map(|p| (p.deadline_at, &p.key))
    }

    fn unit(&self, unit: &str, ev: Option<&Event>) -> Wide {
        let w = Wide::default();
        w.set("unit", unit);
        for (k, v) in &self.baseline {
            w.set(k, v.clone());
        }
        w.set("process.rss_kb", self.rss.get());
        w.set(
            "process.uptime_ms",
            self.started.elapsed().as_millis() as u64,
        );
        if let Some(e) = ev {
            w.set("event.id", e.id.0.as_str());
            w.set("event.stream", e.stream.0.as_str());
            w.set("event.kind", e.kind.tag.as_str());
            w.set("event.at", e.at);
            w.set("wake", self.wake_of(&e.id).0.as_str());
            if let Some(c) = &e.cause {
                w.set("event.cause", c.0.as_str());
            }
            w.set("correlation.id", e.correlation.0.as_str());
        }
        w.set("dispatch.queued", self.queue.len() as u64);
        if let Some(c) = self.journal.shipped() {
            w.set("ship.dropped", c.dropped());
            w.set("ship.failed", c.failed());
        }
        w
    }

    fn finish(&self, w: &Wide) {
        let fields: Fields = w.take();
        self.sink.emit(&fields);
    }

    fn track_effect(&mut self, ev: &Event) -> Result<()> {
        if ev.kind.tag == EFFECT_REQUESTED {
            let b: RequestBody = serde_json::from_str(&ev.kind.body)
                .map_err(|e| RuntimeError::new(format!("bad effect request {}: {e}", ev.id.0)))?;
            let class = self.class_of(&b.spec);
            self.refusals.entry(class).or_insert(0);
            let task = b.task.unwrap_or_default();
            self.pending.insert(
                ev.id.0.clone(),
                PendingEffect {
                    key: ev.id.0.clone(),
                    task,
                    stream: ev.stream.clone(),
                    spec: b.spec,
                    deadline_at: b.deadline_at,
                    requested_at: ev.at,
                    correlation: ev.correlation.clone(),
                },
            );
        } else if is_outcome(&ev.kind.tag) {
            if let Some(c) = &ev.cause {
                self.pending.remove(&c.0);
                self.queued.remove(&c.0);
            }
        }
        Ok(())
    }

    /// Refuses an input over [`EFFECT_INPUT_MAX`]: `task` hears a failed outcome, and neither
    /// it nor the request it answers is journaled.
    fn refuse_input(
        &mut self,
        task: &str,
        stream: &StreamKey,
        spec: EffectSpec,
        cause: &Event,
        at: u64,
    ) -> Result<()> {
        let bytes = spec.input.len();
        let w = self.unit("effect.refused", Some(cause));
        w.set("handler", task);
        w.set("effect.kind", spec.name.as_str());
        w.set("effect.key", spec.key.as_str());
        w.set("effect.refusal", "input_over_bound");
        w.set("effect.input_bytes", bytes as u64);
        w.set("effect.input_max", EFFECT_INPUT_MAX as u64);
        w.set("outcome", "refused");
        self.finish(&w);
        let detail = format!(
            "{task}: effect {} input is {bytes} bytes, over the {EFFECT_INPUT_MAX}-byte bound",
            spec.name
        );
        let deadline_at = at.saturating_add(spec.deadline_ms);
        let spec_name = spec.name.clone();
        let spec = EffectSpec {
            input: String::new(),
            ..spec
        };
        let body = serde_json::to_string(&RequestBody {
            spec,
            deadline_at,
            task: Some(task.into()),
        })
        .map_err(|e| RuntimeError::new(e.to_string()))?;
        let req = self.local_event(
            stream,
            EventKind::new(EFFECT_REQUESTED, &body),
            at,
            Some(cause),
        );
        self.push_local(&req);
        self.journal.record_memory_only(&req);
        self.requesters.insert(req.id.0.clone(), task.into());
        let failed = self.local_event(
            stream,
            EventKind::new(EFFECT_FAILED, &detail),
            at,
            Some(&req),
        );
        self.enqueue_local(failed);
        let track = self.tracks.entry(task.into()).or_default();
        track.outcome = Some(LastOutcome::Failed);
        track.failure = Some(EffectFailure {
            effect: spec_name,
            detail,
            at,
        });
        Ok(())
    }

    /// Request `spec` for `task`, once per `(task, key)` at a time: a second request while one is
    /// in flight is refused and reported, not requested, and so is an oversize input. `None` when refused.
    fn request(
        &mut self,
        task: &str,
        stream: &StreamKey,
        id: String,
        spec: EffectSpec,
        cause: &Event,
        at: u64,
    ) -> Result<Option<Event>> {
        if spec.input.len() > EFFECT_INPUT_MAX {
            self.refuse_input(task, stream, spec, cause, at)?;
            return Ok(None);
        }
        let flying = self
            .pending
            .values()
            .find(|p| {
                p.task == task
                    && p.spec.key == spec.key
                    && p.key != id
                    && !self.memory_only.contains(&p.key)
            })
            .map(|p| p.key.clone());
        if let Some(first) = flying {
            let w = self.unit("effect.refused", Some(cause));
            w.set("handler", task);
            w.set("effect.kind", spec.name.as_str());
            w.set("effect.key", spec.key.as_str());
            w.set("effect.in_flight", first.as_str());
            w.set("outcome", "refused");
            self.finish(&w);
            return Ok(None);
        }
        let deadline_at = at.saturating_add(spec.deadline_ms);
        let row = EffectRow {
            task: task.into(),
            ekey: crate::rows::bounded_key(&spec.key),
            request_id: id.clone(),
            stream: stream.clone(),
            spec: spec.clone(),
            requested_at: at,
            deadline_at,
        };
        let body = serde_json::to_string(&RequestBody {
            spec,
            deadline_at,
            task: Some(task.into()),
        })
        .map_err(|e| RuntimeError::new(e.to_string()))?;
        let req = self.append_derived(
            id,
            stream,
            EventKind::new(EFFECT_REQUESTED, &body),
            cause,
            at,
        )?;
        self.owners.insert(req.id.0.clone(), task.into());
        self.requesters.insert(req.id.0.clone(), task.into());
        self.track_effect(&req)?;
        self.turn.effects.retain(|e| e.request_id != row.request_id);
        self.turn.effects.push(row);
        Ok(Some(req))
    }

    /// Requests a held write: it leaves the held list as it is requested. The request is placed
    /// with the resume, so no event queued ahead of it sees the write neither held nor requested.
    fn release(&mut self, held: &Event, at: u64) -> Result<()> {
        let b: HeldBody = serde_json::from_str(&held.kind.body)
            .map_err(|e| RuntimeError::new(format!("bad held effect {}: {e}", held.id.0)))?;
        if let Some(req) = self.request(
            &b.task,
            &b.stream,
            derive_id(format!("{}/released", held.id.0)),
            b.spec,
            held,
            at,
        )? {
            self.wrote(true, req, false);
        }
        Ok(())
    }

    /// A halt holds every `Act` write on the `Work` plane from then on; a resume requests what
    /// was held, in the order it was held.
    fn gate(&mut self, ev: &Event) -> Result<()> {
        match ev.kind.tag.as_str() {
            SCHEDULER_HALTED => {
                self.halted = true;
                self.halt_note = Some(HaltNote {
                    reason: ev.kind.body.clone(),
                    at: ev.at,
                });
                self.dirty_halt = true;
            }
            SCHEDULER_RESUMED => {
                self.halted = false;
                self.dirty_halt = true;
                self.release_held(ev.at)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn holding(&self) -> bool {
        self.halted || self.standby
    }

    fn release_held(&mut self, at: u64) -> Result<()> {
        if self.holding() || self.held.is_empty() {
            return Ok(());
        }
        self.dirty_halt = true;
        for h in std::mem::take(&mut self.held) {
            self.release(&h, at)?;
        }
        Ok(())
    }

    /// Holds Work effects from before the first one, until a [`SCHEDULER_LEASE`] event lifts it.
    pub fn stand_by_at_boot(&mut self) {
        self.standby = true;
    }

    /// With no lease and no halt, releases what an earlier process held while it stood by.
    pub fn release_stranded_at_boot(&mut self) -> Result<()> {
        if self.holding() || self.held.is_empty() {
            return Ok(());
        }
        let id = format!("boot-unheld/{}", self.clock.now_ms());
        self.submit(&id, HALT_STREAM, EventKind::new(SCHEDULER_LEASE, ""))
    }

    /// Hands the boot tick again to the named task, or to every task, as a run begun by a look.
    fn look(&mut self, ev: &Event) {
        let Some(look) = Look::parse(&ev.kind.body) else {
            return;
        };
        let cause = RunCause::new(CauseKind::Look, look.detail());
        let ticks: Vec<(String, EventKind)> = self
            .regs
            .iter()
            .filter(|r| look.task.as_deref().is_none_or(|t| t == r.name))
            .flat_map(|r| {
                self.boot_kinds
                    .iter()
                    .filter(|(_, k)| r.handler.interests().contains(&k.tag.as_str()))
                    .map(|(s, k)| (s.clone(), k.clone()))
            })
            .collect();
        for (stream, kind) in ticks {
            self.begin(&stream, kind, cause.clone());
        }
    }

    pub fn is_halted(&self) -> bool {
        self.halted
    }

    /// Halts the scheduler before its first effect when it is not already halted: a boot under
    /// an outside halt must not run a Work effect in the gap before the halt is dispatched.
    pub fn halt_at_boot(&mut self, why: &str) -> Result<()> {
        if self.halted {
            return Ok(());
        }
        let at = self.clock.now_ms();
        self.submit(
            &format!("boot-halt/{at}"),
            HALT_STREAM,
            EventKind::new(SCHEDULER_HALTED, why),
        )?;
        self.halted = true;
        self.halt_note = Some(HaltNote {
            reason: why.to_string(),
            at,
        });
        self.dirty_halt = true;
        Ok(())
    }

    /// Replaces the handler of task `name` and its config refusal with `rebuilt`'s, keeping its mode, plane, effects and carry. `false` when no task has that name.
    pub fn rebind(&mut self, name: &str, rebuilt: Registration) -> bool {
        match self.regs.iter_mut().find(|r| r.name == name) {
            Some(r) => {
                r.handler = rebuilt.handler;
                r.refused = rebuilt.refused;
                true
            }
            None => false,
        }
    }

    /// Arms the tick of task `name` as a change to what it reads would, for a cause no store
    /// change reports. A task that polls, or an engine with no sweep, keeps its own timer.
    pub fn wake(&mut self, name: &str) {
        let now = self.clock.now_ms();
        if let Some(t) = self
            .ticking
            .get_mut(name)
            .filter(|t| t.wake.period_ms.is_none())
        {
            let delay = t.wake.delivery.delay_ms().unwrap_or(0);
            t.arm(now, delay, RunCause::new(CauseKind::Event, ""));
        }
    }

    /// The body of the newest carry of `task` under `tag`, as the engine holds it now.
    pub fn carry_body(&self, task: &str, tag: &str) -> Option<String> {
        self.carries
            .get(task)?
            .iter()
            .filter(|((_, t), _)| t == tag)
            .map(|(_, e)| e)
            .max_by_key(|e| e.at)
            .map(|e| e.kind.body.clone())
    }

    pub fn into_registrations(mut self) -> Vec<Registration> {
        std::mem::take(&mut self.regs)
    }

    pub fn projection(&self) -> &Projection {
        &self.projection
    }

    pub fn next_timer_at(&self) -> Option<u64> {
        let deadline = self.running_deadlines().map(|(d, _)| d).min();
        let wakes = self.sweep.as_ref().map(|w| w.at).into_iter().chain(
            self.ticking
                .values()
                .filter(|t| t.stream.is_some())
                .flat_map(|t| {
                    t.signal_at
                        .into_iter()
                        .chain(t.due_at)
                        .chain(t.backstop_at())
                }),
        );
        let timer = self.timers.values().map(|r| r.at).chain(wakes).min();
        match (
            self.scheduler.next_at().into_iter().chain(timer).min(),
            deadline,
        ) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn local_event(
        &mut self,
        stream: &StreamKey,
        kind: EventKind,
        at: u64,
        cause: Option<&Event>,
    ) -> Event {
        self.local_seq += 1;
        let id = EventId(derive_id(format!(
            "local/{}/{}/{at}/{}",
            stream.0, kind.tag, self.local_seq
        )));
        let correlation =
            cause.map_or_else(|| CorrelationId(id.0.clone()), |c| c.correlation.clone());
        if let Some(c) = cause {
            self.inherit_wake(&id, &c.id);
        }
        Event {
            id,
            stream: stream.clone(),
            kind,
            at,
            cause: cause.map(|c| c.id.clone()),
            correlation,
        }
    }

    fn set_wake(&mut self, id: &EventId, wake: Wake, root: bool) {
        if self.wakes.insert(id.clone(), (wake, root)).is_none() {
            self.wake_order.push_back(id.clone());
            if self.wake_order.len() > WAKES_KEEP {
                if let Some(old) = self.wake_order.pop_front() {
                    self.wakes.remove(&old);
                    self.sweep_run.remove(&old);
                    self.sweep_counted.remove(&old);
                    self.causes.remove(&old);
                    self.forge_runs.remove(&old);
                    self.forge_run_of.remove(&old);
                }
            }
        }
    }

    fn note_run(&self, task: &str, cause: &RunCause, now: u64) {
        if let Some(b) = &self.board {
            b.record_run(now, task, cause);
        }
        let wide = self.unit(RUN_UNIT, None);
        wide.set("task", task);
        wide.set("cause", cause.kind.as_str());
        if cause.kind == CauseKind::Look {
            wide.set("cause.detail", cause.detail.as_str());
        }
        self.finish(&wide);
    }

    /// A task's first act in a run that carried forge deliveries says how long each waited since it was journaled.
    fn note_forge_act(&mut self, task: &str, ev: &EventId) {
        let Some(tick) = self.forge_run_of.get(ev) else {
            return;
        };
        // The entry stays, emptied: it still says whose run this is.
        let Some((_, carried)) = self.forge_runs.get_mut(tick).filter(|(t, _)| t == task) else {
            return;
        };
        let carried = std::mem::take(carried);
        let now = self.clock.now_ms();
        for (kind, run) in carried {
            let (journaled, started) = (run.heard.journaled, run.started.min(now));
            let mut at = journaled;
            let mut part = |end: u64| {
                let end = end.min(started).clamp(at, now.max(at));
                let took = end - at;
                at = end;
                took
            };
            let dispatch = part(run.heard.dispatched);
            let in_flight = part(run.ready);
            let window = part(run.due);
            let late_start = part(started);
            let run_ms = now.saturating_sub(at);
            let wide = self.unit(FORGE_ACT_UNIT, None);
            wide.set("task", task);
            wide.set("forge.kind", kind.as_str());
            wide.set("forge.delivery_to_act_ms", now.saturating_sub(journaled));
            if let Some((restart, before)) = run.heard.before {
                wide.set("forge.restart_ms", restart);
                wide.set("forge.before_ms", before);
            }
            wide.set("forge.dispatch_ms", dispatch);
            wide.set("forge.in_flight_ms", in_flight);
            wide.set("forge.window_ms", window);
            wide.set("forge.late_start_ms", late_start);
            wide.set("forge.run_ms", run_ms);
            self.finish(&wide);
        }
    }

    fn set_cause(&mut self, id: &EventId, kind: CauseKind, detail: impl Into<String>) {
        self.causes.insert(id.clone(), RunCause::new(kind, detail));
    }

    fn inherit_wake(&mut self, id: &EventId, cause: &EventId) {
        let (wake, _) = self.wake_of(cause);
        self.set_wake(id, wake, false);
        if let Some(run) = self.sweep_run.get(cause).cloned() {
            self.sweep_run.insert(id.clone(), run);
        }
        if let Some(run) = self.forge_run_of.get(cause).cloned() {
            self.forge_run_of.insert(id.clone(), run);
        }
    }

    /// An event the memory forgot is a signal that began no run of its own.
    fn wake_of(&self, id: &EventId) -> (Wake, bool) {
        self.wakes
            .get(id)
            .map(|&(w, root)| (w, root))
            .unwrap_or((Wake::Signal, false))
    }

    /// Hand `kind` to the handlers of `stream` now, without shipping it: the way a process
    /// re-arms its memory-only timers each time it starts.
    pub fn start(&mut self, stream: &str, kind: EventKind) {
        self.boot_tags.insert(stream.into(), kind.tag.clone());
        self.boot_kinds.insert(stream.into(), kind.clone());
        self.begin(stream, kind, RunCause::new(CauseKind::Boot, stream));
    }

    fn begin(&mut self, stream: &str, kind: EventKind, cause: RunCause) {
        let ev = self.local_event(&StreamKey(stream.into()), kind, self.clock.now_ms(), None);
        self.set_wake(&ev.id, Wake::Sweep, true);
        self.causes.insert(ev.id.clone(), cause);
        let id = format!("{stream}/{}", ev.kind.tag);
        self.tick_of.insert(
            ev.id.clone(),
            ScheduleRow {
                id,
                at: ev.at,
                stream: ev.stream.clone(),
                kind: ev.kind.clone(),
                cause: None,
                correlation: ev.correlation.clone(),
            },
        );
        self.journal.record_memory_only(&ev);
        self.queue.push_back((ev, true));
    }

    /// Names the tick `task` is woken with on `stream`, running nothing: the row runs when a cause
    /// of its own arrives. A period not restored from the journal falls due one from now, and a
    /// backstop counts from now. Call it after [`with_sweep`](Self::with_sweep), which restores what the journal held.
    pub fn declare(&mut self, task: &str, stream: &str, kind: EventKind) {
        self.boot_tags.insert(stream.into(), kind.tag.clone());
        self.boot_kinds.insert(stream.into(), kind.clone());
        let now = self.clock.now_ms();
        let rev = self.sweep.as_ref().and_then(|w| w.changes.rev());
        let Some(t) = self.ticking.get_mut(task) else {
            return;
        };
        if t.stream.is_none() {
            t.last_rev = rev;
        }
        // A row that never saved one has had no cause yet, which is no stall.
        if t.stalled.as_deref() == Some(NEVER_SAVED) {
            t.stalled = None;
            self.restore_stalled.remove(task);
        }
        let stream = StreamKey(stream.into());
        (t.stream, t.tag, t.body) = (Some(stream.clone()), kind.tag.clone(), kind.body.clone());
        if t.wake.backstop_ms.is_some() {
            t.last_tick_at = now;
            self.dirty_ran.insert(task.into());
        }
        let Some(period) = t.wake.period_ms else {
            return;
        };
        let id = format!("{}/{}", stream.0, kind.tag);
        t.armed.insert(id.clone());
        self.dirty_wake.insert(task.into());
        let at = now.saturating_add(period);
        let correlation = CorrelationId(derive_id(format!("declare/{id}/{at}")));
        self.timers.entry(id.clone()).or_insert(ScheduleRow {
            id,
            at,
            stream,
            kind,
            cause: None,
            correlation,
        });
    }

    /// The engine's clock now.
    pub fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }

    /// Ship `ev` and queue it for its handlers.
    fn enqueue(&mut self, ev: Event) {
        if !self.queued_ids.insert(ev.id.clone()) {
            return;
        }
        self.journal.record(&ev);
        self.turn_events.push(ev.id.0.clone());
        self.queue.push_back((ev, false));
    }

    fn enqueue_local(&mut self, ev: Event) {
        self.journal.record_memory_only(&ev);
        self.queued_ids.insert(ev.id.clone());
        self.queue.push_back((ev, true));
    }

    fn append_derived(
        &mut self,
        id: String,
        stream: &StreamKey,
        kind: EventKind,
        cause: &Event,
        at: u64,
    ) -> Result<Event> {
        let ev = Event {
            id: EventId(id),
            stream: stream.clone(),
            kind,
            at,
            cause: Some(cause.id.clone()),
            correlation: cause.correlation.clone(),
        };
        self.inherit_wake(&ev.id, &cause.id);
        self.enqueue(ev.clone());
        Ok(ev)
    }

    /// Run a handler's commands for `ev`. What lands on `ev`'s own stream is also recorded in
    /// `written`, so the projection holds it before `ev`'s stream is dispatched again.
    fn apply(
        &mut self,
        cmds: Vec<Command>,
        ev: &Event,
        reg: &Registration,
        admitted: &mut usize,
    ) -> Result<()> {
        if self.fired_wake.remove(&reg.name) {
            self.dirty_wake.insert(reg.name.clone());
        }
        let (handler, mode) = (reg.name.as_str(), reg.mode);
        let own = ev.stream.0 != HALT_STREAM;
        for (i, cmd) in cmds.into_iter().enumerate() {
            let id = derive_id(format!("{}/{handler}/{i}", ev.id.0));
            *admitted += 1;
            match cmd {
                Command::Emit(kind) => {
                    self.carry(handler, &ev.stream, &kind);
                    let e = self.append_derived(id, &ev.stream, kind, ev, ev.at)?;
                    if own {
                        self.carried(handler, &e);
                    }
                    self.wrote(own, e, false);
                }
                Command::EmitTo { stream, kind } => {
                    let id = derive_id(format!("{}/{handler}/{i}>{}", ev.id.0, stream.0));
                    let e = if mode == Mode::Act {
                        let e = self.append_derived(id, &stream, kind, ev, ev.at)?;
                        self.set_wake(&e.id, Wake::Signal, true);
                        self.set_cause(&e.id, CauseKind::Event, ev.stream.0.as_str());
                        self.found_work(ev, handler);
                        e
                    } else {
                        let body = serde_json::to_string(&ShadowedEmit { stream, kind })
                            .map_err(|e| RuntimeError::new(e.to_string()))?;
                        self.append_derived(
                            id,
                            &ev.stream,
                            EventKind::new(EMIT_SHADOWED, &body),
                            ev,
                            ev.at,
                        )?
                    };
                    let mine = own && e.stream == ev.stream;
                    self.wrote(mine, e, false);
                }
                // An oversize write is not held either: the held list is journaled.
                Command::Effect(spec)
                    if mode == Mode::Act
                        && self.holding()
                        && reg.plane_of(&spec.name) == Plane::Work
                        && spec.input.len() <= EFFECT_INPUT_MAX =>
                {
                    let body = serde_json::to_string(&HeldBody {
                        stream: ev.stream.clone(),
                        task: handler.into(),
                        spec,
                    })
                    .map_err(|e| RuntimeError::new(e.to_string()))?;
                    let held = self.append_derived(
                        id,
                        &StreamKey(HALT_STREAM.into()),
                        EventKind::new(EFFECT_HELD, &body),
                        ev,
                        ev.at,
                    )?;
                    *admitted -= 1;
                    if !self.held.iter().any(|h| h.id == held.id) {
                        self.held.push(held);
                        self.dirty_halt = true;
                    }
                }
                Command::Effect(spec) if mode == Mode::Act => {
                    match self.request(handler, &ev.stream, id, spec, ev, ev.at)? {
                        Some(req) => {
                            self.note_forge_act(handler, &ev.id);
                            self.found_work(ev, handler);
                            self.wrote(own, req, false)
                        }
                        None => *admitted -= 1,
                    }
                }
                Command::Effect(spec) => {
                    let deadline_at = ev.at.saturating_add(spec.deadline_ms);
                    let body = serde_json::to_string(&RequestBody {
                        spec,
                        deadline_at,
                        task: Some(handler.into()),
                    })
                    .map_err(|e| RuntimeError::new(e.to_string()))?;
                    let req = self.append_derived(
                        id,
                        &ev.stream,
                        EventKind::new(EFFECT_SHADOWED, &body),
                        ev,
                        ev.at,
                    )?;
                    self.found_work(ev, handler);
                    self.wrote(own, req, false);
                }
                Command::Schedule { at, kind } => {
                    let row = ScheduleRow {
                        id,
                        at,
                        stream: ev.stream.clone(),
                        kind,
                        cause: Some(ev.id.clone()),
                        correlation: ev.correlation.clone(),
                    };
                    self.turn.schedules.retain(|r| r.id != row.id);
                    self.turn.schedules.push(row.clone());
                    self.turn.tasks.insert(handler.into());
                    self.scheduler.insert(row);
                    self.found_work(ev, handler);
                }
                Command::Note(kind) => {
                    self.carry(handler, &ev.stream, &kind);
                    if self.codecs.get(handler).is_some_and(|c| c.tag == kind.tag) {
                        self.noted_carry.insert(handler.into(), kind.body.clone());
                    }
                    let note = self.local_event(&ev.stream, kind, ev.at, Some(ev));
                    self.enqueue_local(note.clone());
                    self.wrote(own, note, true);
                }
                Command::Quiet(spec)
                    if mode != Mode::Act
                        || (self.holding() && reg.plane_of(&spec.name) == Plane::Work) =>
                {
                    *admitted -= 1
                }
                Command::Quiet(spec) | Command::Probe(spec) => {
                    let deadline_at = ev.at.saturating_add(spec.deadline_ms);
                    let body = serde_json::to_string(&RequestBody {
                        spec,
                        deadline_at,
                        task: Some(handler.into()),
                    })
                    .map_err(|e| RuntimeError::new(e.to_string()))?;
                    let req = self.local_event(
                        &ev.stream,
                        EventKind::new(EFFECT_REQUESTED, &body),
                        ev.at,
                        Some(ev),
                    );
                    self.projection.push_local(&req, LOCAL_KEEP, |id| {
                        self.pending.contains_key(&id.0)
                            || self.queue.iter().any(|(q, _)| q.cause.as_ref() == Some(id))
                    });
                    self.journal.record_memory_only(&req);
                    self.memory_only.insert(req.id.0.clone());
                    self.owners.insert(req.id.0.clone(), handler.into());
                    self.requesters.insert(req.id.0.clone(), handler.into());
                    if self.in_forge_run(handler, &ev.id) {
                        if let Some(t) = self.ticking.get_mut(handler) {
                            t.owed.asked(&req.id.0);
                        }
                    }
                    self.track_effect(&req)?;
                }
                Command::Timer { at, kind } => {
                    if let Some(t) = self
                        .ticking
                        .get_mut(handler)
                        .filter(|t| t.stream.as_ref() == Some(&ev.stream) && t.tag == kind.tag)
                    {
                        t.body = kind.body.clone();
                        if t.wake.period_ms.is_none() {
                            continue;
                        }
                    }
                    let id = format!("{}/{}", ev.stream.0, kind.tag);
                    if let Some(t) = self.ticking.get_mut(handler) {
                        t.armed.insert(id.clone());
                        self.dirty_wake.insert(handler.into());
                    }
                    self.timers.insert(
                        id.clone(),
                        ScheduleRow {
                            id,
                            at,
                            stream: ev.stream.clone(),
                            kind,
                            cause: Some(ev.id.clone()),
                            correlation: ev.correlation.clone(),
                        },
                    );
                }
                Command::Due { at } => {
                    if let Some(t) = self.ticking.get_mut(handler).filter(|t| t.stream.is_some()) {
                        let at = at.max(self.clock.now_ms().saturating_add(1));
                        t.due_at = Some(t.due_at.map_or(at, |d| d.min(at)));
                        self.dirty_wake.insert(handler.into());
                    }
                }
            }
        }
        Ok(())
    }

    /// Counts the run `ev` belongs to once, when the engine's sweep began it, no change woke its row since, and it has now admitted an act.
    fn found_work(&mut self, ev: &Event, handler: &str) {
        if let Some(run) = self.sweep_run.get(&ev.id).cloned() {
            if self
                .ticking
                .get(handler)
                .is_some_and(|t| t.sweep_run.as_ref() == Some(&run))
                && self.sweep_counted.insert(run)
            {
                let rev = self
                    .ticking
                    .get(handler)
                    .and_then(|t| t.sweep_at_rev)
                    .or_else(|| self.sweep.as_ref().and_then(|w| w.changes.rev()))
                    .unwrap_or(0);
                if let Some(t) = self.ticking.get_mut(handler) {
                    t.held = Some(Held {
                        ev: ev.clone(),
                        rev,
                        from: t.sweep_from,
                    });
                }
            }
        }
    }

    /// A run found work on the sweep alone: a wide record for the metric, an event for the page.
    fn report_sweep_found(&mut self, handler: &str) {
        let Some(held) = self.ticking.get_mut(handler).and_then(|t| t.held.take()) else {
            return;
        };
        let Held { ev, rev, from } = held;
        let ev = &ev;
        let count = {
            let t = self.tracks.entry(handler.into()).or_default();
            t.sweep_found += 1;
            t.sweep_found
        };
        let lost = from.is_some()
            && (self.heard_rev.is_none_or(|h| h < rev)
                || from.zip(self.lost_rev).is_some_and(|(f, l)| f < l));
        let (reads, changed): (Vec<String>, Vec<String>) = self
            .ticking
            .get(handler)
            .map(|t| {
                (
                    t.wake.reads.iter().map(|r| r.to_string()).collect(),
                    t.sweep_heard.union(&t.heard).cloned().collect(),
                )
            })
            .unwrap_or_default();
        let wide = self.unit("wake.sweep_found", Some(ev));
        wide.set("task", handler);
        wide.set("wake.sweep_found_total", count);
        wide.set("store.rev", rev);
        wide.set("wake.lost", lost);
        wide.set("wake.reads", reads.join(","));
        self.finish(&wide);
        let body = serde_json::to_string(&SweepFound {
            task: handler.into(),
            count,
            rev,
            reads,
            lost,
            changed,
        })
        .unwrap_or_default();
        let (stream, at) = (StreamKey(WAKE_AUDIT_STREAM.into()), self.clock.now_ms());
        let audit = self.local_event(&stream, EventKind::new(WAKE_SWEEP_FOUND, &body), at, None);
        self.enqueue_local(audit);
    }

    /// The tick of a task that declared its reads, when `ev` is it: what the engine remembers of the run.
    fn note_tick(&mut self, name: &str, ev: &Event) -> Vec<String> {
        if self.boot_tags.get(&ev.stream.0) != Some(&ev.kind.tag) {
            return Vec::new();
        }
        let (now, rev) = (
            self.clock.now_ms(),
            self.sweep.as_ref().and_then(|w| w.changes.rev()),
        );
        if let Some(t) = self.ticking.get_mut(name) {
            let moved =
                t.stream.as_ref() != Some(&ev.stream) || t.tag != ev.kind.tag || t.due_at.is_some();
            if t.stream.is_none() {
                t.body = ev.kind.body.clone();
            }
            t.stream = Some(ev.stream.clone());
            t.tag = ev.kind.tag.clone();
            (t.last_tick_at, t.last_rev, t.signal_at, t.due_at) = (now, rev, None, None);
            t.ran = true;
            t.stalled = None;
            t.heard.clear();
            if t.ran_at().is_some() {
                self.dirty_ran.insert(name.to_string());
            }
            if moved {
                self.dirty_wake.insert(name.to_string());
            } else {
                self.rev_pending.insert(name.to_string());
            }
            t.owed.take();
            let carried = t.take_forge(now);
            if !carried.is_empty() {
                self.forge_runs
                    .insert(ev.id.clone(), (name.to_string(), carried));
                self.forge_run_of.insert(ev.id.clone(), ev.id.clone());
            }
            if let Some(cause) = t.forge_cause.take() {
                self.causes.insert(ev.id.clone(), cause);
            }
            let keys = std::mem::take(&mut t.pending_keys);
            t.topic_deferred = None;
            let topics = std::mem::take(&mut t.pending_topics)
                .into_iter()
                .map(|(topic, payload)| TopicChanged { topic, payload }.delivery());
            let look = (!t.wake.forge.is_empty()
                && self
                    .causes
                    .get(&ev.id)
                    .is_some_and(|c| c.kind == CauseKind::Look))
            .then(|| decider::LOOK_DELIVERY.to_string());
            return std::mem::take(&mut t.pending_files)
                .into_iter()
                .chain(keys)
                .chain(topics)
                .chain(look)
                .collect();
        }
        Vec::new()
    }

    /// A `store.changed` arms the tick of each task that reads a key it names.
    fn wake_on_change(&mut self, ev: &Event) {
        if self.sweep.is_none() {
            return;
        }
        let Some(change) = StoreChanged::parse(&ev.kind.body) else {
            return;
        };
        if let Some(after) = change
            .after
            .filter(|a| self.heard_rev.is_none_or(|h| h < *a))
        {
            self.lost_rev = self.lost_rev.max(Some(after));
        }
        self.heard_rev = self.heard_rev.max(Some(change.rev));
        let now = self.clock.now_ms();
        let mut settled = vec![];
        let moved = change.keys.iter().filter(|k| !change.unmoved.contains(k));
        // The first load of the views is news only to a row that reads the store.
        let first_load = change.reload && change.after.is_none();
        for (name, t) in self.ticking.iter_mut() {
            if first_load && t.wake.reads.is_empty() {
                continue;
            }
            let delay = if change.reload {
                t.wake.read_delay_ms()
            } else {
                moved
                    .clone()
                    .flat_map(|k| t.wake.reads.iter().filter(move |p| k.starts_with(**p)))
                    .filter_map(|p| t.wake.delivery_of_read(p).delay_ms())
                    .min()
            };
            let hit = delay.is_some();
            t.heard.extend(moved.clone().map(|k| key_prefix(k)));
            if hit {
                t.sweep_run = None;
            }
            if t.held.as_ref().is_some_and(|h| change.rev > h.rev) {
                if hit {
                    t.held = None;
                } else {
                    settled.push(name.clone());
                }
            }
            // Overflow says "any store key"; a forge delivery still waiting is not one and stays.
            let overflow = |keys: &mut BTreeSet<String>| {
                keys.retain(|k| k.starts_with(FORGE_KIND_PREFIX));
                keys.insert(STORE_KEYS_OVERFLOW.to_string());
            };
            if t.wake.keys && delay.is_some() {
                if change.reload {
                    overflow(&mut t.pending_keys);
                } else if !t.pending_keys.contains(STORE_KEYS_OVERFLOW) {
                    t.pending_keys.extend(
                        moved
                            .clone()
                            .filter(|k| t.wake.reads.iter().any(|p| k.starts_with(*p)))
                            .map(|k| format!("{STORE_KEY_PREFIX}{k}")),
                    );
                    if t.pending_keys.len() > WINDOW {
                        overflow(&mut t.pending_keys);
                    }
                }
            }
            if let Some(delay) = delay {
                let key = if change.reload {
                    "reload"
                } else {
                    moved
                        .clone()
                        .find(|k| t.wake.reads.iter().any(|p| k.starts_with(*p)))
                        .map_or("", String::as_str)
                };
                t.arm(now, delay, RunCause::new(CauseKind::Store, key));
            }
        }
        for name in settled {
            self.report_sweep_found(&name);
        }
    }

    /// A `file.changed` arms the tick of each task that declared a path it names, or the directory holding it.
    /// An overflow arms every task that declared files, and delivers each its declared files.
    fn wake_on_file(&mut self, ev: &Event) {
        let Some(change) = FileChanged::parse(&ev.kind.body) else {
            return;
        };
        let now = self.clock.now_ms();
        let mut heard: BTreeMap<&str, (Vec<String>, Option<u64>)> = BTreeMap::new();
        if change.overflow {
            for (name, t) in &self.ticking {
                if !t.wake.files.is_empty() {
                    heard.insert(
                        name,
                        (
                            t.wake
                                .files
                                .iter()
                                .map(|f| f.to_string_lossy().into_owned())
                                .collect(),
                            t.wake
                                .files
                                .iter()
                                .filter_map(|f| t.wake.delivery_of_file(f).delay_ms())
                                .min(),
                        ),
                    );
                }
            }
        } else {
            for path in &change.paths {
                let staged = is_staged_name(path);
                let (unchanged, gone) =
                    (change.unchanged.contains(path), change.gone.contains(path));
                for (declared, (name, delay, arrivals)) in self.file_index.matches(path) {
                    if staged && declared != std::path::Path::new(path)
                        || unchanged
                        || gone && *arrivals
                    {
                        continue;
                    }
                    if declared != std::path::Path::new(path)
                        && self.ticking.get(name.as_str()).is_some_and(|t| {
                            t.wake
                                .ignored
                                .iter()
                                .any(|i| i == std::path::Path::new(path))
                        })
                    {
                        continue;
                    }
                    let (hits, soonest) = heard.entry(name).or_default();
                    if hits.last() != Some(path) {
                        hits.push(path.clone());
                    }
                    *soonest = [*soonest, *delay].into_iter().flatten().min();
                }
            }
        }
        let heard: Vec<(String, Vec<String>, Option<u64>)> = heard
            .into_iter()
            .map(|(n, (h, d))| (n.to_string(), h, d))
            .collect();
        for (name, hits, delay) in heard {
            let Some(t) = self.ticking.get_mut(&name) else {
                continue;
            };
            let path = if change.overflow {
                "overflow"
            } else {
                hits.first().map_or("", String::as_str)
            }
            .to_string();
            t.pending_files.extend(hits);
            if t.pending_files.len() > WINDOW {
                t.pending_files = t.wake.on_demand_files().into_iter().collect();
            }
            if let Some(delay) = delay {
                t.arm(now, delay, RunCause::new(CauseKind::File, path));
            }
        }
    }

    /// A `unit.ran` reaches the task whose stream it landed on and the task that started the unit; a task that declared the unit hears its end on `unit/<name>/ran`.
    fn hears_unit_ran(&self, name: &str, ev: &Event) -> bool {
        if ev.kind.tag != crate::units::UNIT_RAN {
            return true;
        }
        let Some(t) = self.ticking.get(name) else {
            return true;
        };
        let Some(ran) = crate::units::UnitRan::from_event_kind(&ev.kind) else {
            return true;
        };
        t.stream.as_ref().is_none_or(|own| *own == ev.stream) || ran.key_for(name).is_some()
    }

    /// A `topic.changed` is handed only to a task that declared a filter selecting its topic: every unit's end is one, so a task that handles messages would otherwise run on all of them.
    fn hears_topic(&self, name: &str, ev: &Event) -> bool {
        if ev.kind.tag != TOPIC_CHANGED {
            return true;
        }
        let Some(t) = self.ticking.get(name) else {
            return true;
        };
        TopicChanged::parse(&ev.kind.body).is_none_or(|change| {
            if spira_pub::units::withdrawn(&change.topic, change.payload.as_bytes()) {
                return false;
            }
            t.wake
                .topics
                .iter()
                .any(|f| filter_selects(f, &change.topic))
        })
    }

    /// A `forge.changed` arms the tick of each task that declared its kind, for a repository the engine was told of.
    fn wake_on_forge(&mut self, ev: &Event) {
        let Some(change) = ForgeChanged::parse(&ev.kind.body) else {
            return;
        };
        if self
            .forge_repos
            .as_ref()
            .is_some_and(|r| !r.contains(&change.repository))
        {
            return;
        }
        let now = self.clock.now_ms();
        let heard = ForgeHeard {
            journaled: ev.at,
            dispatched: now,
            held: false,
            before: change.made_ms.map(|made| {
                let total = ev.at.saturating_sub(made);
                let restart = self.booted_ms.saturating_sub(made).min(total);
                (restart, total - restart)
            }),
        };
        let flying: BTreeSet<String> = self.pending.values().map(|p| p.task.clone()).collect();
        let issue = change.number.zip(change.action.as_deref());
        for (name, t) in self
            .ticking
            .iter_mut()
            .filter(|(_, t)| t.wake.forge.contains(&change.kind))
        {
            if let Some(delay) = t.wake.delivery.delay_ms() {
                let held = flying.contains(name);
                t.forge_heard
                    .entry(change.kind)
                    .or_insert(ForgeHeard { held, ..heard });
                if t.wake.keys {
                    t.pending_keys
                        .insert(forge_delivery(change.kind, &change.repository));
                    if let Some((number, action)) = issue {
                        hear_issue(&mut t.pending_keys, &change.repository, number, action);
                    }
                }
                t.owed.hear(OwedDelivery {
                    kind: change.kind,
                    repository: change.repository.clone(),
                    journaled: heard.journaled,
                    before: heard.before,
                    issues: issue.map(|(n, a)| (n, a.to_string())).into_iter().collect(),
                });
                self.dirty_wake.insert(name.clone());
                let cause = RunCause::new(CauseKind::Forge, &change.repository);
                t.forge_cause = Some(cause.clone());
                if held {
                    t.forge_deferred
                        .get_or_insert((now.saturating_add(delay), cause));
                } else {
                    t.arm_past_gap(now, delay, cause);
                }
            }
        }
    }

    /// A `topic.changed` arms the tick of each task that declared a filter selecting its topic, once any effect of the task in flight has ended. A unit's end is heard only by a task whose declared units take it.
    fn wake_on_topic(&mut self, ev: &Event) {
        let Some(change) = TopicChanged::parse(&ev.kind.body) else {
            return;
        };
        if spira_pub::units::withdrawn(&change.topic, change.payload.as_bytes()) {
            return;
        }
        let now = self.clock.now_ms();
        let flying: BTreeSet<String> = self.pending.values().map(|p| p.task.clone()).collect();
        let ended = spira_pub::units::unit_of(&change.topic).map(|unit| {
            let clean = serde_json::from_str::<spira_pub::units::Ran>(&change.payload)
                .is_ok_and(|ran| ran.clean());
            (unit, clean)
        });
        let routine = &self.routine_units;
        for (name, t) in self.ticking.iter_mut().filter(|(_, t)| {
            t.wake
                .topics
                .iter()
                .any(|f| filter_selects(f, &change.topic))
                && ended.is_none_or(|(unit, clean)| {
                    t.wake.units.is_empty() || t.declares_unit(unit, clean, routine)
                })
        }) {
            t.pending_topics
                .insert(change.topic.clone(), change.payload.clone());
            let Some(delay) = t.wake.delivery.delay_ms() else {
                continue;
            };
            let cause = topic_cause(&change.topic);
            if ended.is_some() && t.wake.units_past_gap {
                t.arm_past_gap(now, delay, cause);
            } else if flying.contains(name) {
                t.topic_deferred.get_or_insert(cause);
            } else {
                t.arm(now, delay, cause);
            }
        }
    }

    /// Queues the tick of `name` as a run begun by `wake`, at `at`.
    fn wake_tick(&mut self, name: &str, wake: Wake, at: u64, cause: RunCause) {
        let Some(t) = self.ticking.get_mut(name) else {
            return;
        };
        let Some(stream) = t.stream.clone() else {
            return;
        };
        let (tag, body) = (t.tag.clone(), t.body.clone());
        if t.due_at.take().is_some() {
            self.fired_wake.insert(name.into());
        }
        t.signal_at = None;
        t.sweep_run = None;
        t.sweep_heard = if wake == Wake::Sweep {
            std::mem::take(&mut t.heard)
        } else {
            BTreeSet::new()
        };
        t.heard.clear();
        t.sweep_from = t.last_rev;
        t.sweep_at_rev = self.sweep.as_ref().and_then(|w| w.changes.rev());
        let id = format!("{}/{tag}", stream.0);
        let correlation = CorrelationId(derive_id(format!("wake/{id}/{at}")));
        let row = ScheduleRow {
            id,
            at,
            stream: stream.clone(),
            kind: EventKind::new(&tag, &body),
            cause: None,
            correlation: correlation.clone(),
        };
        let ev = Event {
            correlation,
            ..self.local_event(&stream, row.kind.clone(), at, None)
        };
        self.set_wake(&ev.id, wake, true);
        self.causes.insert(ev.id.clone(), cause);
        if wake == Wake::Sweep {
            self.sweep_run.insert(ev.id.clone(), ev.id.clone());
            if let Some(t) = self.ticking.get_mut(name) {
                t.sweep_run = Some(ev.id.clone());
            }
        }
        self.tick_of.insert(ev.id.clone(), row);
        self.enqueue_local(ev);
    }

    /// Runs the tick of each declared task whose wake or due time has come, then the sweep.
    fn fire_wakes(&mut self, now: u64) -> usize {
        let mut fired = 0;
        let names: Vec<String> = self.ticking.keys().cloned().collect();
        let mut woken = BTreeSet::new();
        let flying: BTreeSet<&str> = self.pending.values().map(|p| p.task.as_str()).collect();
        for (_, t) in self
            .ticking
            .iter_mut()
            .filter(|(n, _)| !flying.contains(n.as_str()))
        {
            if let Some((at, cause)) = t.forge_deferred.take() {
                t.forge_ready = Some(now);
                t.arm_past_gap(now, at.saturating_sub(now), cause);
            }
            if let Some(cause) = t.topic_deferred.take() {
                t.arm(now, t.wake.delivery.delay_ms().unwrap_or(0), cause);
            }
        }
        for name in &names {
            let t = &self.ticking[name];
            let (signal, due) = (
                t.signal_at.filter(|a| *a <= now),
                t.due_at.filter(|a| *a <= now),
            );
            if t.stream.is_some() && (signal.is_some() || due.is_some()) {
                let (wake, at) = if let Some(a) = signal {
                    (Wake::Signal, a)
                } else {
                    (Wake::Timer, due.unwrap_or(now))
                };
                let armed = self
                    .ticking
                    .get_mut(name)
                    .and_then(|t| t.signal_cause.take());
                // A run takes its reached due with it, so it is that due's run.
                let cause = if signal.is_some() && due.is_none() {
                    armed.unwrap_or_else(|| RunCause::new(CauseKind::Event, ""))
                } else {
                    RunCause::new(CauseKind::Timer, self.ticking[name].tag.as_str())
                };
                self.wake_tick(name, wake, at, cause);
                woken.insert(name.clone());
                fired += 1;
            }
        }
        for name in &names {
            let t = &self.ticking[name];
            if !woken.contains(name) && t.backstop_at().is_some_and(|a| a <= now) {
                self.wake_tick(
                    name,
                    Wake::Timer,
                    now,
                    RunCause::new(CauseKind::Backstop, ""),
                );
                if let Some(t) = self.ticking.get_mut(name) {
                    t.last_tick_at = now;
                }
                woken.insert(name.clone());
                fired += 1;
            }
        }
        let Some(sweep) = self.sweep.as_mut().filter(|w| w.at <= now) else {
            return fired;
        };
        sweep.at = now.saturating_add(sweep.every_ms);
        let rev = sweep.changes.rev();
        let unheard = rev.is_some_and(|r| self.heard_rev.is_none_or(|h| h < r));
        for name in names {
            self.report_sweep_found(&name);
            let t = &self.ticking[&name];
            let lost = self
                .lost_rev
                .is_some_and(|l| t.last_rev.is_none_or(|r| r < l));
            let moved = (unheard && rev != t.last_rev) || lost;
            let carried = self.pending.values().any(|p| p.task == name);
            if !woken.contains(&name)
                && t.wake.period_ms.is_none()
                && t.stream.is_some()
                && t.signal_at.is_none()
                && moved
                && t.sweepable()
                && !carried
                && now >= t.last_tick_at.saturating_add(t.wake.min_gap_ms)
            {
                let moved_prefix = t
                    .heard
                    .iter()
                    .find(|h| {
                        t.wake
                            .reads
                            .iter()
                            .any(|p| h.starts_with(*p) || p.starts_with(h.as_str()))
                    })
                    .cloned()
                    .unwrap_or_default();
                self.wake_tick(
                    &name,
                    Wake::Sweep,
                    now,
                    RunCause::new(CauseKind::Sweep, moved_prefix),
                );
                fired += 1;
            }
        }
        fired
    }

    fn wrote(&mut self, own: bool, e: Event, local: bool) {
        if own {
            self.written.push((e, local));
        }
    }

    fn carry(&mut self, handler: &str, stream: &StreamKey, kind: &EventKind) {
        self.tracks.entry(handler.into()).or_default().state = Some(CarriedState {
            stream: stream.0.clone(),
            tag: kind.tag.clone(),
            body_len: kind.body.len(),
            body: kind.body.clone(),
        });
    }

    /// The newest own-stream emit of each kind is the task's carry: what a restart hands back.
    fn carried(&mut self, task: &str, e: &Event) {
        if self.codecs.get(task).is_some_and(|c| c.tag == e.kind.tag) {
            self.noted_carry.remove(task);
        }
        self.carries
            .entry(task.into())
            .or_default()
            .insert((e.stream.0.clone(), e.kind.tag.clone()), e.clone());
        self.dirty_carry.insert(task.into());
    }

    /// Push `ev` into the projection unless it is there already, offer it, then place what its
    /// handlers wrote on its stream right after it: per stream, a handler sees every event its
    /// stream's handlers wrote for an earlier event before it sees a later one, whatever the
    /// journal offsets. Nothing reorders appends; only the view is ordered by cause.
    fn dispatch(&mut self, ev: &Event, local: bool) -> Result<()> {
        self.seq += 1;
        if !self.early.remove(&ev.id) {
            if local {
                self.push_local(ev);
            } else {
                self.projection.push(ev);
            }
        }
        if let Some(row) = self.fire_of.remove(&ev.id) {
            self.turn.fired.push(row);
            let mut heard = self
                .regs
                .iter()
                .filter(|r| r.handler.interests().contains(&ev.kind.tag.as_str()))
                .map(|r| r.name.clone())
                .peekable();
            if heard.peek().is_none() {
                self.turn.tasks.insert(SCHEDULER_TASK.into());
            }
            self.turn.tasks.extend(heard);
        }
        if let Some(request) = self.resolves.remove(&ev.id) {
            self.turn.tasks.insert(
                self.requesters
                    .get(&request)
                    .map_or(SCHEDULER_TASK, String::as_str)
                    .to_string(),
            );
            self.turn.resolved.push(request);
        }
        if !local && ev.stream.0 == HALT_STREAM {
            self.gate(ev)?;
        }
        if ev.kind.tag == SCHEDULER_LOOK {
            self.look(ev);
        }
        if ev.kind.tag == SCHEDULER_LEASE {
            self.standby = !ev.kind.body.is_empty();
            self.release_held(ev.at)?;
        }
        if ev.kind.tag == STORE_CHANGED {
            self.wake_on_change(ev);
        }
        if ev.kind.tag == FILE_CHANGED {
            self.wake_on_file(ev);
        }
        if ev.kind.tag == FORGE_CHANGED {
            self.wake_on_forge(ev);
        }
        if ev.kind.tag == TOPIC_CHANGED {
            self.wake_on_topic(ev);
        }
        let offered = if self.poison_seen.contains(&ev.stream) {
            self.park(ev);
            Ok(())
        } else {
            let offered = self.offer(ev);
            if offered.is_ok() {
                if self.poison_seen.contains(&ev.stream) {
                    self.park(ev);
                } else {
                    self.tick_of.remove(&ev.id);
                }
            }
            offered
        };
        self.place();
        offered
    }

    /// A tick on a quarantined stream is re-armed for the next poison recheck, not dropped.
    fn park(&mut self, ev: &Event) {
        // An outcome that is never offered still ends its request.
        self.requester(ev);
        self.end_owed_request(ev);
        if let Some(mut row) = self.tick_of.remove(&ev.id) {
            row.at = self.clock.now_ms() + POISON_RECHECK_MS;
            self.timers.entry(row.id.clone()).or_insert(row);
        }
    }

    fn push_local(&mut self, ev: &Event) {
        let (pending, queue) = (&self.pending, &self.queue);
        self.projection.push_local(ev, LOCAL_KEEP, |id| {
            ev.cause.as_ref() == Some(id)
                || pending.contains_key(&id.0)
                || queue.iter().any(|(q, _)| q.cause.as_ref() == Some(id))
        });
    }

    /// What `ev`'s handlers wrote on its stream, into the projection in the order it was written.
    fn place(&mut self) {
        for (e, local) in std::mem::take(&mut self.written) {
            if !self.early.insert(e.id.clone()) {
                continue;
            }
            if local {
                self.push_local(&e);
            } else {
                self.projection.push(&e);
            }
        }
    }

    /// The task that requested the effect `ev` is the outcome of, when it is one and the
    /// request named its task.
    fn requester(&mut self, ev: &Event) -> Option<String> {
        if !is_outcome(&ev.kind.tag) {
            return None;
        }
        let cause = ev.cause.as_ref()?;
        self.requesters.remove(&cause.0)
    }

    /// Offer `ev` to every handler interested in it, an outcome only to the task that asked
    /// for it (and those that watch every outcome).
    fn offer(&mut self, ev: &Event) -> Result<()> {
        let regs = std::mem::take(&mut self.regs);
        let r = self.offer_to(&regs, ev);
        self.regs = regs;
        r
    }

    fn offer_to(&mut self, regs: &[Registration], ev: &Event) -> Result<()> {
        let requester = self.requester(ev);
        self.end_owed_request(ev);
        for reg in regs {
            let (name, mode, handler) = (reg.name.as_str(), reg.mode, &reg.handler);
            if !handler.interests().contains(&ev.kind.tag.as_str()) {
                // An answer the task does not hear still ends its request.
                self.settle_owed(name, &ev.id);
                continue;
            }
            if requester.as_deref().is_some_and(|r| r != name)
                && !handler.watches_foreign_outcomes()
            {
                continue;
            }
            if !self.hears_unit_ran(name, ev) || !self.hears_topic(name, ev) {
                continue;
            }
            let stalls = if self.suspects.is_empty() {
                0
            } else {
                self.suspects
                    .get(&(ev.id.clone(), name.to_string()))
                    .copied()
                    .unwrap_or(0)
            };
            if stalls >= self.stall_limit {
                let message = format!("stalled {stalls} times in {name}");
                self.quarantine(ev, name, &message)?;
                let wide = self.dispatch_unit(ev, name, mode, stalls);
                wide.set("outcome", "quarantined");
                self.finish(&wide);
                return Ok(());
            }
            let step = self.steps.enter("marker.set", name);
            self.marker.set(&Mark {
                event: ev.id.clone(),
                handler: name.to_string(),
                stream: ev.stream.clone(),
                stalls,
            })?;
            drop(step);
            let now = self.clock.now_ms();
            let delivered = self.note_tick(name, ev);
            let (wake, began_run) = self.wake_of(&ev.id);
            let t = self.tracks.entry(name.to_string()).or_default();
            (t.fired_at, t.due_at) = (Some(now), Some(ev.at));
            if began_run {
                *t.runs_by_wake.entry(wake.as_str().into()).or_default() += 1;
                let cause = self
                    .causes
                    .get(&ev.id)
                    .cloned()
                    .unwrap_or_else(|| RunCause::new(CauseKind::Event, ev.stream.0.as_str()));
                self.note_run(name, &cause, now);
            }
            self.busy.enter();
            let ctx = Ctx::with(
                ev.at,
                mix(self.seed, &[&ev.id.0, name]),
                self.seq,
                Wide::default(),
            )
            .with_delivered(delivered);
            let ctx = if reg.facts.is_empty() {
                ctx
            } else {
                let step = self.steps.enter("facts", name);
                let fetched = self.fetch_facts(name, &reg.facts);
                drop(step);
                let t = self.tracks.entry(name.to_string()).or_default();
                let facts = match fetched {
                    Ok(facts) => {
                        t.facts_run = None;
                        Ok(facts)
                    }
                    Err((why, recorded)) => {
                        ctx.event().set("facts.unavailable", recorded.as_str());
                        t.facts_run = Some(match t.facts_run.take() {
                            Some(run) => FactsRun {
                                at: now,
                                turns: run.turns + 1,
                                why: recorded,
                                ..run
                            },
                            None => FactsRun {
                                since: now,
                                at: now,
                                turns: 1,
                                why: recorded,
                            },
                        });
                        Err(why)
                    }
                };
                ctx.with_facts(Some(facts))
            };
            let began = Instant::now();
            let view = &self.projection;
            let step = self.steps.enter("handler", name);
            let called = catch_unwind(AssertUnwindSafe(|| handler.handle(&ctx, view, ev)));
            drop(step);
            self.busy.exit();
            let step = self.steps.enter("marker.clear", name);
            self.marker.clear()?;
            drop(step);
            let elapsed = began.elapsed();
            let set = ctx.into_event();
            if stalls == 0 && set.is_empty() && matches!(&called, Ok(c) if c.is_empty()) {
                let kept = matches!(ev.kind.tag.as_str(), EFFECT_FAILED | EFFECT_TIMED_OUT);
                if let Some(t) = self.tracks.get_mut(name) {
                    if !kept {
                        t.outcome = Some(LastOutcome::Quiet);
                    }
                    t.commands = Some(FireCommands {
                        returned: 0,
                        admitted: 0,
                    });
                }
                self.settle_owed(name, &ev.id);
                continue;
            }
            let wide = self.dispatch_unit(ev, name, mode, stalls);
            wide.merge(set.take());
            wide.set("duration_us", elapsed.as_micros() as u64);
            match called {
                Ok(cmds) => {
                    let count = |f: fn(&Command) -> bool| cmds.iter().filter(|c| f(c)).count();
                    wide.set("commands.emit", count(|c| matches!(c, Command::Emit(_))));
                    wide.set(
                        "commands.emit_to",
                        count(|c| matches!(c, Command::EmitTo { .. })),
                    );
                    wide.set(
                        "commands.effect",
                        count(|c| matches!(c, Command::Effect(_))),
                    );
                    wide.set(
                        "commands.schedule",
                        count(|c| matches!(c, Command::Schedule { .. })),
                    );
                    let returned = cmds.len();
                    let mut admitted = 0;
                    let done = self.apply(cmds, ev, reg, &mut admitted);
                    if let Some(t) = self.tracks.get_mut(name) {
                        t.commands = Some(FireCommands { returned, admitted });
                    }
                    if matches!(&done, Err(e) if e.is_refused()) {
                        let message = done.unwrap_err().0;
                        wide.set("outcome", "refused");
                        self.finish(&wide);
                        self.quarantine(ev, name, &message)?;
                        return Ok(());
                    }
                    wide.set("outcome", if done.is_ok() { "ok" } else { "error" });
                    self.finish(&wide);
                    done?;
                    self.settle_owed(name, &ev.id);
                    if stalls > 0 {
                        self.suspects.remove(&(ev.id.clone(), name.to_string()));
                    }
                }
                Err(p) => {
                    let message = panic_message(&*p);
                    wide.set("outcome", "panic");
                    wide.set("panic.message", message.as_str());
                    self.finish(&wide);
                    self.quarantine(ev, name, &message)?;
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    /// Whether `ev` descends from a run of `task` that took forge deliveries.
    fn in_forge_run(&self, task: &str, ev: &EventId) -> bool {
        self.forge_run_of
            .get(ev)
            .and_then(|tick| self.forge_runs.get(tick))
            .is_some_and(|(t, _)| t == task)
    }

    /// `ev` is the last there will be of the request it answers.
    fn end_owed_request(&mut self, ev: &Event) {
        if let Some(request) = ev.cause.as_ref().filter(|_| is_outcome(&ev.kind.tag)) {
            for t in self.ticking.values_mut() {
                t.owed.answered(&request.0);
            }
        }
    }

    /// The run being handled has had its say: with nothing of it unanswered, what it carried is owed no longer.
    fn settle_owed(&mut self, name: &str, ev: &EventId) {
        if self.in_forge_run(name, ev)
            && self.ticking.get_mut(name).is_some_and(|t| t.owed.settle())
        {
            self.dirty_wake.insert(name.into());
        }
    }

    fn fetch_facts(
        &self,
        task: &str,
        asks: &[decider::Ask],
    ) -> std::result::Result<decider::Facts, (String, String)> {
        let own = self
            .noted_carry
            .get(task)
            .cloned()
            .or_else(|| self.carried_of(task));
        let settled = crate::facts::settle(asks, own.as_deref(), |t| self.carried_of(t))
            .map_err(|why| (why.clone(), why))?;
        let named = |why: String| {
            let recorded = format!("{}: {why}", crate::facts::names(&settled.fetch));
            (why, recorded)
        };
        let mut facts = match (&self.facts, settled.fetch.is_empty()) {
            (_, true) => decider::Facts::default(),
            (Some(source), false) => {
                crate::ports::task_scope::as_task(task, || source.fetch(task, &settled.fetch))
                    .map_err(named)?
            }
            (None, false) => {
                return Err(named("the scheduler has no source of facts".into()));
            }
        };
        facts.carries = settled.carries;
        Ok(facts)
    }

    fn carried_of(&self, task: &str) -> Option<String> {
        self.carry_body(task, self.codecs.get(task)?.tag)
    }

    /// The wide event of one handler call that did something.
    fn dispatch_unit(&self, ev: &Event, name: &str, mode: Mode, stalls: u32) -> Wide {
        let wide = self.unit("dispatch", Some(ev));
        wide.set("handler", name);
        wide.set("task.mode", mode.as_str());
        if stalls > 0 {
            wide.set("stall.count", stalls);
        }
        wide
    }

    /// One read of every poison row: at the first turn, then at each recheck while a stream is
    /// refused. A failed read fails the turn, so nothing is dispatched unchecked.
    fn recheck_poison(&mut self) -> Result<()> {
        let now = self.clock.now_ms();
        if self
            .poison_read_at
            .is_some_and(|at| now.saturating_sub(at) < POISON_RECHECK_MS)
        {
            return Ok(());
        }
        if self.poison_read_at.is_none() || !self.poison_seen.is_empty() {
            let step = self.steps.enter("journal.poisoned", "");
            let found = self.journal.poisoned_all();
            drop(step);
            self.refill_poison(found?);
        }
        self.poison_read_at = Some(now);
        Ok(())
    }

    fn refill_poison(&mut self, rows: Vec<Poison>) {
        let standing: BTreeSet<&StreamKey> = rows.iter().map(|r| &r.stream).collect();
        self.quarantined_here.retain(|s| standing.contains(s));
        self.poison_seen.clear();
        for row in rows {
            if row.handler != SCHEDULER_TASK || self.quarantined_here.contains(&row.stream) {
                self.poison_seen.insert(row.stream);
            } else if self.set_aside.insert(row.event.clone()) {
                let w = self.unit("poison.set_aside", None);
                w.set("stream", row.stream.0.as_str());
                w.set("poison.event", row.event.0.as_str());
                w.set("poison.message", row.message.as_str());
                self.finish(&w);
            }
        }
    }

    fn quarantine(&mut self, ev: &Event, handler: &str, message: &str) -> Result<()> {
        let step = self.steps.enter("journal.poison", &ev.stream.0);
        self.journal.poison(&Poison {
            stream: ev.stream.clone(),
            event: ev.id.clone(),
            handler: handler.into(),
            message: message.into(),
        })?;
        drop(step);
        self.poison_seen.insert(ev.stream.clone());
        self.quarantined_here.insert(ev.stream.clone());
        let w = self.unit("quarantine", Some(ev));
        w.set("handler", handler);
        w.set("quarantine.reason", message);
        w.set("outcome", "quarantined");
        self.finish(&w);
        Ok(())
    }

    /// Dispatch every queued event, committing the store once after each: the number dispatched.
    /// A turn that could not commit is sent again before the next event is taken.
    pub fn pump(&mut self) -> Result<usize> {
        self.pump_until(None)
    }

    /// One tick, then events until the queue is empty or the engine clock passes `budget_ms` from
    /// now, checked after each committed event. True when events are still queued.
    pub fn run_slice(&mut self, budget_ms: u64) -> Result<bool> {
        self.rss.reset();
        let end = self.clock.now_ms().saturating_add(budget_ms);
        let run = self.tick().and_then(|_| self.pump_until(Some(end)));
        if run.is_ok() && !self.commit_refused {
            let now = self.clock.now_ms();
            self.passed_at = Some(now);
            let wide = self.unit(TURN_UNIT, None);
            wide.set("turn.at_ms", now);
            self.finish(&wide);
        }
        self.publish();
        run?;
        Ok(!self.queue.is_empty())
    }

    fn pump_until(&mut self, end: Option<u64>) -> Result<usize> {
        self.commit_turn()?;
        self.answer_committed(Ok(()));
        let mut n = 0;
        self.recheck_poison()?;
        while let Some((ev, local)) = self.queue.pop_front() {
            if let Err(e) = self.dispatch(&ev, local) {
                self.queue.push_front((ev, local));
                return Err(e);
            }
            self.queued_ids.remove(&ev.id);
            if !local {
                self.turn_events.push(ev.id.0.clone());
            }
            n += 1;
            if self.replies.contains_key(&ev.id.0) {
                self.uncommitted.push(ev.id.0.clone());
            }
            match self.commit_turn() {
                Err(e) if e.is_refused() => {
                    self.commit_refused = true;
                    self.answer_committed(Err(e.0.clone()));
                    self.discard_turn(&ev, &e.0)?
                }
                other => {
                    other?;
                    self.answer_committed(Ok(()));
                }
            }
            if end.is_some_and(|e| self.clock.now_ms() >= e) {
                break;
            }
        }
        Ok(n)
    }

    /// The changed state keys, staged into the turn: each task's carry and the scheduler's halt.
    fn stage_state(&mut self) {
        let at = self.clock.now_ms();
        let mut changed: Vec<(String, String, String, String)> = vec![];
        let mut dropped: Vec<(String, String)> = vec![];
        for task in std::mem::take(&mut self.dirty_carry) {
            if let Some(codec) = self.codecs.get(&task).copied() {
                let body = std::iter::once(codec.stream)
                    .chain(codec.also.iter().copied())
                    .filter_map(|s| {
                        self.carries
                            .get(&task)?
                            .get(&(s.to_string(), codec.tag.to_string()))
                    })
                    .max_by_key(|e| e.at)
                    .map(|e| e.kind.body.clone())
                    .unwrap_or_default();
                let mut rows = (codec.split)(&body);
                let held = self
                    .kept
                    .iter()
                    .filter(|(_, sig)| !sig.is_empty() && *sig != LEGACY_SPENT)
                    .map(|(key, _)| key);
                dropped.extend(
                    held.filter(|(t, k)| t == &task && k != CARRY_KEY && !rows.contains_key(k))
                        .cloned(),
                );
                if self
                    .kept
                    .get(&(task.clone(), CARRY_KEY.into()))
                    .is_some_and(|s| s != LEGACY_SPENT)
                {
                    rows.insert(CARRY_KEY.into(), LEGACY_SPENT.into());
                }
                changed.extend(
                    rows.into_iter()
                        .map(|(k, v)| (task.clone(), k, v.clone(), v)),
                );
                continue;
            }
            let events: Vec<&Event> = self
                .carries
                .get(&task)
                .map(|c| c.values().collect())
                .unwrap_or_default();
            let sig = carry_signature(events.iter().copied());
            changed.push((
                task,
                CARRY_KEY.into(),
                serde_json::to_string(&events).unwrap_or_default(),
                sig,
            ));
        }
        if std::mem::take(&mut self.dirty_halt) {
            let halted = if self.halted { "1" } else { "0" }.to_string();
            let held = serde_json::to_string(&self.held).unwrap_or_default();
            changed.push((
                SCHEDULER_TASK.into(),
                HALTED_KEY.into(),
                halted.clone(),
                halted,
            ));
            changed.push((SCHEDULER_TASK.into(), HELD_KEY.into(), held.clone(), held));
            let note = serde_json::to_string(&self.halt_note).unwrap_or_default();
            changed.push((
                SCHEDULER_TASK.into(),
                HALT_NOTE_KEY.into(),
                note.clone(),
                note,
            ));
        }
        let (mut rows, mut moved_only) = (vec![], vec![]);
        for name in std::mem::take(&mut self.dirty_wake) {
            let Some(mut row) = self.wake_row_of(&name) else {
                continue;
            };
            let key = (
                SCHEDULER_TASK.to_string(),
                format!("{WAKE_KEY_PREFIX}{name}"),
            );
            let saved = self
                .kept
                .get(&key)
                .and_then(|raw| serde_json::from_str::<WakeRow>(raw).ok());
            // A pass that took the due time has not had its say on re-arming it until it is answered: the
            // saved one stands, and a restart before then fires it once.
            if let Some(due) = saved
                .as_ref()
                .and_then(|s| s.due_at)
                .filter(|_| row.due_at.is_none() && self.requesters.values().any(|t| *t == name))
            {
                row.due_at = Some(due);
                self.dirty_wake.insert(name.clone());
            }
            match saved {
                Some(saved)
                    if !saved.stalls_against(row.rev)
                        && saved.same_arming(&row, REARM_SLACK_MS) =>
                {
                    moved_only.push((key, row))
                }
                _ => rows.push((key, row)),
            }
        }
        let busy = !self.turn.is_empty() || !changed.is_empty() || !rows.is_empty();
        if busy {
            for name in std::mem::take(&mut self.rev_pending) {
                // Still dirty here is a disarm held back for its pass.
                if self.dirty_wake.contains(&name) {
                    self.rev_pending.insert(name);
                } else if let Some(row) = self.wake_row_of(&name) {
                    moved_only.push((
                        (
                            SCHEDULER_TASK.to_string(),
                            format!("{WAKE_KEY_PREFIX}{name}"),
                        ),
                        row,
                    ));
                }
            }
        }
        if !busy {
            moved_only.clear();
        }
        rows.append(&mut moved_only);
        let late = self.late_run_times(&rows);
        for ((task, skey), row) in rows.into_iter().chain(late) {
            if let Ok(value) = serde_json::to_string(&row) {
                changed.push((task, skey, value.clone(), value));
            }
        }
        for key in dropped {
            self.turn
                .state
                .retain(|r| !(r.task == key.0 && r.skey == key.1));
            self.staged.remove(&key);
            if !self.turn.cleared.contains(&key) {
                self.turn.cleared.push(key);
            }
        }
        for (task, skey, value, sig) in changed {
            let key = (task.clone(), skey.clone());
            self.turn.cleared.retain(|c| c != &key);
            self.turn
                .state
                .retain(|r| !(r.task == task && r.skey == skey));
            self.staged.remove(&key);
            if self.kept.get(&key) != Some(&sig) {
                self.turn.state.push(StateRow {
                    task,
                    skey,
                    value,
                    at,
                });
                self.staged.insert(key, sig);
            }
        }
    }

    /// The saved wake rows, not already among `writing`, whose last run lags the task's by more than the slack, with only that time brought forward. They are added after the turn is judged busy, so no other row rides on them.
    fn late_run_times(
        &mut self,
        writing: &[((String, String), WakeRow)],
    ) -> Vec<((String, String), WakeRow)> {
        let mut late = vec![];
        for name in std::mem::take(&mut self.dirty_ran) {
            let key = (
                SCHEDULER_TASK.to_string(),
                format!("{WAKE_KEY_PREFIX}{name}"),
            );
            if writing.iter().any(|(k, _)| *k == key) {
                continue;
            }
            let Some(ran_at) = self.ticking.get(&name).and_then(Ticking::ran_at) else {
                continue;
            };
            let saved = self
                .staged
                .get(&key)
                .or_else(|| self.kept.get(&key))
                .and_then(|raw| serde_json::from_str::<WakeRow>(raw).ok());
            if let Some(saved) = saved.filter(|s| {
                s.ran_at
                    .is_none_or(|at| at.abs_diff(ran_at) > REARM_SLACK_MS)
            }) {
                late.push((
                    key,
                    WakeRow {
                        ran_at: Some(ran_at),
                        ..saved
                    },
                ));
            }
        }
        late
    }

    /// Answers `reply` once the turn handling submission `id` has committed, or refused: a
    /// submission already past its turn is answered now.
    pub fn answer_on_commit(&mut self, id: &str, reply: Reply) {
        if self.queued_ids.contains(&EventId(id.into())) || self.uncommitted.iter().any(|u| u == id)
        {
            self.replies.insert(id.into(), reply);
        } else {
            let _ = reply.send(Ok(()));
        }
    }

    fn answer_committed(&mut self, result: std::result::Result<(), String>) {
        for id in std::mem::take(&mut self.uncommitted) {
            if let Some(reply) = self.replies.remove(&id) {
                let _ = reply.send(result.clone());
            }
        }
    }

    fn commit_turn(&mut self) -> Result<()> {
        self.stage_state();
        if self.turn.is_empty() {
            self.say_committed();
            return Ok(());
        }
        let step = self.steps.enter("journal.commit", "");
        self.journal.commit(&self.turn)?;
        drop(step);
        self.say_committed();
        // Not on the empty-turn return above: the store was not asked.
        self.commit_refused = false;
        let turn = std::mem::take(&mut self.turn);
        self.committed
            .extend(turn.effects.iter().map(|e| e.request_id.clone()));
        for key in turn.cleared {
            self.kept.remove(&key);
            self.staged.remove(&key);
        }
        for s in turn.state {
            let key = (s.task, s.skey);
            if let Some(sig) = self.staged.remove(&key) {
                self.kept.insert(key, sig);
            }
        }
        Ok(())
    }

    fn say_committed(&mut self) {
        if !self.turn_events.is_empty() {
            let ids = std::mem::take(&mut self.turn_events);
            self.journal.committed(&ids, self.clock.now_ms());
        }
    }

    /// The store refused the turn: its effects are never requested, and the stream that made it is quarantined.
    fn discard_turn(&mut self, ev: &Event, message: &str) -> Result<()> {
        self.turn_events.clear();
        self.staged.clear();
        for e in std::mem::take(&mut self.turn).effects {
            self.pending.remove(&e.request_id);
            self.owners.remove(&e.request_id);
            self.requesters.remove(&e.request_id);
        }
        self.quarantine(ev, "scheduler", message)
    }

    fn set_timer_cause(&mut self, id: &EventId, stream: &StreamKey, tag: &str) {
        if self.boot_tags.get(&stream.0).map(String::as_str) == Some(tag) {
            self.set_cause(id, CauseKind::Period, stream.0.as_str());
        } else {
            self.set_cause(id, CauseKind::Timer, tag);
        }
    }

    fn fire(&mut self, row: &ScheduleRow) {
        let ev = Event {
            id: EventId(derive_id(format!("sched/{}", row.id))),
            stream: row.stream.clone(),
            kind: row.kind.clone(),
            at: row.at,
            cause: row.cause.clone(),
            correlation: row.correlation.clone(),
        };
        self.fire_of.insert(ev.id.clone(), row.id.clone());
        self.set_wake(&ev.id, Wake::Timer, true);
        self.set_timer_cause(&ev.id, &row.stream, &row.kind.tag);
        self.enqueue(ev);
    }

    /// Fire the schedule rows now due and time out the effects past their deadline.
    pub fn tick(&mut self) -> Result<usize> {
        let mut n = 0;
        for row in self.scheduler.pop_due(self.clock.as_ref()) {
            self.fire(&row);
            n += 1;
        }
        let now = self.clock.now_ms();
        let mut due: Vec<_> = self
            .timers
            .values()
            .filter(|r| r.at <= now)
            .map(|r| (r.at, r.id.clone()))
            .collect();
        due.sort();
        for (_, id) in due {
            if let Some(row) = self.timers.remove(&id) {
                for (name, t) in self.ticking.iter_mut() {
                    if t.armed.remove(&id) {
                        self.fired_wake.insert(name.clone());
                    }
                }
                if let Some(t) = self
                    .ticking
                    .values_mut()
                    .find(|t| t.stream.as_ref() == Some(&row.stream) && t.tag == row.kind.tag)
                {
                    (t.signal_at, t.due_at) = (None, None);
                    t.sweep_run = None;
                }
                let ev = Event {
                    cause: row.cause.clone(),
                    correlation: row.correlation.clone(),
                    ..self.local_event(&row.stream, row.kind.clone(), row.at, None)
                };
                let wake = if self.boot_tags.get(&row.stream.0) == Some(&row.kind.tag) {
                    Wake::Sweep
                } else {
                    Wake::Timer
                };
                self.set_wake(&ev.id, wake, true);
                self.set_timer_cause(&ev.id, &row.stream, &row.kind.tag);
                self.tick_of.insert(ev.id.clone(), row);
                self.enqueue_local(ev);
                n += 1;
            }
        }
        n += self.fire_wakes(now);
        let mut late: Vec<_> = self
            .running_deadlines()
            .filter(|(d, _)| *d <= now)
            .map(|(d, k)| (d, k.clone()))
            .collect();
        late.sort();
        for (_, key) in late {
            if self.complete(&key, Outcome::TimedOut)? {
                n += 1;
            }
        }
        Ok(n)
    }
}

impl Executor for Engine {
    fn submit(&mut self, id: &str, stream: &str, kind: EventKind) -> Result<()> {
        if !self.submitted_ids.insert(id.into()) {
            return Ok(());
        }
        self.submitted.push_back(id.into());
        if self.submitted.len() > SUBMITTED_KEEP {
            if let Some(old) = self.submitted.pop_front() {
                self.submitted_ids.remove(&old);
            }
        }
        let ev = Event {
            id: EventId(id.into()),
            stream: StreamKey(stream.into()),
            kind,
            at: self.clock.now_ms(),
            cause: None,
            correlation: CorrelationId(id.into()),
        };
        self.set_wake(&ev.id, Wake::Signal, true);
        self.set_cause(&ev.id, CauseKind::Event, stream);
        if memory_only_tag(&ev.kind.tag) {
            self.enqueue_local(ev);
        } else {
            self.enqueue(ev);
            // It came in from outside; the turn that handles it is the one that carries it.
            self.turn_events.retain(|kept| kept != id);
        }
        Ok(())
    }

    fn run_until_idle(&mut self) -> Result<()> {
        self.rss.reset();
        if !self.restore_stalled.is_empty() {
            let detail = std::mem::take(&mut self.restore_stalled)
                .into_iter()
                .map(|(name, why)| format!("{name}: {why}"))
                .collect::<Vec<_>>()
                .join("; ");
            let wide = self.unit("scheduler.restore", None);
            wide.set("restore.stalled", detail);
            self.finish(&wide);
        }
        let run = (|| loop {
            let fired = self.tick()?;
            let dispatched = self.pump()?;
            if (fired == 0 && dispatched == 0)
                || self.next_timer_at().is_none_or(|t| t > self.clock.now_ms())
            {
                return Ok(());
            }
        })();
        self.publish();
        run
    }

    fn pending_effects(&self) -> Vec<PendingEffect> {
        self.pending
            .values()
            .filter(|p| self.committed.contains(&p.key) || self.memory_only.contains(&p.key))
            .cloned()
            .collect()
    }

    fn complete(&mut self, key: &str, outcome: Outcome) -> Result<bool> {
        let Some(p) = self.pending.get(key).cloned() else {
            return Ok(false);
        };
        let detail = match outcome {
            // Nothing answered, so the record itself has to say what was asked.
            Outcome::TimedOut => format!("{} {} timed out", p.spec.name, p.spec.key),
            _ => outcome.detail(),
        };
        let ev = Event {
            id: EventId(derive_id(format!("{key}/outcome"))),
            stream: p.stream.clone(),
            kind: EventKind::new(outcome.tag(), &detail),
            at: self.clock.now_ms(),
            cause: Some(EventId(key.into())),
            correlation: p.correlation.clone(),
        };
        self.inherit_wake(&ev.id, &EventId(key.into()));
        let journaled = !self.memory_only.remove(key);
        if !journaled {
            self.enqueue_local(ev.clone());
        } else {
            self.resolves.insert(ev.id.clone(), key.into());
            self.enqueue(ev.clone());
        }
        self.pending.remove(key);
        self.committed.remove(key);
        self.queued.remove(key);
        if let Some(owner) = self.owners.remove(key) {
            let observed = matches!(outcome, Outcome::Succeeded(_))
                && spira_config::ticked::task_of_probe(&p.spec.name) == Some(owner.as_str());
            let track = self.tracks.entry(owner).or_default();
            if observed {
                track.observed_at = Some(ev.at);
            }
            if !matches!(outcome, Outcome::Succeeded(_)) {
                track.failure = Some(EffectFailure {
                    effect: p.spec.name.clone(),
                    detail: clip(&detail, EFFECT_DETAIL_MAX).into(),
                    at: ev.at,
                });
            }
            track.outcome = Some(match outcome {
                Outcome::Succeeded(_) => LastOutcome::Succeeded,
                Outcome::Failed(_) => LastOutcome::Failed,
                Outcome::TimedOut | Outcome::Lost => LastOutcome::TimedOut,
            });
        }
        let w = self.unit("effect", Some(&ev));
        w.set("task", p.task.as_str());
        w.set("effect.kind", p.spec.name.as_str());
        w.set("effect.key", p.spec.key.as_str());
        w.set("effect.idempotency_key", key);
        w.set("effect.requested_at", p.requested_at);
        w.set("effect.journaled", journaled);
        w.set("effect.deadline_at", p.deadline_at);
        w.set("effect.outcome", ev.kind.tag.trim_start_matches("effect."));
        if matches!(outcome, Outcome::Failed(_) | Outcome::Lost) {
            w.set("effect.detail", clip(&outcome.detail(), EFFECT_DETAIL_MAX));
        }
        w.set("effect.attempt", self.attempts.remove(key).unwrap_or(1));
        let spent = self.spent.remove(key).unwrap_or_default();
        for (program, n) in spent.children {
            w.set(&format!("effect.children.{program}"), n);
        }
        if let Some(us) = spent.cpu_us {
            w.set("effect.cpu_us", us);
        }
        if let Some(n) = spent.read_calls {
            w.set("effect.read_calls", n);
        }
        w.set("duration_ms", ev.at.saturating_sub(p.requested_at));
        self.finish(&w);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::{Boot, MemJournal, Poison, Turn};
    use crate::ports::VirtualClock;

    struct SlowToAnswer {
        clock: VirtualClock,
        ask_ms: u64,
        asked: std::sync::atomic::AtomicU32,
    }

    impl Journal for SlowToAnswer {
        fn record(&self, _: &Event) {}
        fn boot(&self) -> Result<Boot> {
            self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.clock.advance(self.ask_ms);
            Err(RuntimeError::cannot_tell(
                "journal open-effects: no reply from the store",
            ))
        }
        fn commit(&self, t: &Turn) -> Result<()> {
            MemJournal::new().commit(t)
        }
        fn poison(&self, _: &Poison) -> Result<()> {
            Ok(())
        }
        fn poisoned(&self, _: &StreamKey) -> Result<Option<Poison>> {
            Ok(None)
        }
        fn poisoned_all(&self) -> Result<Vec<Poison>> {
            Ok(vec![])
        }
    }

    #[test_id(tjh7mzx)]
    #[test]
    fn the_time_each_ask_takes_counts_toward_the_boot_bound() {
        let clock = VirtualClock::new(0);
        let j = Arc::new(SlowToAnswer {
            clock: clock.clone(),
            ask_ms: 5_000,
            asked: Default::default(),
        });
        let sleeper = clock.clone();
        let retry = BootRetry {
            call_ms: 5_000,
            bound_ms: 10_000,
            store: "the store".into(),
            ready: Arc::new(move |ms| sleeper.advance(ms)),
        };
        let err = Engine::open_with(j.clone(), Arc::new(clock.clone()), vec![], 0, retry)
            .err()
            .expect("must fail");
        assert!(
            err.0
                .contains("journal open-effects: no reply from the store"),
            "{err}"
        );
        assert!(err.0.contains("2 attempt(s)"), "{err}");
        assert_eq!(
            j.asked.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "no ask begins once 10 s are spent"
        );
    }

    /// The store's poison rows, which the operator can clear, and the reads made of them.
    struct Rows {
        inner: Arc<MemJournal>,
        cleared: std::sync::atomic::AtomicBool,
        reads: std::sync::atomic::AtomicU32,
    }

    impl Rows {
        fn standing(streams: &[&str]) -> Arc<Self> {
            let inner = MemJournal::new();
            for s in streams {
                inner
                    .poison(&Poison {
                        stream: StreamKey((*s).into()),
                        event: EventId(format!("earlier/{s}")),
                        handler: "pinger".into(),
                        message: "left by the run before".into(),
                    })
                    .unwrap();
            }
            Arc::new(Rows {
                inner,
                cleared: Default::default(),
                reads: Default::default(),
            })
        }

        fn reads(&self) -> u32 {
            self.reads.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl Journal for Rows {
        fn record(&self, ev: &Event) {
            self.inner.record(ev)
        }
        fn boot(&self) -> Result<Boot> {
            self.inner.boot()
        }
        fn commit(&self, t: &Turn) -> Result<()> {
            self.inner.commit(t)
        }
        fn poison(&self, p: &Poison) -> Result<()> {
            self.inner.poison(p)
        }
        fn poisoned(&self, stream: &StreamKey) -> Result<Option<Poison>> {
            self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(self
                .inner
                .poisoned(stream)?
                .filter(|_| !self.cleared.load(std::sync::atomic::Ordering::SeqCst)))
        }
        fn poisoned_all(&self) -> Result<Vec<Poison>> {
            self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(if self.cleared.load(std::sync::atomic::Ordering::SeqCst) {
                vec![]
            } else {
                self.inner.poisoned_all()?
            })
        }
    }

    struct Heard(Arc<std::sync::Mutex<Vec<String>>>);

    impl Handler for Heard {
        fn interests(&self) -> &[EventKindTag] {
            &["ping"]
        }
        fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
            self.0.lock().unwrap().push(ev.stream.0.clone());
            vec![]
        }
    }

    /// Pings every stream at `at` and returns the streams a handler heard.
    fn pinged(
        e: &mut Engine,
        clock: &VirtualClock,
        heard: &std::sync::Mutex<Vec<String>>,
        at: u64,
        streams: &[&str],
    ) -> Vec<String> {
        clock.advance_to(at);
        for s in streams {
            e.submit(&format!("{at}/{s}"), s, EventKind::new("ping", ""))
                .unwrap();
        }
        e.run_until_idle().unwrap();
        std::mem::take(&mut heard.lock().unwrap())
    }

    #[test_id(trsd6ki)]
    #[test]
    fn a_registration_built_with_a_refusal_shows_it_in_status_and_one_without_shows_none() {
        let status = |reg: Registration| {
            Engine::open(
                MemJournal::new(),
                Arc::new(VirtualClock::new(0)),
                vec![reg],
                1,
            )
            .unwrap()
            .status()
            .tasks[0]
                .refused
                .clone()
        };
        assert_eq!(
            status(
                Registration::new("a", Heard(Default::default())).with_refused(Some("x".into()))
            ),
            Some("x".into())
        );
        assert_eq!(
            status(Registration::new("a", Heard(Default::default()))),
            None
        );
    }

    #[test_id(tkplgbw)]
    #[test]
    fn a_stream_poisoned_before_boot_is_refused_after_the_boot_and_after_a_recheck_at_one_read_each(
    ) {
        let streams = ["a", "b", "c", "ok"];
        let (store, clock, heard) = (
            Rows::standing(&["a", "b", "c"]),
            VirtualClock::new(0),
            Arc::new(std::sync::Mutex::new(vec![])),
        );
        let mut e = Engine::open(
            store.clone(),
            Arc::new(clock.clone()),
            vec![Registration::new("pinger", Heard(heard.clone()))],
            1,
        )
        .unwrap();
        assert_eq!(pinged(&mut e, &clock, &heard, 0, &streams), ["ok"]);
        assert_eq!(store.reads(), 1, "one read at boot, however many streams");
        assert_eq!(
            pinged(&mut e, &clock, &heard, POISON_RECHECK_MS - 1, &streams),
            ["ok"]
        );
        assert_eq!(store.reads(), 1, "no read between rechecks");
        assert_eq!(
            pinged(&mut e, &clock, &heard, POISON_RECHECK_MS, &streams),
            ["ok"]
        );
        assert_eq!(store.reads(), 2, "one read at the recheck");
    }

    #[test_id(t4vjo91)]
    #[test]
    fn a_poison_cleared_in_the_store_is_seen_at_the_next_recheck_and_then_the_reads_stop() {
        let (store, clock, heard) = (
            Rows::standing(&["a"]),
            VirtualClock::new(0),
            Arc::new(std::sync::Mutex::new(vec![])),
        );
        let mut e = Engine::open(
            store.clone(),
            Arc::new(clock.clone()),
            vec![Registration::new("pinger", Heard(heard.clone()))],
            1,
        )
        .unwrap();
        assert_eq!(
            pinged(&mut e, &clock, &heard, 0, &["a"]),
            Vec::<String>::new()
        );
        store
            .cleared
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            pinged(&mut e, &clock, &heard, POISON_RECHECK_MS - 1, &["a"]),
            Vec::<String>::new(),
            "not before the recheck"
        );
        assert_eq!(
            pinged(&mut e, &clock, &heard, POISON_RECHECK_MS, &["a"]),
            ["a"]
        );
        let reads = store.reads();
        for n in 2..14 {
            assert_eq!(
                pinged(&mut e, &clock, &heard, n * POISON_RECHECK_MS, &["a"]),
                ["a"]
            );
        }
        assert_eq!(
            store.reads(),
            reads,
            "with nothing quarantined there is nothing to ask again"
        );
    }

    #[test_id(tarazm1)]
    #[test]
    fn a_poison_read_that_fails_dispatches_nothing_and_is_asked_again() {
        let (store, clock, heard) = (
            Rows::standing(&["a"]),
            VirtualClock::new(0),
            Arc::new(std::sync::Mutex::new(vec![])),
        );
        let faulty = crate::journal::FaultyJournal::new(store.clone());
        let mut e = Engine::open(
            faulty.clone(),
            Arc::new(clock.clone()),
            vec![Registration::new("pinger", Heard(heard.clone()))],
            1,
        )
        .unwrap();
        faulty.cannot_tell_next("poisoned_all");
        for s in ["a", "ok"] {
            e.submit(s, s, EventKind::new("ping", "")).unwrap();
        }
        assert!(e.run_until_idle().unwrap_err().is_cannot_tell());
        assert_eq!(
            *heard.lock().unwrap(),
            Vec::<String>::new(),
            "nothing is dispatched unchecked"
        );
        e.run_until_idle().unwrap();
        assert_eq!(*heard.lock().unwrap(), ["ok"]);
        assert_eq!(
            store.reads(),
            1,
            "the failed ask never reached the store; the next one did"
        );
    }

    /// Asks one thing of the journal per event: a schedule row at boot, nothing when it fires, an
    /// effect on `ask`, nothing when that is answered.
    struct OneRowATurn;

    impl Handler for OneRowATurn {
        fn interests(&self) -> &[EventKindTag] {
            &["boot", "rang", "ask", EFFECT_SUCCEEDED]
        }
        fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
            match ev.kind.tag.as_str() {
                "boot" => vec![Command::Schedule {
                    at: ev.at + 100,
                    kind: EventKind::new("rang", ""),
                }],
                "ask" => vec![Command::Effect(EffectSpec::keyed("write", "w", "", 1_000))],
                _ => vec![],
            }
        }
    }

    #[test_id(trtaf3e)]
    #[test]
    fn a_turn_of_a_schedule_row_or_a_mark_alone_names_the_task_that_owns_it() {
        let (journal, clock) = (MemJournal::new(), VirtualClock::new(0));
        let regs = vec![
            Registration::new("owner", OneRowATurn),
            Registration::new("bystander", Heard(Default::default())),
        ];
        let mut e = Engine::open(journal.clone(), Arc::new(clock.clone()), regs, 1).unwrap();
        let mut seen = 0;
        let mut turn = || {
            let all = journal.commits();
            assert_eq!(all.len(), seen + 1, "one turn");
            seen += 1;
            let t = all[seen - 1].clone();
            assert_eq!(t.task_names(), BTreeSet::from(["owner"]), "{t:?}");
            t
        };
        e.start("s", EventKind::new("boot", ""));
        e.run_until_idle().unwrap();
        let scheduled = turn();
        assert_eq!(
            (
                scheduled.schedules.len(),
                scheduled.state.len() + scheduled.fired.len()
            ),
            (1, 0)
        );
        clock.advance_to(100);
        e.run_until_idle().unwrap();
        let fired = turn();
        assert_eq!(
            (fired.fired.len(), fired.state.len() + fired.schedules.len()),
            (1, 0)
        );
        e.submit("a1", "s", EventKind::new("ask", "")).unwrap();
        e.run_until_idle().unwrap();
        assert_eq!(turn().effects.len(), 1);
        let key = e.pending_effects()[0].key.clone();
        e.complete(&key, Outcome::Succeeded(String::new())).unwrap();
        e.run_until_idle().unwrap();
        let resolved = turn();
        assert_eq!(
            (
                resolved.resolved.len(),
                resolved.state.len() + resolved.effects.len()
            ),
            (1, 0)
        );
    }

    #[test_id(tm7c2xk)]
    #[test]
    fn an_event_is_said_committed_with_its_turn_and_never_when_the_turn_is_refused() {
        let (journal, clock) = (MemJournal::new(), VirtualClock::new(0));
        let faulty = crate::journal::FaultyJournal::new(journal.clone());
        let mut e = Engine::open(
            faulty.clone(),
            Arc::new(clock.clone()),
            vec![Registration::new("owner", OneRowATurn)],
            1,
        )
        .unwrap();
        e.submit("kept", "s", EventKind::new("ask", "")).unwrap();
        e.run_until_idle().unwrap();
        assert!(journal.committed_ids().contains(&"kept".to_string()));
        let before = journal.committed_ids();
        faulty.refuse_next("commit");
        e.submit("refused", "t", EventKind::new("boot", ""))
            .unwrap();
        e.run_until_idle().unwrap();
        assert_eq!(
            journal.committed_ids(),
            before,
            "the refused turn is not said committed"
        );
        assert!(
            journal.history().iter().any(|h| h.id.0 == "refused"),
            "it was shipped all the same, ahead of its turn"
        );
    }

    #[test_id(tpm4n1v)]
    #[test]
    fn a_memory_only_event_is_kept_in_the_history_and_is_in_no_turn() {
        let (journal, clock) = (MemJournal::new(), VirtualClock::new(0));
        let mut e = Engine::open(
            journal.clone(),
            Arc::new(clock.clone()),
            vec![Registration::new("w", Asks)],
            1,
        )
        .unwrap();
        e.submit("a1", "s", EventKind::new("ask", "probe")).unwrap();
        e.run_until_idle().unwrap();
        let only = journal.memory_only_ids();
        assert!(!only.is_empty(), "the probe's request is kept");
        assert!(
            only.iter().all(|id| !journal.committed_ids().contains(id)),
            "no turn carries it"
        );
        assert!(journal.history().iter().all(|h| !only.contains(&h.id.0)));
    }

    struct Asks;

    impl Handler for Asks {
        fn interests(&self) -> &[EventKindTag] {
            &["ask"]
        }
        fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
            vec![Command::Probe(EffectSpec::probe(&ev.kind.body, "", 10_000))]
        }
    }

    #[test_id(tk4t452)]
    #[test]
    fn only_a_tasks_own_observe_that_answers_ok_moves_when_it_last_observed() {
        let clock = VirtualClock::new(0);
        let mut e = Engine::open(
            MemJournal::new(),
            Arc::new(clock.clone()),
            vec![Registration::new("w", Asks)],
            1,
        )
        .unwrap();
        let mut answered = |at: u64, effect: &str, outcome: Outcome| {
            clock.advance_to(at);
            e.submit(&format!("{at}"), "s", EventKind::new("ask", effect))
                .unwrap();
            e.run_until_idle().unwrap();
            let key = e.pending_effects()[0].key.clone();
            assert!(e.complete(&key, outcome).unwrap());
            e.run_until_idle().unwrap();
            e.status().tasks[0].observed_at
        };
        let ok = || Outcome::Succeeded(String::new());
        assert_eq!(
            answered(100, "w.observe", Outcome::Failed("store down".into())),
            None
        );
        assert_eq!(answered(200, "w.observe", Outcome::TimedOut), None);
        assert_eq!(answered(300, "w.land", ok()), None);
        assert_eq!(answered(400, "other.observe", ok()), None);
        assert_eq!(answered(500, "w.observe", ok()), Some(500));
        assert_eq!(
            answered(600, "w.observe", Outcome::Failed("store down".into())),
            Some(500)
        );
        assert_eq!(answered(700, "w.land", ok()), Some(500));
        assert_eq!(answered(800, "w.observe", ok()), Some(800));
        answered(900, "w.observe", Outcome::TimedOut);
        let timed_out = e.status().tasks[0].last_failure.clone().unwrap().detail;
        assert!(timed_out.contains("w.observe"), "{timed_out}");
    }

    #[test_id(txyowbj)]
    #[test]
    fn a_halt_reports_its_reason_and_time_until_the_resume_and_survives_a_restart() {
        let clock = VirtualClock::new(0);
        let journal = MemJournal::new();
        let open = || {
            Engine::open(
                journal.clone(),
                Arc::new(clock.clone()),
                vec![Registration::new("w", Asks)],
                1,
            )
            .unwrap()
        };
        let mut e = open();
        assert_eq!(e.status().halt, None);
        clock.advance_to(700);
        e.submit(
            "h",
            HALT_STREAM,
            EventKind::new(SCHEDULER_HALTED, "drain: planted"),
        )
        .unwrap();
        e.run_until_idle().unwrap();
        let note = Some(HaltNote {
            reason: "drain: planted".into(),
            at: 700,
        });
        assert_eq!(e.status().halt, note);
        drop(e);
        let mut e = open();
        assert_eq!(e.status().halt, note, "a restart keeps the halt's reason");
        e.submit("r", HALT_STREAM, EventKind::new(SCHEDULER_RESUMED, ""))
            .unwrap();
        e.run_until_idle().unwrap();
        assert_eq!(e.status().halt, None);
    }

    struct Writes;

    impl Handler for Writes {
        fn interests(&self) -> &[EventKindTag] {
            &["write"]
        }
        fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
            vec![Command::Effect(EffectSpec::keyed(
                "w.land",
                &ev.kind.body,
                &ev.kind.body,
                10_000,
            ))]
        }
    }

    fn open_writes(journal: &Arc<MemJournal>) -> Result<Engine> {
        Engine::open(
            journal.clone(),
            Arc::new(VirtualClock::new(0)),
            vec![Registration::new("w", Writes)],
            1,
        )
    }

    fn seed_scheduler(journal: &MemJournal, rows: &[(&str, &str)]) {
        let state = rows
            .iter()
            .map(|(k, v)| StateRow {
                task: SCHEDULER_TASK.into(),
                skey: (*k).into(),
                value: (*v).into(),
                at: 0,
            })
            .collect();
        journal
            .commit(&Turn {
                state,
                ..Default::default()
            })
            .unwrap();
    }

    fn held_event(n: u32) -> Event {
        let body = serde_json::to_string(&HeldBody {
            stream: StreamKey("s".into()),
            task: "w".into(),
            spec: EffectSpec::keyed("w.land", format!("k{n}"), "", 10_000),
        })
        .unwrap();
        Event {
            id: EventId(derive_id(format!("held{n}"))),
            stream: StreamKey(HALT_STREAM.into()),
            kind: EventKind::new(EFFECT_HELD, &body),
            at: 5,
            cause: None,
            correlation: CorrelationId(format!("held{n}")),
        }
    }

    fn stored_halt_note(journal: &MemJournal) -> Option<String> {
        journal
            .state_row(&(SCHEDULER_TASK.into(), HALT_NOTE_KEY.into()))
            .map(|r| r.value)
    }

    fn requested_keys(journal: &MemJournal) -> Vec<String> {
        journal
            .log()
            .iter()
            .filter(|e| e.kind.tag == EFFECT_REQUESTED)
            .map(|e| {
                serde_json::from_str::<RequestBody>(&e.kind.body)
                    .unwrap()
                    .spec
                    .key
            })
            .collect()
    }

    #[test_id(tqcwdwm)]
    #[test]
    fn a_resume_from_an_inherited_halt_restarts_not_halted_with_no_note() {
        let journal = MemJournal::new();
        seed_scheduler(&journal, &[(HALTED_KEY, "1")]);
        let mut e = open_writes(&journal).unwrap();
        assert!(e.status().halted);
        e.submit("r", HALT_STREAM, EventKind::new(SCHEDULER_RESUMED, ""))
            .unwrap();
        e.run_until_idle().unwrap();
        assert_eq!(stored_halt_note(&journal).as_deref(), Some("null"));
        drop(e);
        let e = open_writes(&journal).unwrap();
        assert!(!e.status().halted);
        assert_eq!(e.status().halt, None);
    }

    #[test_id(tvol67l)]
    #[test]
    fn effects_held_under_an_inherited_halt_survive_a_restart_and_resume_in_order() {
        let journal = MemJournal::new();
        seed_scheduler(&journal, &[(HALTED_KEY, "1")]);
        let mut e = open_writes(&journal).unwrap();
        for k in ["a", "b", "c"] {
            e.submit(k, "s", EventKind::new("write", k)).unwrap();
            e.run_until_idle().unwrap();
        }
        assert_eq!(e.status().held, 3);
        assert_eq!(stored_halt_note(&journal).as_deref(), Some("null"));
        drop(e);
        let mut e = open_writes(&journal).unwrap();
        let st = e.status();
        assert!(st.halted);
        assert_eq!((st.halt, st.held), (None, 3));
        e.submit("r", HALT_STREAM, EventKind::new(SCHEDULER_RESUMED, ""))
            .unwrap();
        e.run_until_idle().unwrap();
        assert_eq!(requested_keys(&journal), ["a", "b", "c"]);
        assert_eq!(e.status().held, 0);
    }

    #[test_id(tsl7b4n)]
    #[test]
    fn standing_by_holds_work_apart_from_the_operators_halt() {
        let journal = MemJournal::new();
        let mut e = open_writes(&journal).unwrap();
        e.stand_by_at_boot();
        let say = |e: &mut Engine, id: &str, stream: &str, tag: EventKindTag, body: &str| {
            e.submit(id, stream, EventKind::new(tag, body)).unwrap();
            e.run_until_idle().unwrap();
        };
        say(&mut e, "a", "s", "write", "a");
        say(&mut e, "h", HALT_STREAM, SCHEDULER_HALTED, "operator");
        say(&mut e, "l1", HALT_STREAM, SCHEDULER_LEASE, "");
        let st = e.status();
        assert!(st.halted, "getting the lease back clears no halt");
        assert_eq!(st.held, 1);
        say(&mut e, "l2", HALT_STREAM, SCHEDULER_LEASE, "cut");
        say(&mut e, "r", HALT_STREAM, SCHEDULER_RESUMED, "");
        assert!(!e.status().halted);
        assert_eq!(
            e.status().held,
            1,
            "a resume does not work without the lease"
        );
        assert_eq!(requested_keys(&journal), [""; 0]);
        say(&mut e, "l3", HALT_STREAM, SCHEDULER_LEASE, "");
        assert_eq!(requested_keys(&journal), ["a"]);
        assert_eq!(e.status().held, 0);
    }

    #[test_id(t0tk0mk)]
    #[test]
    fn a_null_halt_note_row_restores_halted_with_its_held_effects_and_no_note() {
        let held = serde_json::to_string(&[held_event(1), held_event(2)]).unwrap();
        for note in [Some("null"), None] {
            let journal = MemJournal::new();
            let mut rows = vec![(HALTED_KEY, "1"), (HELD_KEY, held.as_str())];
            rows.extend(note.map(|n| (HALT_NOTE_KEY, n)));
            seed_scheduler(&journal, &rows);
            let st = open_writes(&journal).unwrap().status();
            assert!(st.halted, "{note:?}");
            assert_eq!((st.halt, st.held), (None, 2), "{note:?}");
        }
    }

    #[test_id(tx27ag2)]
    #[test]
    fn a_populated_halt_note_row_restores_its_reason_and_time_with_the_held_effects() {
        let held = serde_json::to_string(&[held_event(1)]).unwrap();
        let journal = MemJournal::new();
        seed_scheduler(
            &journal,
            &[
                (HALTED_KEY, "1"),
                (HELD_KEY, &held),
                (HALT_NOTE_KEY, r#"{"reason":"drain","at":9}"#),
            ],
        );
        let st = open_writes(&journal).unwrap().status();
        assert!(st.halted);
        assert_eq!(
            st.halt,
            Some(HaltNote {
                reason: "drain".into(),
                at: 9
            })
        );
        assert_eq!(st.held, 1);
    }

    #[test_id(tetpai8)]
    #[test]
    fn a_halt_note_row_that_is_neither_null_nor_a_note_refuses_the_open() {
        let journal = MemJournal::new();
        seed_scheduler(&journal, &[(HALTED_KEY, "1"), (HALT_NOTE_KEY, "\"oops\"")]);
        let err = open_writes(&journal).err().expect("refused").to_string();
        assert!(err.contains("halt-note"), "{err}");
    }

    struct Waker(std::sync::atomic::AtomicBool);

    impl Handler for Waker {
        fn interests(&self) -> &[EventKindTag] {
            &["boot", "other", "sched", "ask", EFFECT_SUCCEEDED]
        }
        fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
            match ev.kind.tag.as_str() {
                "boot" if !self.0.swap(true, std::sync::atomic::Ordering::SeqCst) => vec![
                    Command::Timer {
                        at: ev.at + 1_000,
                        kind: EventKind::new("boot", ""),
                    },
                    Command::Timer {
                        at: ev.at + 500,
                        kind: EventKind::new("other", ""),
                    },
                    Command::Schedule {
                        at: ev.at + 300,
                        kind: EventKind::new("sched", ""),
                    },
                    Command::Probe(EffectSpec::probe("look", "", 10_000)),
                ],
                "boot" => vec![Command::Timer {
                    at: ev.at + 1_000,
                    kind: EventKind::new("boot", ""),
                }],
                "ask" | "other" | "sched" | "effect.succeeded" => {
                    vec![Command::Emit(EventKind::new("answered", ""))]
                }
                _ => vec![],
            }
        }
    }

    fn wake_of_dispatch(sink: &crate::wide::MemSink, kind: &str) -> Vec<String> {
        let want: Value = kind.into();
        sink.records()
            .iter()
            .filter(|r| {
                r.get("unit") == Some(&"dispatch".into()) && r.get("event.kind") == Some(&want)
            })
            .filter_map(|r| match r.get("wake") {
                Some(Value::Str(w)) => Some(w.clone()),
                _ => None,
            })
            .collect()
    }

    #[test_id(tn7w4cg)]
    #[test]
    fn each_run_writes_one_task_run_record_naming_its_task_and_cause_kind() {
        let clock = VirtualClock::new(0);
        let sink = crate::wide::MemSink::new();
        let regs = vec![Registration::new("waker", Waker(Default::default()))];
        let mut e = Engine::open(MemJournal::new(), Arc::new(clock.clone()), regs, 1)
            .unwrap()
            .with_sink(sink.clone());
        e.start("s", EventKind::new("boot", ""));
        e.run_until_idle().unwrap();
        let probe = e
            .pending_effects()
            .into_iter()
            .find(|p| p.spec.name == "look")
            .expect("the boot tick asked a probe")
            .key;
        assert!(e
            .complete(&probe, Outcome::Succeeded(String::new()))
            .unwrap());
        e.run_until_idle().unwrap();
        e.submit("ask-1", "s", EventKind::new("ask", "")).unwrap();
        e.run_until_idle().unwrap();
        let runs: Vec<(Value, Value)> = sink
            .records()
            .iter()
            .filter(|r| r.get("unit") == Some(&RUN_UNIT.into()))
            .map(|r| (r["task"].clone(), r["cause"].clone()))
            .collect();
        assert_eq!(
            runs,
            vec![
                ("waker".into(), "boot".into()),
                ("waker".into(), "event".into())
            ],
            "the answer to the probe began no run of its own"
        );
    }

    #[test_id(tf3lykx)]
    #[test]
    fn every_dispatch_names_what_woke_it_and_the_status_counts_runs_by_wake() {
        let clock = VirtualClock::new(0);
        let sink = crate::wide::MemSink::new();
        let regs = vec![Registration::new("waker", Waker(Default::default()))];
        let mut e = Engine::open(MemJournal::new(), Arc::new(clock.clone()), regs, 1)
            .unwrap()
            .with_sink(sink.clone());
        e.start("s", EventKind::new("boot", ""));
        e.run_until_idle().unwrap();
        let probe = e
            .pending_effects()
            .into_iter()
            .find(|p| p.spec.name == "look")
            .expect("the boot tick asked a probe")
            .key;
        assert!(e
            .complete(&probe, Outcome::Succeeded(String::new()))
            .unwrap());
        e.run_until_idle().unwrap();
        clock.advance(300);
        e.run_until_idle().unwrap();
        clock.advance(200);
        e.run_until_idle().unwrap();
        e.submit("ask-1", "s", EventKind::new("ask", "")).unwrap();
        e.run_until_idle().unwrap();

        let sweep = |k| wake_of_dispatch(&sink, k);
        assert_eq!(sweep("boot"), vec!["sweep"]);
        assert_eq!(
            sweep(EFFECT_SUCCEEDED),
            vec!["sweep"],
            "an answer carries the wake of the run that asked"
        );
        assert_eq!(sweep("other"), vec!["timer"]);
        assert_eq!(sweep("sched"), vec!["timer"]);
        assert_eq!(sweep("ask"), vec!["signal"]);
        let runs = |e: &Engine| e.status().tasks[0].runs_by_wake.clone();
        assert_eq!(
            runs(&e),
            BTreeMap::from([
                ("sweep".into(), 1),
                ("timer".into(), 2),
                ("signal".into(), 1)
            ])
        );

        clock.advance(500);
        e.run_until_idle().unwrap();
        assert_eq!(
            sweep("boot"),
            vec!["sweep", "sweep"],
            "the re-armed boot tick is a sweep"
        );
        assert_eq!(runs(&e)["sweep"], 2);
    }

    struct Asker;

    impl Handler for Asker {
        fn interests(&self) -> &[EventKindTag] {
            &["boot"]
        }
        fn handle(&self, _: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
            ["a", "b", "c", "d"]
                .iter()
                .map(|n| Command::Probe(EffectSpec::probe(*n, "", 10_000)))
                .collect()
        }
    }

    #[test_id(t7dho38)]
    #[test]
    fn a_failed_effect_names_why_on_its_wide_event() {
        let sink = crate::wide::MemSink::new();
        let regs = vec![Registration::new("asker", Asker)];
        let mut e = Engine::open(MemJournal::new(), Arc::new(VirtualClock::new(0)), regs, 1)
            .unwrap()
            .with_sink(sink.clone());
        e.start("s", EventKind::new("boot", ""));
        e.run_until_idle().unwrap();
        let key = |e: &Engine, n: &str| {
            e.pending_effects()
                .into_iter()
                .find(|p| p.spec.name == n)
                .expect("asked")
                .key
        };
        let why = "AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY are not in the environment";
        let long = format!("a{}", "é".repeat(2_500));
        assert!(e
            .complete(&key(&e, "a"), Outcome::Failed(why.into()))
            .unwrap());
        assert!(e
            .complete(&key(&e, "b"), Outcome::Failed(long.clone()))
            .unwrap());
        assert!(e
            .complete(&key(&e, "c"), Outcome::Succeeded("fine".into()))
            .unwrap());
        assert!(e.complete(&key(&e, "d"), Outcome::Lost).unwrap());
        let details: Vec<Option<Value>> = sink
            .records()
            .iter()
            .filter(|r| r.get("unit") == Some(&"effect".into()))
            .map(|r| r.get("effect.detail").cloned())
            .collect();
        assert_eq!(details.len(), 4);
        assert_eq!(details[0], Some(why.into()));
        let Some(Value::Str(clipped)) = &details[1] else {
            panic!("a long failure keeps a detail")
        };
        assert_eq!(
            clipped.len(),
            EFFECT_DETAIL_MAX - 1,
            "the odd offset forces the boundary back-off"
        );
        assert!(long.starts_with(clipped.as_str()));
        assert_eq!(details[2], None);
        assert_eq!(details[3], Some(LOST_AT_RESTART.into()));
    }

    struct Writer;

    impl Handler for Writer {
        fn interests(&self) -> &[EventKindTag] {
            &["boot"]
        }
        fn handle(&self, _: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
            vec![Command::Effect(EffectSpec::keyed(
                "write",
                "write:key",
                "",
                10_000,
            ))]
        }
    }

    #[test_id(tj5k9hu)]
    #[test]
    fn a_journaled_effects_record_names_its_task_key_request_and_times() {
        let (clock, sink) = (VirtualClock::new(5_000), crate::wide::MemSink::new());
        let mut e = Engine::open(
            MemJournal::new(),
            Arc::new(clock.clone()),
            vec![Registration::new("writer", Writer)],
            1,
        )
        .unwrap()
        .with_sink(sink.clone());
        e.start("s", EventKind::new("boot", ""));
        e.run_until_idle().unwrap();
        let request = e.pending_effects().pop().expect("the write is pending").key;
        clock.advance(250);
        assert!(e
            .complete(&request, Outcome::Succeeded(String::new()))
            .unwrap());
        let record = sink
            .records()
            .into_iter()
            .find(|r| r.get("unit") == Some(&"effect".into()))
            .expect("one effect record");
        let want: [(&str, Value); 8] = [
            ("task", "writer".into()),
            ("effect.key", "write:key".into()),
            ("effect.idempotency_key", request.as_str().into()),
            ("effect.outcome", "succeeded".into()),
            ("effect.requested_at", 5_000u64.into()),
            ("event.at", 5_250u64.into()),
            ("duration_ms", 250u64.into()),
            ("effect.journaled", true.into()),
        ];
        for (field, value) in want {
            assert_eq!(record.get(field), Some(&value), "{field}: {record:?}");
        }
    }

    #[test_id(tmkma6k)]
    #[test]
    fn a_succeeded_probes_record_says_it_was_not_journaled() {
        let sink = crate::wide::MemSink::new();
        let mut e = Engine::open(
            MemJournal::new(),
            Arc::new(VirtualClock::new(0)),
            vec![Registration::new("asker", Asker)],
            1,
        )
        .unwrap()
        .with_sink(sink.clone());
        e.start("s", EventKind::new("boot", ""));
        e.run_until_idle().unwrap();
        let probe = e.pending_effects().pop().expect("a probe is pending").key;
        assert!(e
            .complete(&probe, Outcome::Succeeded(String::new()))
            .unwrap());
        let record = sink
            .records()
            .into_iter()
            .find(|r| r.get("unit") == Some(&"effect".into()))
            .expect("one effect record");
        assert_eq!(
            record.get("effect.journaled"),
            Some(&false.into()),
            "{record:?}"
        );
    }

    /// A tick that re-arms itself every 30 s, and optionally asks a due time and an act.
    struct Poller {
        tag: &'static str,
        act: bool,
        dues: Vec<u64>,
    }

    impl Handler for Poller {
        fn interests(&self) -> &[EventKindTag] {
            std::slice::from_ref(&self.tag)
        }
        fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
            let mut cmds = vec![Command::Timer {
                at: ev.at + 30_000,
                kind: EventKind::new(self.tag, "again"),
            }];
            cmds.extend(
                self.dues
                    .iter()
                    .filter(|_| ev.at == 0)
                    .map(|at| Command::Due { at: *at }),
            );
            if self.act && ev.at > 0 {
                cmds.push(Command::Effect(EffectSpec::keyed("write", "w", "", 1_000)));
            }
            cmds
        }
    }

    fn woken(
        name: &'static str,
        reads: &[&'static str],
        polls: bool,
        min_gap_ms: u64,
        dues: &[u64],
        act: bool,
    ) -> Registration {
        Registration::new(
            name,
            Poller {
                tag: name,
                act,
                dues: dues.to_vec(),
            },
        )
        .with_wake(crate::event::Wake {
            reads: reads.to_vec(),
            min_gap_ms,
            period_ms: polls.then_some(30_000),
            ..Default::default()
        })
    }

    fn started(
        regs: Vec<Registration>,
        clock: &VirtualClock,
        changes: &Arc<crate::changes::ScriptedChanges>,
    ) -> Engine {
        let streams: Vec<String> = regs.iter().map(|r| r.name.clone()).collect();
        let mut e = Engine::open(MemJournal::new(), Arc::new(clock.clone()), regs, 1)
            .unwrap()
            .with_sweep(60_000, changes.clone());
        for s in &streams {
            e.start(s, EventKind::new(s, ""));
        }
        e.run_until_idle().unwrap();
        e
    }

    fn changed(e: &mut Engine, id: &str, keys: &[&str], reload: bool) {
        changed_at(e, id, 1, keys, reload);
    }

    fn changed_at(e: &mut Engine, id: &str, rev: u64, keys: &[&str], reload: bool) {
        changed_after(e, id, rev, None, keys, reload);
    }

    fn changed_after(
        e: &mut Engine,
        id: &str,
        rev: u64,
        after: Option<u64>,
        keys: &[&str],
        reload: bool,
    ) {
        let c = StoreChanged {
            rev,
            keys: keys.iter().map(|k| k.to_string()).collect(),
            reload,
            after,
            ..Default::default()
        };
        e.submit(id, STORE_STREAM, c.kind()).unwrap();
    }

    fn runs(e: &Engine, task: &str) -> u64 {
        e.status()
            .tasks
            .iter()
            .find(|t| t.name == task)
            .unwrap()
            .runs_by_wake
            .values()
            .sum()
    }

    fn wake_runs(e: &Engine, task: &str, wake: &str) -> u64 {
        e.status()
            .tasks
            .iter()
            .find(|t| t.name == task)
            .unwrap()
            .runs_by_wake
            .get(wake)
            .copied()
            .unwrap_or(0)
    }

    fn quiet() -> (VirtualClock, Arc<crate::changes::ScriptedChanges>) {
        let changes = Arc::new(crate::changes::ScriptedChanges::default());
        changes.set(1);
        (VirtualClock::new(0), changes)
    }

    #[test_id(tk26o8g)]
    #[test]
    fn a_backstop_runs_a_row_once_per_period_with_no_pass_and_leaves_every_other_row_as_it_was() {
        let hour = |with_backstop: bool| {
            let (clock, changes) = quiet();
            let backstop = crate::event::Wake {
                reads: vec!["a/"],
                backstop_ms: Some(600_000),
                ..Default::default()
            };
            let mut regs = vec![
                woken("plain", &["p/"], true, 0, &[], false),
                woken("none", &["n/"], false, 0, &[], false),
            ];
            if with_backstop {
                regs.push(
                    Registration::new(
                        "back",
                        Looker {
                            tag: "back",
                            seen: Seen::default(),
                        },
                    )
                    .with_wake(backstop),
                );
            }
            let mut e = started(regs, &clock, &changes);
            for _ in 0..60 {
                clock.advance(60_000);
                e.run_until_idle().unwrap();
            }
            (
                runs(&e, "plain"),
                runs(&e, "none"),
                if with_backstop { runs(&e, "back") } else { 0 },
            )
        };
        let (plain, none, back) = hour(true);
        let (plain_alone, none_alone, _) = hour(false);
        assert_eq!(
            (plain, none),
            (plain_alone, none_alone),
            "a backstop on one row changed another row's wakes"
        );
        assert_eq!(
            none, 1,
            "a row with no period runs no tick because time passed"
        );
        assert_eq!(
            back,
            1 + 6,
            "the boot pass and one a backstop apart over the hour"
        );
    }

    #[test_id(tfusid4)]
    #[test]
    fn a_backstop_with_no_sweep_is_armed_as_it_is_with_one() {
        let wake = crate::event::Wake {
            reads: vec!["a/"],
            backstop_ms: Some(600_000),
            ..Default::default()
        };
        let mut e = Engine::open(
            MemJournal::new(),
            Arc::new(VirtualClock::new(0)),
            vec![Registration::new(
                "back",
                Looker {
                    tag: "back",
                    seen: Seen::default(),
                },
            )
            .with_wake(wake)],
            1,
        )
        .unwrap();
        e.start("back", EventKind::new("back", ""));
        e.run_until_idle().unwrap();
        assert_eq!(e.next_timer_at(), Some(600_000));
    }

    #[test_id(tsk31ni)]
    #[test]
    fn a_write_wakes_exactly_the_tasks_that_declare_it() {
        let (clock, changes) = quiet();
        let regs = vec![
            woken("a", &["a/"], false, 0, &[], false),
            woken("b", &["b/"], false, 0, &[], false),
            woken("c", &["a/x"], false, 0, &[], false),
        ];
        let mut e = started(regs, &clock, &changes);
        changed(&mut e, "c1", &["a/x/1"], false);
        e.run_until_idle().unwrap();
        assert_eq!(
            (
                wake_runs(&e, "a", "signal"),
                wake_runs(&e, "b", "signal"),
                wake_runs(&e, "c", "signal")
            ),
            (1, 0, 1)
        );
    }

    #[test_id(tu5m2yb)]
    #[test]
    fn a_key_the_source_names_unmoved_wakes_no_task_and_does_not_leave_the_sweep_a_move_to_find() {
        let (clock, changes) = quiet();
        let mut e = started(
            vec![woken("a", &["a/"], false, 0, &[], false)],
            &clock,
            &changes,
        );
        let boot = wake_runs(&e, "a", "sweep");
        changes.set(2);
        let c = StoreChanged {
            rev: 2,
            keys: vec!["a/x".into()],
            unmoved: vec!["a/x".into()],
            ..Default::default()
        };
        e.submit("c1", STORE_STREAM, c.kind()).unwrap();
        e.run_until_idle().unwrap();
        clock.advance(120_000);
        e.run_until_idle().unwrap();
        assert_eq!(
            (
                wake_runs(&e, "a", "signal"),
                wake_runs(&e, "a", "sweep") - boot
            ),
            (0, 0),
            "neither the write nor the sweep ran it"
        );
        changes.set(3);
        changed_at(&mut e, "c2", 3, &["a/x"], false);
        e.run_until_idle().unwrap();
        assert_eq!(
            wake_runs(&e, "a", "signal"),
            1,
            "the matcher is not silent for a key that moved"
        );
    }

    #[test_id(th6rul1)]
    #[test]
    fn a_lifecycle_write_wakes_a_row_that_reads_only_lifecycle_and_an_audit_key_does_not() {
        let (clock, changes) = quiet();
        let mut e = started(
            vec![woken("only", &["lifecycle/"], false, 0, &[], false)],
            &clock,
            &changes,
        );
        changed(
            &mut e,
            "c1",
            &["events/00000000000000000042", "runtime/state/t/k"],
            false,
        );
        e.run_until_idle().unwrap();
        assert_eq!(wake_runs(&e, "only", "signal"), 0);
        changed(&mut e, "c2", &["lifecycle/sp-x"], false);
        e.run_until_idle().unwrap();
        assert_eq!(wake_runs(&e, "only", "signal"), 1);
    }

    #[test_id(t71q1wh)]
    #[test]
    fn ten_writes_in_one_turn_wake_a_declaring_task_once() {
        let (clock, changes) = quiet();
        let mut e = started(
            vec![woken("a", &["a/"], false, 0, &[], false)],
            &clock,
            &changes,
        );
        for i in 0..10 {
            changed(&mut e, &format!("c{i}"), &["a/x"], false);
        }
        e.run_until_idle().unwrap();
        assert_eq!(wake_runs(&e, "a", "signal"), 1);
    }

    #[test_id(tsdcvip)]
    #[test]
    fn a_reload_wakes_every_task_that_declared_reads_once() {
        let (clock, changes) = quiet();
        let regs = vec![
            woken("a", &["a/"], false, 0, &[], false),
            woken("b", &["b/"], true, 0, &[], false),
        ];
        let mut e = started(regs, &clock, &changes);
        changed(&mut e, "r1", &[], true);
        e.run_until_idle().unwrap();
        assert_eq!(
            (wake_runs(&e, "a", "signal"), wake_runs(&e, "b", "signal")),
            (1, 1)
        );
    }

    #[test_id(txd3zav)]
    #[test]
    fn a_swallowed_wake_up_is_found_by_the_next_sweep_and_the_one_after_runs_nothing() {
        let (clock, changes) = quiet();
        let mut e = started(
            vec![woken("a", &["a/"], false, 0, &[], true)],
            &clock,
            &changes,
        );
        changes.set(7);
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        assert_eq!(
            wake_runs(&e, "a", "sweep"),
            2,
            "the boot tick and the sweep's"
        );
        assert_eq!(
            e.status().tasks[0].sweep_found,
            0,
            "held until a change or the next sweep"
        );
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        assert_eq!(wake_runs(&e, "a", "sweep"), 2);
        assert_eq!(e.status().tasks[0].sweep_found, 1);
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        assert_eq!(e.status().tasks[0].sweep_found, 1);
    }

    fn sweep_found_records(sink: &crate::wide::MemSink) -> Vec<i64> {
        sink.records()
            .iter()
            .filter(|r| r.get("unit") == Some(&"wake.sweep_found".into()))
            .filter_map(|r| match r.get("wake.sweep_found_total") {
                Some(Value::Int(n)) => Some(*n),
                _ => None,
            })
            .collect()
    }

    struct Audit(std::sync::Mutex<Vec<SweepFound>>);

    impl Handler for Audit {
        fn interests(&self) -> &[EventKindTag] {
            &[WAKE_SWEEP_FOUND]
        }
        fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
            assert_eq!(ev.stream.0, WAKE_AUDIT_STREAM);
            self.0
                .lock()
                .unwrap()
                .push(serde_json::from_str(&ev.kind.body).unwrap());
            vec![]
        }
    }

    struct Shared(Arc<Audit>);

    impl Handler for Shared {
        fn interests(&self) -> &[EventKindTag] {
            self.0.interests()
        }
        fn handle(&self, c: &Ctx, v: &Projection, ev: &Event) -> Vec<Command> {
            self.0.handle(c, v, ev)
        }
    }

    fn audited(
        clock: &VirtualClock,
        changes: &Arc<crate::changes::ScriptedChanges>,
    ) -> (Engine, Arc<Audit>) {
        let audit = Arc::new(Audit(Default::default()));
        let regs = vec![
            woken("a", &["a/"], false, 0, &[], true),
            Registration::new("audit", Shared(audit.clone())),
        ];
        let mut e = Engine::open(MemJournal::new(), Arc::new(clock.clone()), regs, 1)
            .unwrap()
            .with_sweep(60_000, changes.clone());
        e.start("a", EventKind::new("a", ""));
        e.run_until_idle().unwrap();
        (e, audit)
    }

    fn sweep_once(e: &mut Engine, clock: &VirtualClock) {
        clock.advance(60_000);
        e.run_until_idle().unwrap();
    }

    #[test_id(tzh6kfp)]
    #[test]
    fn a_swallowed_wake_up_emits_a_counted_record_and_a_wake_audit_event_each_time() {
        let (clock, changes) = quiet();
        let sink = crate::wide::MemSink::new();
        let audit = Arc::new(Audit(Default::default()));
        let regs = vec![
            woken("a", &["a/"], false, 0, &[], true),
            Registration::new("audit", Shared(audit.clone())),
        ];
        let mut e = Engine::open(MemJournal::new(), Arc::new(clock.clone()), regs, 1)
            .unwrap()
            .with_sweep(60_000, changes.clone())
            .with_sink(sink.clone());
        e.start("a", EventKind::new("a", ""));
        e.run_until_idle().unwrap();
        assert!(sweep_found_records(&sink).is_empty());
        changes.set(7);
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        assert!(sweep_found_records(&sink).is_empty(), "held");
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        assert_eq!(sweep_found_records(&sink), vec![1_i64]);
        let first = audit.0.lock().unwrap().clone();
        assert_eq!(
            first,
            vec![SweepFound {
                task: "a".into(),
                count: 1,
                rev: 7,
                reads: vec!["a/".into()],
                lost: true,
                changed: vec![]
            }]
        );
        changes.set(9);
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        assert_eq!(
            sweep_found_records(&sink),
            vec![1_i64],
            "the second find is held"
        );
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        assert_eq!(sweep_found_records(&sink), vec![1_i64, 2]);
        assert_eq!(audit.0.lock().unwrap().len(), 2);
    }

    fn lost_flags(sink: &crate::wide::MemSink) -> Vec<bool> {
        sink.records()
            .iter()
            .filter(|r| r.get("unit") == Some(&"wake.sweep_found".into()))
            .filter_map(|r| match r.get("wake.lost") {
                Some(Value::Bool(b)) => Some(*b),
                _ => None,
            })
            .collect()
    }

    fn sweep_finding(boot_rev: Option<u64>, heard: Option<u64>) -> Vec<bool> {
        let (clock, changes) = if boot_rev.is_some() {
            quiet()
        } else {
            (
                VirtualClock::new(0),
                Arc::new(crate::changes::ScriptedChanges::default()),
            )
        };
        let sink = crate::wide::MemSink::new();
        let regs = vec![woken("a", &["a/"], false, 0, &[], true)];
        let mut e = Engine::open(MemJournal::new(), Arc::new(clock.clone()), regs, 1)
            .unwrap()
            .with_sweep(60_000, changes.clone())
            .with_sink(sink.clone());
        e.start("a", EventKind::new("a", ""));
        e.run_until_idle().unwrap();
        changes.set(if boot_rev.is_none() { 5 } else { 7 });
        if let Some(rev) = heard {
            changed_at(&mut e, "c1", rev, &["z/1"], false);
        }
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        assert!(lost_flags(&sink).is_empty(), "held");
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        lost_flags(&sink)
    }

    #[test_id(tzgigsj)]
    #[test]
    fn a_change_the_source_never_announced_is_found_as_lost() {
        assert_eq!(sweep_finding(Some(1), None), vec![true]);
    }

    #[test_id(t71iarw)]
    #[test]
    fn a_change_the_engine_heard_and_no_read_named_is_not_lost() {
        assert_eq!(sweep_finding(Some(1), Some(7)), vec![false]);
    }

    #[test_id(te5jp9a)]
    #[test]
    fn a_row_booted_before_the_table_had_a_revision_is_not_lost() {
        assert_eq!(sweep_finding(None, None), vec![false]);
    }

    #[test_id(te35jta)]
    #[test]
    fn an_idle_hour_with_the_sweep_on_dispatches_nothing_and_commits_nothing() {
        let (clock, changes) = quiet();
        let mut e = started(
            vec![woken("a", &["a/"], false, 0, &[], true)],
            &clock,
            &changes,
        );
        let before = (runs(&e, "a"), e.projection().total());
        for _ in 0..60 {
            clock.advance(60_000);
            e.run_until_idle().unwrap();
        }
        assert_eq!((runs(&e, "a"), e.projection().total()), before);
        assert_eq!(e.next_timer_at(), Some(clock.now_ms() + 60_000));
        assert_eq!(e.status().tasks[0].next_due_at, e.next_timer_at());
    }

    /// A tick that re-arms itself every 30 s and records what its run was delivered.
    struct Looker {
        tag: &'static str,
        seen: Arc<std::sync::Mutex<Vec<Vec<String>>>>,
    }

    impl Handler for Looker {
        fn interests(&self) -> &[EventKindTag] {
            std::slice::from_ref(&self.tag)
        }
        fn handle(&self, ctx: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
            self.seen.lock().unwrap().push(ctx.delivered().to_vec());
            vec![Command::Timer {
                at: ev.at + 30_000,
                kind: EventKind::new(self.tag, "again"),
            }]
        }
    }

    type Seen = Arc<std::sync::Mutex<Vec<Vec<String>>>>;

    fn watching(
        name: &'static str,
        files: &[&str],
        period_ms: Option<u64>,
        min_gap_ms: u64,
        delivery: Delivery,
    ) -> (Registration, Seen) {
        let seen = Seen::default();
        let wake = crate::event::Wake {
            files: files.iter().map(Into::into).collect(),
            min_gap_ms,
            period_ms,
            delivery,
            ..Default::default()
        };
        (
            Registration::new(
                name,
                Looker {
                    tag: name,
                    seen: seen.clone(),
                },
            )
            .with_wake(wake),
            seen,
        )
    }

    fn file_changed(e: &mut Engine, seq: u64, paths: &[&str], overflow: bool) {
        let c = FileChanged {
            seq,
            paths: paths.iter().map(|p| p.to_string()).collect(),
            overflow,
            ..Default::default()
        };
        e.submit(&format!("file/{seq}"), FILE_STREAM, c.kind())
            .unwrap();
    }

    #[test_id(t6g2ygf)]
    #[test]
    fn a_task_with_files_and_no_period_runs_no_tick_because_time_passed() {
        for (period, want_idle) in [(None, true), (Some(30_000), false)] {
            let (clock, changes) = quiet();
            let (reg, seen) = watching("a", &["d"], period, 0, Delivery::AtOnce);
            let mut e = started(vec![reg], &clock, &changes);
            for _ in 0..60 {
                clock.advance(60_000);
                e.run_until_idle().unwrap();
            }
            let ticks = seen.lock().unwrap().len();
            assert_eq!(
                ticks == 1,
                want_idle,
                "period {period:?} ran {ticks} ticks in an hour"
            );
        }
    }

    #[test_id(tjbworp)]
    #[test]
    fn an_engine_with_no_store_views_runs_a_row_on_its_declared_file_and_on_the_deadline_it_armed()
    {
        let clock = VirtualClock::new(0);
        let reg = Registration::new(
            "a",
            Poller {
                tag: "a",
                act: false,
                dues: vec![90_000],
            },
        )
        .with_wake(crate::event::Wake {
            files: vec!["d".into()],
            topics: vec!["a/b".into()],
            ..Default::default()
        });
        let mut e = Engine::open(MemJournal::new(), Arc::new(clock.clone()), vec![reg], 1)
            .unwrap()
            .without_store_views("socket refused");
        e.start("a", EventKind::new("a", ""));
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "a"), 1);
        clock.advance(89_999);
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "a"), 1, "the deadline is not yet reached");
        clock.advance(1);
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "a"), 2, "the deadline it armed ran it");
        file_changed(&mut e, 1, &["d/x"], false);
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "a"), 3, "its declared file ran it");
        let said = |id: &str, topic: &str, e: &mut Engine| {
            let change = TopicChanged {
                topic: topic.into(),
                payload: id.into(),
            };
            e.submit(id, TOPIC_STREAM, change.kind()).unwrap();
            e.run_until_idle().unwrap();
        };
        said("t1", "x/y", &mut e);
        assert_eq!(runs(&e, "a"), 3, "a topic it did not declare ran nothing");
        said("t2", "a/b", &mut e);
        assert_eq!(runs(&e, "a"), 4, "its declared topic ran it");
    }

    #[test_id(tl41mq3)]
    #[test]
    fn the_status_says_whether_store_views_are_installed_and_why_not() {
        let (clock, changes) = quiet();
        let with = started(vec![], &clock, &changes).status().store_views;
        assert_eq!(
            with,
            StoreViewsStatus {
                installed: true,
                error: None
            }
        );
        let without = Engine::open(MemJournal::new(), Arc::new(clock), vec![], 1)
            .unwrap()
            .without_store_views("socket refused")
            .status()
            .store_views;
        assert_eq!(
            without,
            StoreViewsStatus {
                installed: false,
                error: Some("socket refused".into())
            }
        );
    }

    #[test_id(t4y1wtm)]
    #[test]
    fn a_task_that_asks_for_keys_is_delivered_the_moved_keys_it_declares_and_one_that_does_not_is_delivered_none(
    ) {
        let (clock, changes) = quiet();
        let reading = |name: &'static str, keys: bool| {
            let seen = Seen::default();
            let wake = crate::event::Wake {
                reads: vec!["lifecycle/", "duties/"],
                keys,
                ..Default::default()
            };
            (
                Registration::new(
                    name,
                    Looker {
                        tag: name,
                        seen: seen.clone(),
                    },
                )
                .with_wake(wake),
                seen,
            )
        };
        let ((asking, asked), (plain, plained)) =
            (reading("asking", true), reading("plain", false));
        let mut e = started(vec![asking, plain], &clock, &changes);
        e.run_until_idle().unwrap();
        let change = StoreChanged {
            rev: 2,
            keys: vec![
                "lifecycle/sp-a".into(),
                "other/x".into(),
                "duties/du-1".into(),
                "lifecycle/sp-quiet".into(),
            ],
            unmoved: vec!["lifecycle/sp-quiet".into()],
            ..Default::default()
        };
        e.submit("c2", STORE_STREAM, change.kind()).unwrap();
        e.run_until_idle().unwrap();
        assert_eq!(
            asked.lock().unwrap().last().unwrap(),
            &["store:duties/du-1", "store:lifecycle/sp-a"],
            "the declared keys that moved, once each"
        );
        assert_eq!(
            plained.lock().unwrap().last().unwrap(),
            &Vec::<String>::new()
        );
        let reload = StoreChanged {
            rev: 3,
            reload: true,
            ..Default::default()
        };
        e.submit("c3", STORE_STREAM, reload.kind()).unwrap();
        e.run_until_idle().unwrap();
        assert_eq!(
            asked.lock().unwrap().last().unwrap(),
            &[STORE_KEYS_OVERFLOW],
            "a reload says any key may have moved"
        );
    }

    #[test_id(t9o2n9x)]
    #[test]
    fn a_file_change_wakes_exactly_the_tasks_declaring_the_path_or_its_directory_once_per_turn() {
        let (clock, changes) = quiet();
        let ((a, _), (b, _), (c, _)) = (
            watching("a", &["d"], None, 0, Delivery::AtOnce),
            watching("b", &["d/x"], None, 0, Delivery::AtOnce),
            watching("c", &["e"], None, 0, Delivery::AtOnce),
        );
        let mut e = started(vec![a, b, c], &clock, &changes);
        file_changed(&mut e, 1, &["d/x"], false);
        file_changed(&mut e, 2, &["d/y"], false);
        e.run_until_idle().unwrap();
        assert_eq!(
            (
                wake_runs(&e, "a", "signal"),
                wake_runs(&e, "b", "signal"),
                wake_runs(&e, "c", "signal")
            ),
            (1, 1, 0),
            "a heard two changes in one run; b only the one it declared"
        );
        file_changed(&mut e, 3, &["z/q", "d/sub/deep"], false);
        e.run_until_idle().unwrap();
        assert_eq!(
            (runs(&e, "a"), runs(&e, "b"), runs(&e, "c")),
            (2, 2, 1),
            "an undeclared path, or one deeper than a declared directory, wakes none"
        );
    }

    fn forge_watching(name: &'static str, kinds: &[ForgeKind]) -> Registration {
        let (reg, _) = watching(name, &[], None, 0, Delivery::AtOnce);
        let wake = crate::event::Wake {
            forge: kinds.to_vec(),
            ..reg.wake.clone().unwrap()
        };
        reg.with_wake(wake)
    }

    #[test_id(t3wx4kv)]
    #[test]
    fn a_run_that_takes_a_delivery_is_the_deliverys_however_it_was_already_armed() {
        let (clock, changes) = quiet();
        let reg = woken("a", &["a/"], false, 0, &[], false);
        let wake = crate::event::Wake {
            forge: vec![ForgeKind::Issue],
            ..reg.wake.clone().unwrap()
        };
        let (mut e, sink) = booted(vec![reg.with_wake(wake)], &clock, &changes);
        changed(&mut e, "c1", &["a/x"], false);
        forge_changed(&mut e, "d1", "acme/widgets", ForgeKind::Issue, Some(1));
        e.run_until_idle().unwrap();
        let causes: Vec<_> = sink
            .records()
            .iter()
            .filter(|r| r.get("unit") == Some(&RUN_UNIT.into()))
            .map(|r| r.get("cause").cloned())
            .collect();
        assert_eq!(causes[1..], [Some("forge".into())]);
    }

    fn forge_changed(
        e: &mut Engine,
        id: &str,
        repository: &str,
        kind: ForgeKind,
        number: Option<u64>,
    ) {
        e.submit(
            &ForgeChanged::submit_id(id),
            FORGE_STREAM,
            ForgeChanged {
                repository: repository.into(),
                kind,
                number,
                action: None,
                made_ms: None,
            }
            .kind(),
        )
        .unwrap();
    }

    #[test_id(t0y2a9e)]
    #[test]
    fn a_forge_change_wakes_once_exactly_the_rows_declaring_its_kind_for_a_repository_the_engine_was_told_of(
    ) {
        let (clock, changes) = quiet();
        let mut e = started(
            vec![
                forge_watching("pr", &[ForgeKind::PullRequest]),
                forge_watching("issue", &[ForgeKind::Issue]),
                forge_watching("none", &[]),
            ],
            &clock,
            &changes,
        )
        .with_forge_repos(["acme/widgets".to_string()].into());
        forge_changed(
            &mut e,
            "d1",
            "acme/widgets",
            ForgeKind::PullRequest,
            Some(3),
        );
        e.run_until_idle().unwrap();
        assert_eq!(
            (
                wake_runs(&e, "pr", "signal"),
                wake_runs(&e, "issue", "signal"),
                wake_runs(&e, "none", "signal")
            ),
            (1, 0, 0),
            "only the row declaring the pull-request kind is woken"
        );
        forge_changed(
            &mut e,
            "d2",
            "acme/elsewhere",
            ForgeKind::PullRequest,
            Some(4),
        );
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "pr"), 2, "its first run was the boot tick, its second the wake; an unregistered repository wakes nothing more");
        forge_changed(&mut e, "d3", "acme/widgets", ForgeKind::Check, None);
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "pr"), 2, "a kind no row declares wakes nothing");
    }

    #[test_id(tc1wcud)]
    #[test]
    fn a_store_reload_before_the_tick_keeps_the_forge_delivery_still_waiting() {
        let (clock, changes) = quiet();
        let seen = Seen::default();
        let wake = crate::event::Wake {
            reads: vec!["lifecycle/"],
            forge: vec![ForgeKind::PullRequest],
            keys: true,
            min_gap_ms: 30_000,
            ..Default::default()
        };
        let mut e = started(
            vec![Registration::new(
                "a",
                Looker {
                    tag: "a",
                    seen: seen.clone(),
                },
            )
            .with_wake(wake)],
            &clock,
            &changes,
        )
        .with_forge_repos(["acme/widgets".to_string()].into());
        forge_changed(
            &mut e,
            "d1",
            "acme/widgets",
            ForgeKind::PullRequest,
            Some(3),
        );
        let reload = StoreChanged {
            rev: 2,
            reload: true,
            ..Default::default()
        };
        e.submit("c1", STORE_STREAM, reload.kind()).unwrap();
        e.run_until_idle().unwrap();
        clock.advance(30_000);
        e.run_until_idle().unwrap();
        let last = seen.lock().unwrap().last().cloned().unwrap();
        assert!(
            last.contains(&format!("{FORGE_KIND_PREFIX}pull_request:acme/widgets"))
                && last.contains(&STORE_KEYS_OVERFLOW.to_string()),
            "{last:?}"
        );
    }

    struct Acting(&'static str);

    impl Handler for Acting {
        fn interests(&self) -> &[EventKindTag] {
            std::slice::from_ref(&self.0)
        }
        fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
            vec![
                Command::Probe(EffectSpec::probe("look", "", 1_000)),
                Command::Effect(EffectSpec::keyed("write", format!("w{}", ev.at), "", 1_000)),
            ]
        }
    }

    fn acts_of(sink: &crate::wide::MemSink) -> Vec<(String, String, i64)> {
        sink.records()
            .iter()
            .filter(|r| r.get("unit") == Some(&FORGE_ACT_UNIT.into()))
            .map(|r| {
                let text = |k: &str| match r.get(k) {
                    Some(Value::Str(s)) => s.clone(),
                    other => panic!("{k}: {other:?}"),
                };
                let ms = match r.get("forge.delivery_to_act_ms") {
                    Some(Value::Int(i)) => *i,
                    other => panic!("{other:?}"),
                };
                (text("task"), text("forge.kind"), ms)
            })
            .collect()
    }

    struct ForgeLooker(&'static str);

    impl Handler for ForgeLooker {
        fn interests(&self) -> &[EventKindTag] {
            std::slice::from_ref(&self.0)
        }
        fn handle(&self, _: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
            vec![Command::Probe(EffectSpec::probe("look", "", 60_000))]
        }
    }

    #[test_id(tj4n6xe)]
    #[test]
    fn a_forge_delivery_while_the_look_is_unanswered_brings_one_more_run_after_it_ends_with_no_other_wake(
    ) {
        let (clock, changes) = quiet();
        let sink = crate::wide::MemSink::new();
        let wake = crate::event::Wake {
            forge: vec![ForgeKind::Check],
            min_gap_ms: 120_000,
            ..Default::default()
        };
        let regs = vec![Registration::new("q", ForgeLooker("q")).with_wake(wake)];
        let mut e = Engine::open(MemJournal::new(), Arc::new(clock.clone()), regs, 1)
            .unwrap()
            .with_sweep(3_600_000, changes)
            .with_sink(sink.clone())
            .with_forge_repos(["acme/widgets".to_string()].into());
        e.start("q", EventKind::new("q", ""));
        e.run_until_idle().unwrap();
        clock.advance(5_000);
        forge_changed(&mut e, "d1", "acme/widgets", ForgeKind::Check, Some(7));
        e.run_until_idle().unwrap();
        let causes = || -> Vec<Value> {
            sink.records()
                .iter()
                .filter(|r| r.get("unit") == Some(&RUN_UNIT.into()))
                .map(|r| r["cause"].clone())
                .collect()
        };
        assert_eq!(
            causes(),
            vec!["boot".into()],
            "the delivery began no run while the look was in flight"
        );
        let look = e
            .pending_effects()
            .into_iter()
            .find(|p| p.spec.name == "look")
            .expect("the look is unanswered")
            .key;
        assert!(e
            .complete(&look, Outcome::Succeeded(String::new()))
            .unwrap());
        e.run_until_idle().unwrap();
        assert_eq!(
            causes(),
            vec!["boot".into(), "forge".into()],
            "the answer to the look let the delivery's run begin"
        );
    }

    #[test_id(tanmygi)]
    #[test]
    fn under_virtual_time_a_forge_delivery_and_the_woken_tasks_first_act_for_it_write_one_delivery_to_act_record(
    ) {
        let (clock, changes) = quiet();
        let sink = crate::wide::MemSink::new();
        let row = |task: &'static str, kind| {
            Registration::new(task, Acting(task)).with_wake(crate::event::Wake {
                forge: vec![kind],
                delivery: Delivery::Batch { window_ms: 4_000 },
                ..Default::default()
            })
        };
        let regs = vec![
            row("intake.gh", ForgeKind::Issue),
            row("queue.step", ForgeKind::Check),
        ];
        let mut e = Engine::open(MemJournal::new(), Arc::new(clock.clone()), regs, 1)
            .unwrap()
            .with_sweep(3_600_000, changes.clone())
            .with_sink(sink.clone())
            .with_forge_repos(["acme/widgets".to_string()].into());
        for task in ["intake.gh", "queue.step"] {
            e.start(task, EventKind::new(task, ""));
        }
        e.run_until_idle().unwrap();
        assert_eq!(acts_of(&sink), [], "the boot ticks acted for no delivery");
        forge_changed(&mut e, "d1", "acme/widgets", ForgeKind::Issue, Some(1));
        forge_changed(&mut e, "d2", "acme/widgets", ForgeKind::Issue, Some(2));
        e.run_until_idle().unwrap();
        clock.advance(1_000);
        forge_changed(&mut e, "d3", "acme/widgets", ForgeKind::Check, Some(7));
        e.run_until_idle().unwrap();
        assert_eq!(acts_of(&sink), [], "the runs are armed, not yet begun");
        clock.advance(3_000);
        e.run_until_idle().unwrap();
        assert_eq!(
            acts_of(&sink),
            [("intake.gh".to_string(), "issue".to_string(), 4_000)],
            "one sample for the first issue delivery, none for the check that is not yet due"
        );
        clock.advance(1_000);
        e.run_until_idle().unwrap();
        assert_eq!(
            acts_of(&sink)[1..],
            [("queue.step".to_string(), "check".to_string(), 4_000)]
        );
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        assert_eq!(
            acts_of(&sink).len(),
            2,
            "a later run for no delivery adds none"
        );
    }

    /// Records what each run is delivered; a run with a delivery looks, and acts too when asked.
    struct Owing {
        seen: Seen,
        boot_effect: bool,
        act: bool,
        /// Asks a second look on the first answer to one.
        again: std::sync::atomic::AtomicBool,
        deaf: bool,
    }

    impl Handler for Owing {
        fn interests(&self) -> &[EventKindTag] {
            if self.deaf {
                &["s"]
            } else {
                &["s", EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
            }
        }
        fn handle(&self, ctx: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
            if ev.kind.tag != "s" {
                let again = ev.kind.tag == EFFECT_SUCCEEDED
                    && self.again.swap(false, std::sync::atomic::Ordering::SeqCst);
                return again
                    .then(|| Command::Probe(EffectSpec::probe("look2", "", 600_000)))
                    .into_iter()
                    .collect();
            }
            self.seen.lock().unwrap().push(ctx.delivered().to_vec());
            let write = || Command::Effect(EffectSpec::keyed("write", "w", "", 600_000));
            if ctx.delivered().is_empty() {
                return self.boot_effect.then(write).into_iter().collect();
            }
            let look = Command::Probe(EffectSpec::probe("look", "", 600_000));
            std::iter::once(look).chain(self.act.then(write)).collect()
        }
    }

    #[derive(Clone)]
    struct Owed {
        journal: Arc<MemJournal>,
        clock: VirtualClock,
        window_ms: u64,
        boot_effect: bool,
        act: bool,
        again: bool,
        deaf: bool,
    }

    struct Life {
        e: Engine,
        sink: Arc<crate::wide::MemSink>,
        seen: Seen,
    }

    impl Life {
        fn causes(&self) -> Vec<Value> {
            self.sink
                .records()
                .iter()
                .filter(|r| r.get("unit") == Some(&RUN_UNIT.into()))
                .map(|r| r["cause"].clone())
                .collect()
        }

        fn deliver(&mut self, id: &str) {
            forge_changed(&mut self.e, id, "acme/widgets", ForgeKind::Issue, Some(1));
            self.e.run_until_idle().unwrap();
        }

        fn answer(&mut self) {
            answer_look(&mut self.e);
            self.e.run_until_idle().unwrap();
        }

        fn carried_once(&self) {
            assert_eq!(self.causes(), vec![Value::from("forge")]);
            assert_eq!(
                *self.seen.lock().unwrap(),
                vec![vec![forge_delivery(ForgeKind::Issue, "acme/widgets")]]
            );
        }
    }

    impl Owed {
        fn new() -> Self {
            Owed {
                journal: MemJournal::new(),
                clock: quiet().0,
                window_ms: 0,
                boot_effect: false,
                act: false,
                again: false,
                deaf: false,
            }
        }

        fn engine(&self, changes: Arc<crate::changes::ScriptedChanges>) -> Life {
            self.engine_on(self.journal.clone(), changes)
        }

        fn engine_on(
            &self,
            journal: Arc<dyn Journal>,
            changes: Arc<crate::changes::ScriptedChanges>,
        ) -> Life {
            let (sink, seen) = (crate::wide::MemSink::new(), Seen::default());
            let wake = crate::event::Wake {
                forge: vec![ForgeKind::Issue],
                delivery: if self.window_ms == 0 {
                    Delivery::AtOnce
                } else {
                    Delivery::Batch {
                        window_ms: self.window_ms,
                    }
                },
                keys: true,
                min_gap_ms: 3_600_000,
                ..Default::default()
            };
            let handler = Owing {
                seen: seen.clone(),
                boot_effect: self.boot_effect,
                act: self.act,
                again: self.again.into(),
                deaf: self.deaf,
            };
            let regs = vec![Registration::new("s", handler).with_wake(wake)];
            let e = Engine::open(journal, Arc::new(self.clock.clone()), regs, 1)
                .unwrap()
                .with_sweep(3_600_000, changes)
                .with_sink(sink.clone())
                .with_forge_repos(["acme/widgets".to_string()].into());
            Life { e, sink, seen }
        }

        fn first_life(&self) -> Life {
            let mut life = self.engine(quiet().1);
            life.e.start("s", EventKind::new("s", ""));
            life.e.run_until_idle().unwrap();
            life.seen.lock().unwrap().clear();
            life
        }

        fn restart_reading(&self, changes: Arc<crate::changes::ScriptedChanges>) -> Life {
            let mut life = self.engine(changes);
            life.e.declare("s", "s", EventKind::new("s", ""));
            life.e.run_until_idle().unwrap();
            life
        }

        fn restart(&self) -> Life {
            self.restart_reading(quiet().1)
        }
    }

    #[test_id(tcitvy0)]
    #[test]
    fn a_delivery_whose_look_is_unanswered_at_a_restart_is_carried_by_one_forge_run() {
        let owed = Owed::new();
        let mut life = owed.first_life();
        life.deliver("d1");
        drop(life);
        let mut life = owed.restart();
        life.carried_once();
        owed.clock.advance(3_600_000);
        life.e.run_until_idle().unwrap();
        life.carried_once();
    }

    #[test_id(tq8mz4c)]
    #[test]
    fn what_was_last_done_to_each_issue_is_carried_across_a_restart_its_delivery_was_not_decided_before(
    ) {
        let owed = Owed {
            window_ms: 4_000,
            ..Owed::new()
        };
        let mut life = owed.first_life();
        for (id, number, action) in [
            ("d1", 7, "opened"),
            ("d2", 8, "opened"),
            ("d3", 7, "closed"),
        ] {
            let change = ForgeChanged {
                repository: "acme/widgets".into(),
                kind: ForgeKind::Issue,
                number: Some(number),
                action: Some(action.into()),
                made_ms: None,
            };
            life.e
                .submit(&ForgeChanged::submit_id(id), FORGE_STREAM, change.kind())
                .unwrap();
            life.e.run_until_idle().unwrap();
        }
        drop(life);
        let life = owed.restart();
        let repository = forge_delivery(ForgeKind::Issue, "acme/widgets");
        assert_eq!(
            *life.seen.lock().unwrap(),
            vec![vec![
                repository.clone(),
                format!("{repository}#7:closed"),
                format!("{repository}#8:opened"),
            ]]
        );
    }

    #[test_id(tadkt9u)]
    #[test]
    fn a_delivery_still_waiting_for_its_window_is_carried_across_a_restart() {
        let owed = Owed {
            window_ms: 4_000,
            ..Owed::new()
        };
        let mut life = owed.first_life();
        life.deliver("d1");
        assert_eq!(life.causes(), vec![Value::from("boot")]);
        drop(life);
        owed.restart().carried_once();
    }

    #[test_id(tz6ud3h)]
    #[test]
    fn a_delivery_held_behind_the_tasks_own_effect_is_carried_across_a_restart() {
        let owed = Owed {
            boot_effect: true,
            ..Owed::new()
        };
        let mut life = owed.first_life();
        life.deliver("d1");
        assert_eq!(life.causes(), vec![Value::from("boot")]);
        drop(life);
        owed.restart().carried_once();
    }

    #[test_id(tdodxwf)]
    #[test]
    fn a_delivery_is_carried_though_the_stores_revision_cannot_be_read_at_the_restart() {
        let owed = Owed::new();
        let mut life = owed.first_life();
        life.deliver("d1");
        drop(life);
        owed.restart_reading(Default::default()).carried_once();
    }

    #[test_id(tk5hlbr)]
    #[test]
    fn a_delivery_is_still_carried_after_two_restarts_before_its_look_is_answered() {
        let owed = Owed::new();
        let mut life = owed.first_life();
        life.deliver("d1");
        drop(life);
        owed.restart().carried_once();
        owed.restart().carried_once();
    }

    #[test_id(t98izdp)]
    #[test]
    fn a_delivery_whose_look_was_answered_with_nothing_to_write_brings_no_run_after_a_restart() {
        let owed = Owed::new();
        let mut life = owed.first_life();
        life.deliver("d1");
        life.answer();
        drop(life);
        assert_eq!(owed.restart().causes(), Vec::<Value>::new());
    }

    #[test_id(tz3sf2z)]
    #[test]
    fn a_delivery_that_arrived_while_the_look_was_out_is_carried_after_the_first_was_answered() {
        let owed = Owed::new();
        let mut life = owed.first_life();
        life.deliver("d1");
        life.deliver("d2");
        life.e.run_until_idle().unwrap();
        let look = life.e.pending_effects().remove(0).key;
        life.e
            .complete(&look, Outcome::Succeeded(String::new()))
            .unwrap();
        // The answer's turn commits; the second delivery's run is not yet begun.
        life.e.pump().unwrap();
        drop(life);
        owed.restart().carried_once();
    }

    #[test_id(t2tra8l)]
    #[test]
    fn a_carried_delivery_that_has_been_answered_brings_no_run_after_a_further_restart() {
        let owed = Owed::new();
        let mut life = owed.first_life();
        life.deliver("d1");
        drop(life);
        let mut life = owed.restart();
        life.carried_once();
        life.answer();
        drop(life);
        assert_eq!(owed.restart().causes(), Vec::<Value>::new());
    }

    #[test_id(ty1xi2e)]
    #[test]
    fn a_carried_deliverys_act_record_counts_from_its_first_journaling() {
        let owed = Owed {
            window_ms: 4_000,
            act: true,
            ..Owed::new()
        };
        let mut life = owed.first_life();
        life.deliver("d1");
        drop(life);
        owed.clock.advance(10_000);
        let life = owed.restart();
        assert_eq!(
            acts_of(&life.sink),
            [("s".to_string(), "issue".to_string(), 10_000)]
        );
    }

    #[test_id(tk5z5o7)]
    #[test]
    fn a_look_asked_from_an_earlier_answer_keeps_the_delivery_owed() {
        let owed = Owed {
            again: true,
            ..Owed::new()
        };
        let mut life = owed.first_life();
        life.deliver("d1");
        life.answer();
        drop(life);
        owed.restart().carried_once();
    }

    fn brings_no_run_after_the_look_ends(deaf: bool, outcome: Outcome) {
        let owed = Owed {
            deaf,
            ..Owed::new()
        };
        let mut life = owed.first_life();
        life.deliver("d1");
        let look = life.e.pending_effects().remove(0).key;
        life.e.complete(&look, outcome).unwrap();
        life.e.run_until_idle().unwrap();
        drop(life);
        assert_eq!(owed.restart().causes(), Vec::<Value>::new());
    }

    #[test_id(t5wv8cd)]
    #[test]
    fn a_failed_or_timed_out_look_is_an_answer_whether_or_not_the_task_hears_it() {
        for deaf in [false, true] {
            brings_no_run_after_the_look_ends(deaf, Outcome::Failed("no".into()));
            brings_no_run_after_the_look_ends(deaf, Outcome::TimedOut);
        }
    }

    #[test_id(tj2gkw6)]
    #[test]
    fn a_journaled_effect_still_in_flight_keeps_no_delivery_owed() {
        let owed = Owed {
            act: true,
            ..Owed::new()
        };
        let mut life = owed.first_life();
        life.deliver("d1");
        life.answer();
        assert!(life
            .e
            .pending_effects()
            .iter()
            .any(|p| p.spec.name == "write"));
        drop(life);
        assert_eq!(owed.restart().causes(), Vec::<Value>::new());
    }

    #[test_id(tr3trww)]
    #[test]
    fn a_look_answered_on_a_quarantined_stream_does_not_hold_back_a_later_runs_settling() {
        let owed = Owed::new();
        let rows = Rows::standing(&["elsewhere"]);
        let mut life = owed.engine_on(rows.clone(), quiet().1);
        life.e.start("s", EventKind::new("s", ""));
        life.e.run_until_idle().unwrap();
        life.deliver("d1");
        rows.inner
            .poison(&Poison {
                stream: StreamKey("s".into()),
                event: EventId("x".into()),
                handler: "s".into(),
                message: "held".into(),
            })
            .unwrap();
        owed.clock.advance(POISON_RECHECK_MS);
        life.e.run_until_idle().unwrap();
        life.answer();
        rows.cleared
            .store(true, std::sync::atomic::Ordering::SeqCst);
        owed.clock.advance(POISON_RECHECK_MS);
        life.e.run_until_idle().unwrap();
        life.deliver("d2");
        life.answer();
        drop(life);
        let after = Owed {
            journal: rows.inner.clone(),
            ..owed.clone()
        };
        assert_eq!(owed_by(&after.journal, "s"), 0);
    }

    /// Panics on a run with a delivery, and hears nothing else.
    struct Broken;

    impl Handler for Broken {
        fn interests(&self) -> &[EventKindTag] {
            &["s"]
        }
        fn handle(&self, ctx: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
            assert!(ctx.delivered().is_empty(), "the delivery's run breaks");
            vec![]
        }
    }

    #[test_id(t8gxpsl)]
    #[test]
    fn another_tasks_run_does_not_clear_what_a_task_whose_run_broke_is_owed() {
        let (clock, changes) = quiet();
        let journal = MemJournal::new();
        let wake = |kind| crate::event::Wake {
            forge: vec![kind],
            keys: true,
            ..Default::default()
        };
        let other = Owing {
            seen: Seen::default(),
            boot_effect: false,
            act: false,
            again: false.into(),
            deaf: false,
        };
        let regs = vec![
            Registration::new("s", Broken).with_wake(wake(ForgeKind::Issue)),
            Registration::new("t", ForgeLooker("t")).with_wake(wake(ForgeKind::PullRequest)),
            Registration::new("u", other).with_wake(wake(ForgeKind::Check)),
        ];
        let mut e = Engine::open(journal.clone(), Arc::new(clock), regs, 1)
            .unwrap()
            .with_sweep(3_600_000, changes);
        e.start("s", EventKind::new("s", ""));
        e.start("t", EventKind::new("t", ""));
        settle(&mut e);
        forge_changed(&mut e, "d1", "acme/widgets", ForgeKind::Issue, Some(1));
        e.run_until_idle().unwrap();
        forge_changed(
            &mut e,
            "d2",
            "acme/widgets",
            ForgeKind::PullRequest,
            Some(2),
        );
        settle(&mut e);
        assert_eq!(owed_by(&journal, "s"), 1);
        assert_eq!(owed_by(&journal, "t"), 0);
    }

    fn owed_by(journal: &MemJournal, task: &str) -> usize {
        let key = (
            SCHEDULER_TASK.to_string(),
            format!("{WAKE_KEY_PREFIX}{task}"),
        );
        let row = journal.state_row(&key).expect("the task has a wake row");
        serde_json::from_str::<WakeRow>(&row.value)
            .unwrap()
            .owed
            .len()
    }

    /// Answers every effect in flight, so no task is held back by one.
    fn settle(e: &mut Engine) {
        e.run_until_idle().unwrap();
        for p in e.pending_effects() {
            e.complete(&p.key, Outcome::Succeeded(String::new()))
                .unwrap();
        }
        e.run_until_idle().unwrap();
    }

    /// Every `forge.act` record's `forge.*_ms` fields by name, in the order written.
    fn act_parts(sink: &crate::wide::MemSink) -> Vec<BTreeMap<String, i64>> {
        sink.records()
            .iter()
            .filter(|r| r.get("unit") == Some(&FORGE_ACT_UNIT.into()))
            .map(|r| {
                r.iter()
                    .filter_map(|(k, v)| match (k.strip_prefix("forge."), v) {
                        (Some(name), Value::Int(i)) => Some((name.to_string(), *i)),
                        _ => None,
                    })
                    .collect()
            })
            .collect()
    }

    fn after_journal(parts: &BTreeMap<String, i64>) -> BTreeMap<&str, i64> {
        ["dispatch", "in_flight", "window", "late_start", "run"]
            .into_iter()
            .map(|p| (p, parts[&format!("{p}_ms")]))
            .collect()
    }

    fn made_at(e: &mut Engine, id: &str, made_ms: Option<u64>) {
        e.submit(
            &ForgeChanged::submit_id(id),
            FORGE_STREAM,
            ForgeChanged {
                repository: "acme/widgets".into(),
                kind: ForgeKind::Issue,
                number: Some(1),
                action: None,
                made_ms,
            }
            .kind(),
        )
        .unwrap();
    }

    /// A task that looks on its first run and acts on the ones after, or looks before every act.
    struct Staged {
        looks_every_run: bool,
        runs: std::sync::atomic::AtomicUsize,
        looking: std::sync::atomic::AtomicBool,
    }

    impl Handler for Staged {
        fn interests(&self) -> &[EventKindTag] {
            &["s", EFFECT_SUCCEEDED]
        }
        fn handle(&self, ctx: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
            let look = Command::Probe(EffectSpec::probe(format!("look{}", ctx.now()), "", 600_000));
            let act = Command::Effect(EffectSpec::keyed(
                "write",
                format!("w{}", ctx.now()),
                "",
                1_000,
            ));
            if ev.kind.tag == EFFECT_SUCCEEDED {
                return if self
                    .looking
                    .swap(false, std::sync::atomic::Ordering::SeqCst)
                {
                    vec![act]
                } else {
                    vec![]
                };
            }
            let run = self.runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            match (run, self.looks_every_run) {
                (0, _) => vec![look],
                (_, false) => vec![act],
                (_, true) => {
                    self.looking
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    vec![look]
                }
            }
        }
    }

    fn staged_engine(
        clock: &VirtualClock,
        changes: Arc<crate::changes::ScriptedChanges>,
        sink: &Arc<crate::wide::MemSink>,
        window_ms: u64,
        looks_every_run: bool,
    ) -> Engine {
        let wake = crate::event::Wake {
            forge: vec![ForgeKind::Issue],
            delivery: Delivery::Batch { window_ms },
            ..Default::default()
        };
        let staged = Staged {
            looks_every_run,
            runs: Default::default(),
            looking: Default::default(),
        };
        let regs = vec![Registration::new("s", staged).with_wake(wake)];
        let mut e = Engine::open(MemJournal::new(), Arc::new(clock.clone()), regs, 1)
            .unwrap()
            .with_sweep(3_600_000, changes)
            .with_sink(sink.clone())
            .with_forge_repos(["acme/widgets".to_string()].into());
        e.start("s", EventKind::new("s", ""));
        e
    }

    fn answer_look(e: &mut Engine) {
        let look = e
            .pending_effects()
            .into_iter()
            .find(|p| p.spec.name.starts_with("look"))
            .expect("the look is unanswered")
            .key;
        assert!(e
            .complete(&look, Outcome::Succeeded(String::new()))
            .unwrap());
    }

    #[test_id(tevdviv)]
    #[test]
    fn a_run_the_engine_starts_after_its_wake_fell_due_says_how_late_it_started() {
        let (clock, changes) = quiet();
        let sink = crate::wide::MemSink::new();
        let mut e = staged_engine(&clock, changes, &sink, 4_000, false);
        settle(&mut e);
        made_at(&mut e, "d1", None);
        e.run_until_idle().unwrap();
        clock.advance(7_000);
        e.run_until_idle().unwrap();
        let acts = act_parts(&sink);
        assert_eq!(acts.len(), 1, "{acts:?}");
        assert_eq!(
            after_journal(&acts[0]),
            BTreeMap::from([
                ("dispatch", 0),
                ("in_flight", 0),
                ("window", 4_000),
                ("late_start", 3_000),
                ("run", 0)
            ])
        );
        assert_eq!(acts[0]["delivery_to_act_ms"], 7_000);
        assert!(!acts[0].contains_key("restart_ms"), "no made time");
    }

    #[test_id(terp0cz)]
    #[test]
    fn a_delivery_held_by_an_effect_in_flight_says_so_and_leaves_no_window_over() {
        let (clock, changes) = quiet();
        let sink = crate::wide::MemSink::new();
        let mut e = staged_engine(&clock, changes, &sink, 4_000, false);
        e.run_until_idle().unwrap();
        made_at(&mut e, "d1", Some(clock.now_ms()));
        e.run_until_idle().unwrap();
        clock.advance(12_000);
        answer_look(&mut e);
        e.run_until_idle().unwrap();
        let acts = act_parts(&sink);
        assert_eq!(acts.len(), 1, "{acts:?}");
        assert_eq!(
            after_journal(&acts[0]),
            BTreeMap::from([
                ("dispatch", 0),
                ("in_flight", 12_000),
                ("window", 0),
                ("late_start", 0),
                ("run", 0)
            ])
        );
        assert_eq!(acts[0]["delivery_to_act_ms"], 12_000);
        assert_eq!((acts[0]["restart_ms"], acts[0]["before_ms"]), (0, 0));
    }

    /// Every run asks for another 24 s on (and its next period, when it has one), and acts while told to.
    struct Gated {
        acts: Arc<std::sync::atomic::AtomicBool>,
        period_ms: Option<u64>,
    }

    impl Handler for Gated {
        fn interests(&self) -> &[EventKindTag] {
            &["s"]
        }
        fn handle(&self, ctx: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
            let mut cmds = vec![Command::Due {
                at: ctx.now() + 24_000,
            }];
            if let Some(period) = self.period_ms {
                cmds.push(Command::Timer {
                    at: ctx.now() + period,
                    kind: ev.kind.clone(),
                });
            }
            if self.acts.load(std::sync::atomic::Ordering::SeqCst) {
                let key = format!("w{}", ctx.now());
                cmds.push(Command::Effect(EffectSpec::keyed(
                    "write", key, "", 600_000,
                )));
            }
            cmds
        }
    }

    fn gated_engine(
        period_ms: Option<u64>,
    ) -> (
        Engine,
        VirtualClock,
        Arc<crate::wide::MemSink>,
        Arc<std::sync::atomic::AtomicBool>,
    ) {
        let (clock, changes) = quiet();
        let sink = crate::wide::MemSink::new();
        let acts = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let wake = crate::event::Wake {
            forge: vec![ForgeKind::Issue],
            period_ms,
            ..Default::default()
        };
        let gated = Gated {
            acts: acts.clone(),
            period_ms,
        };
        let regs = vec![Registration::new("s", gated).with_wake(wake)];
        let mut e = Engine::open(MemJournal::new(), Arc::new(clock.clone()), regs, 1)
            .unwrap()
            .with_sweep(3_600_000, changes)
            .with_sink(sink.clone())
            .with_forge_repos(["acme/widgets".to_string()].into());
        match period_ms {
            Some(_) => e.declare("s", "s", EventKind::new("s", "")),
            None => e.start("s", EventKind::new("s", "")),
        }
        (e, clock, sink, acts)
    }

    fn assert_one_record(sink: &crate::wide::MemSink, in_flight: i64, total: i64) {
        let acts = act_parts(sink);
        assert_eq!(acts.len(), 1, "{acts:?}");
        assert_eq!(acts[0]["window_ms"], 0, "{acts:?}");
        assert_eq!(acts[0]["in_flight_ms"], in_flight, "{acts:?}");
        assert_eq!(acts[0]["delivery_to_act_ms"], total, "{acts:?}");
        assert_eq!(after_journal(&acts[0]).values().sum::<i64>(), total);
    }

    #[test_id(ttlascx)]
    #[test]
    fn a_delivery_heard_after_a_run_was_queued_and_before_it_decides_is_that_runs() {
        let (mut e, clock, sink, _) = gated_engine(None);
        settle(&mut e);
        clock.advance(24_000);
        made_at(&mut e, "d1", None);
        settle(&mut e);
        let by_that_run = act_parts(&sink);
        clock.advance(24_000);
        settle(&mut e);
        assert_one_record(&sink, 0, 0);
        assert_eq!(by_that_run, act_parts(&sink), "written at that run's act");
    }

    #[test_id(tzzr5c3)]
    #[test]
    fn a_delivery_heard_as_the_tasks_period_timer_begins_a_run_is_that_runs() {
        let (mut e, clock, sink, _) = gated_engine(Some(100_000));
        clock.advance(100_000);
        made_at(&mut e, "d1", None);
        settle(&mut e);
        let by_that_run = act_parts(&sink);
        clock.advance(24_000);
        settle(&mut e);
        assert_one_record(&sink, 0, 0);
        assert_eq!(by_that_run, act_parts(&sink), "written at that run's act");
    }

    #[test_id(tqtoval)]
    #[test]
    fn a_delivery_taken_by_a_run_that_does_not_act_is_recorded_for_no_later_run() {
        let (mut e, clock, sink, acts) = gated_engine(None);
        settle(&mut e);
        acts.store(false, std::sync::atomic::Ordering::SeqCst);
        clock.advance(24_000);
        made_at(&mut e, "d1", None);
        settle(&mut e);
        acts.store(true, std::sync::atomic::Ordering::SeqCst);
        clock.advance(24_000);
        settle(&mut e);
        assert_eq!(act_parts(&sink), Vec::<BTreeMap<String, i64>>::new());
    }

    #[test_id(tty81gf)]
    #[test]
    fn a_delivery_another_run_takes_while_an_effect_is_in_flight_waited_in_flight() {
        let (mut e, clock, sink, _) = gated_engine(None);
        e.run_until_idle().unwrap();
        made_at(&mut e, "d1", None);
        e.run_until_idle().unwrap();
        clock.advance(24_000);
        e.run_until_idle().unwrap();
        assert_one_record(&sink, 24_000, 24_000);
    }

    #[test_id(tlm65mp)]
    #[test]
    fn a_run_that_looks_keeps_its_delivery_when_another_run_begins_before_the_answer() {
        let (clock, changes) = quiet();
        let sink = crate::wide::MemSink::new();
        let mut e = staged_engine(&clock, changes, &sink, 0, true);
        settle(&mut e);
        made_at(&mut e, "d1", None);
        e.run_until_idle().unwrap();
        clock.advance(5_000);
        e.wake("s");
        e.run_until_idle().unwrap();
        let first = e
            .pending_effects()
            .into_iter()
            .min_by_key(|p| p.requested_at)
            .expect("both looks are unanswered")
            .key;
        e.complete(&first, Outcome::Succeeded(String::new()))
            .unwrap();
        e.run_until_idle().unwrap();
        assert_one_record(&sink, 0, 5_000);
    }

    #[test_id(te4j29q)]
    #[test]
    fn an_event_dispatched_after_it_was_submitted_says_how_long_it_waited_for_dispatch() {
        let (clock, changes) = quiet();
        let sink = crate::wide::MemSink::new();
        let mut e = staged_engine(&clock, changes, &sink, 4_000, false);
        settle(&mut e);
        made_at(&mut e, "d1", None);
        clock.advance(2_000);
        e.run_until_idle().unwrap();
        clock.advance(4_000);
        e.run_until_idle().unwrap();
        let acts = act_parts(&sink);
        assert_eq!(acts.len(), 1, "{acts:?}");
        assert_eq!(acts[0]["dispatch_ms"], 2_000, "{acts:?}");
        assert_eq!(
            after_journal(&acts[0]).values().sum::<i64>(),
            acts[0]["delivery_to_act_ms"]
        );
    }

    #[test_id(t5wkgtt)]
    #[test]
    fn a_forge_change_journaled_before_it_was_stamped_still_parses_and_records_no_time_before_the_journal(
    ) {
        let old = r#"{"repository":"acme/widgets","kind":"issue","number":1}"#;
        assert_eq!(ForgeChanged::parse(old).map(|c| c.made_ms), Some(None));
        let (clock, changes) = quiet();
        let sink = crate::wide::MemSink::new();
        let mut e = staged_engine(&clock, changes, &sink, 4_000, false);
        settle(&mut e);
        e.submit(
            &ForgeChanged::submit_id("d1"),
            FORGE_STREAM,
            EventKind::new(FORGE_CHANGED, old),
        )
        .unwrap();
        e.run_until_idle().unwrap();
        clock.advance(4_000);
        e.run_until_idle().unwrap();
        let acts = act_parts(&sink);
        assert_eq!(acts.len(), 1, "{acts:?}");
        assert!(!acts[0].contains_key("restart_ms") && !acts[0].contains_key("before_ms"));
    }

    #[test_id(tqz2acr)]
    #[test]
    fn a_run_whose_look_is_answered_after_it_began_counts_the_wait_as_the_runs_own() {
        let (clock, changes) = quiet();
        let sink = crate::wide::MemSink::new();
        let mut e = staged_engine(&clock, changes, &sink, 4_000, true);
        settle(&mut e);
        made_at(&mut e, "d1", None);
        e.run_until_idle().unwrap();
        clock.advance(4_000);
        e.run_until_idle().unwrap();
        assert_eq!(act_parts(&sink), [], "the look is unanswered");
        clock.advance(5_000);
        answer_look(&mut e);
        e.run_until_idle().unwrap();
        let acts = act_parts(&sink);
        assert_eq!(acts.len(), 1, "{acts:?}");
        assert_eq!(acts[0]["run_ms"], 5_000, "{acts:?}");
        assert_eq!(acts[0]["window_ms"], 4_000);
        assert_eq!(
            after_journal(&acts[0]).values().sum::<i64>(),
            acts[0]["delivery_to_act_ms"]
        );
    }

    #[test_id(twbzbb1)]
    #[test]
    fn a_delivery_made_before_the_engine_started_counts_the_time_before_it_as_restart_and_keeps_the_wait_after_the_journal_as_its_total(
    ) {
        let (clock, changes) = quiet();
        clock.advance(100_000);
        let sink = crate::wide::MemSink::new();
        let mut e = staged_engine(&clock, changes, &sink, 2_000, false);
        settle(&mut e);
        clock.advance(5_000);
        made_at(&mut e, "d1", Some(70_000));
        e.run_until_idle().unwrap();
        clock.advance(2_000);
        e.run_until_idle().unwrap();
        let acts = act_parts(&sink);
        assert_eq!(acts.len(), 1, "{acts:?}");
        assert_eq!(acts[0]["delivery_to_act_ms"], 2_000);
        assert_eq!(acts[0]["restart_ms"], 30_000);
        assert_eq!(
            acts[0]["restart_ms"] + acts[0]["before_ms"],
            35_000,
            "made to journal"
        );
        assert_eq!(acts[0]["before_ms"], 5_000);
    }

    #[test_id(t441bgj)]
    #[test]
    fn a_topic_message_during_a_tasks_effect_runs_it_once_the_effect_ends_with_the_newest_value() {
        struct Observes(Arc<std::sync::Mutex<Vec<Vec<String>>>>);
        impl Handler for Observes {
            fn interests(&self) -> &[EventKindTag] {
                &["observer"]
            }
            fn handle(&self, ctx: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
                let mut seen = self.0.lock().unwrap();
                seen.push(
                    ctx.delivered()
                        .iter()
                        .filter_map(|d| TopicChanged::from_delivery(d))
                        .map(|c| c.payload)
                        .collect(),
                );
                vec![Command::Effect(EffectSpec::keyed(
                    "observe",
                    format!("observe:{}", seen.len()),
                    "",
                    600_000,
                ))]
            }
        }
        let (clock, changes) = quiet();
        let seen: Arc<std::sync::Mutex<Vec<Vec<String>>>> = Arc::default();
        let wake = crate::event::Wake {
            topics: vec!["a/+".into()],
            ..Default::default()
        };
        let mut e = started(
            vec![Registration::new("observer", Observes(seen.clone()))
                .with_mode(Mode::Act)
                .with_wake(wake)],
            &clock,
            &changes,
        );
        for (id, payload) in [("1", "old"), ("2", "new")] {
            e.submit(
                id,
                TOPIC_STREAM,
                TopicChanged {
                    topic: "a/b".into(),
                    payload: payload.into(),
                }
                .kind(),
            )
            .unwrap();
            e.run_until_idle().unwrap();
        }
        assert_eq!(
            seen.lock().unwrap().len(),
            1,
            "the boot tick's effect is still in flight"
        );
        let key = e.pending_effects().remove(0).key;
        e.complete(&key, Outcome::Succeeded(String::new())).unwrap();
        e.run_until_idle().unwrap();
        clock.advance(1);
        e.run_until_idle().unwrap();
        assert_eq!(seen.lock().unwrap()[1..], [vec!["new".to_string()]]);
    }

    #[test_id(tlbszmc)]
    #[test]
    fn a_file_a_task_ignores_under_a_declared_directory_wakes_it_no_more_but_a_file_it_declares_itself_still_does(
    ) {
        let (clock, changes) = quiet();
        let with_ignored = |reg: Registration| {
            let wake = crate::event::Wake {
                ignored: vec!["d/x".into()],
                ..reg.wake.clone().unwrap()
            };
            reg.with_wake(wake)
        };
        let (a, _) = watching("a", &["d"], None, 0, Delivery::AtOnce);
        let (b, _) = watching("b", &["d"], None, 0, Delivery::AtOnce);
        let (c, _) = watching("c", &["d/x"], None, 0, Delivery::AtOnce);
        let mut e = started(vec![with_ignored(a), b, with_ignored(c)], &clock, &changes);
        file_changed(&mut e, 1, &["d/x"], false);
        e.run_until_idle().unwrap();
        assert_eq!((wake_runs(&e, "a", "signal"), wake_runs(&e, "b", "signal"), wake_runs(&e, "c", "signal")), (0, 1, 1), "a directory's child it ignores wakes the others, and a file it declares itself still wakes it");
    }

    #[test_id(tw8k3pz)]
    #[test]
    fn a_file_rewritten_unchanged_wakes_no_task_and_one_taken_away_wakes_only_a_task_that_reads_more_than_arrivals(
    ) {
        let (clock, changes) = quiet();
        let (a, _) = watching("a", &["d"], None, 0, Delivery::AtOnce);
        let (b, _) = watching("b", &["d"], None, 0, Delivery::AtOnce);
        let b = {
            let wake = crate::event::Wake {
                arrivals: vec!["d".into()],
                ..b.wake.clone().unwrap()
            };
            b.with_wake(wake)
        };
        let mut e = started(vec![a, b], &clock, &changes);
        let c = FileChanged {
            seq: 1,
            paths: vec!["d/x".into()],
            unchanged: vec!["d/x".into()],
            ..Default::default()
        };
        e.submit("file/1", FILE_STREAM, c.kind()).unwrap();
        e.run_until_idle().unwrap();
        assert_eq!(
            (wake_runs(&e, "a", "signal"), wake_runs(&e, "b", "signal")),
            (0, 0),
            "a rewrite with the content it held wakes none"
        );
        let c = FileChanged {
            seq: 2,
            paths: vec!["d/y".into()],
            gone: vec!["d/y".into()],
            ..Default::default()
        };
        e.submit("file/2", FILE_STREAM, c.kind()).unwrap();
        e.run_until_idle().unwrap();
        assert_eq!((wake_runs(&e, "a", "signal"), wake_runs(&e, "b", "signal")), (1, 0), "a removal wakes the task that reads more than arrivals, not the one that declared arrivals");
        file_changed(&mut e, 3, &["d/z"], false);
        e.run_until_idle().unwrap();
        assert_eq!(
            (wake_runs(&e, "a", "signal"), wake_runs(&e, "b", "signal")),
            (2, 1),
            "an arrival wakes both"
        );
    }

    #[test_id(t1dof48)]
    #[test]
    fn a_file_change_among_a_thousand_ticking_tasks_wakes_the_one_declaring_it_without_a_pairwise_comparison(
    ) {
        let (clock, changes) = quiet();
        let names: Vec<&'static str> = (0..1_000)
            .map(|i| &*Box::leak(format!("t{i}").into_boxed_str()))
            .collect();
        let regs = names
            .iter()
            .map(|n| watching(n, &[&format!("dir/{n}")], None, 0, Delivery::AtOnce).0)
            .collect();
        let mut e = started(regs, &clock, &changes);
        let before = crate::event::declares_calls();
        file_changed(&mut e, 1, &["dir/t417/x"], false);
        e.run_until_idle().unwrap();
        let woke: Vec<String> = e
            .status()
            .tasks
            .into_iter()
            .filter(|t| t.runs_by_wake.get("signal") == Some(&1))
            .map(|t| t.name)
            .collect();
        assert_eq!(woke, ["t417"]);
        assert_eq!(crate::event::declares_calls(), before);
    }

    #[test_id(t0lqzlq)]
    #[test]
    fn a_units_end_on_its_topic_wakes_exactly_the_tasks_declaring_that_unit_and_a_unit_ran_wakes_none(
    ) {
        let (clock, changes) = quiet();
        let wake = |units: &[&str]| crate::event::Wake {
            units: units.iter().map(|u| u.to_string()).collect(),
            topics: units.iter().map(|u| spira_pub::units::filter(u)).collect(),
            ..Default::default()
        };
        let (a, b) = (
            Registration::new(
                "a",
                Looker {
                    tag: "a",
                    seen: Seen::default(),
                },
            )
            .with_wake(wake(&["x.service"])),
            Registration::new(
                "b",
                Looker {
                    tag: "b",
                    seen: Seen::default(),
                },
            )
            .with_wake(wake(&["y.service"])),
        );
        let mut e = started(vec![a, b], &clock, &changes);
        let ran = crate::units::UnitRan {
            handle: crate::units::UnitHandle::named("x.service"),
            exit: crate::units::Exit::Code(0),
            duration_ms: 1,
        };
        e.submit("u/0", "units", ran.event_kind()).unwrap();
        e.run_until_idle().unwrap();
        assert_eq!(
            (runs(&e, "a"), runs(&e, "b")),
            (1, 1),
            "the manager's report starts no declaring row: its end is on the topic"
        );
        let end = |name: &str| crate::units::scripted_end(name, "success");
        e.submit("u/1", TOPIC_STREAM, end("x.service")).unwrap();
        e.run_until_idle().unwrap();
        assert_eq!((runs(&e, "a"), runs(&e, "b")), (2, 1));
        e.submit("u/2", TOPIC_STREAM, end("z.service")).unwrap();
        e.run_until_idle().unwrap();
        assert_eq!(
            (runs(&e, "a"), runs(&e, "b")),
            (2, 1),
            "a unit no row declared wakes none"
        );
    }

    #[test_id(t9x02f6)]
    #[test]
    fn a_cleared_units_end_arms_no_task_not_even_one_declaring_every_unit() {
        let (clock, changes) = quiet();
        let wake = crate::event::Wake {
            units: vec!["*".into()],
            topics: vec![spira_pub::units::filter("*")],
            ..Default::default()
        };
        let reg = Registration::new(
            "a",
            Looker {
                tag: "a",
                seen: Seen::default(),
            },
        )
        .with_wake(wake);
        let mut e = started(vec![reg], &clock, &changes);
        let before = runs(&e, "a");
        let cleared = TopicChanged {
            topic: "unit/x.service/ran".into(),
            payload: String::new(),
        };
        e.submit("u/1", TOPIC_STREAM, cleared.kind()).unwrap();
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "a"), before);
    }

    #[test_id(tw78ig1)]
    #[test]
    fn a_task_that_handles_topic_messages_is_handed_only_those_on_a_topic_it_declares() {
        struct Hears(Arc<std::sync::Mutex<Vec<String>>>);
        impl Handler for Hears {
            fn interests(&self) -> &[EventKindTag] {
                &["listener", TOPIC_CHANGED]
            }
            fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
                if let Some(change) = TopicChanged::parse(&ev.kind.body) {
                    self.0.lock().unwrap().push(change.topic);
                }
                vec![]
            }
        }
        let (clock, changes) = quiet();
        let heard: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        let wake = crate::event::Wake {
            topics: vec!["a/+".into()],
            ..Default::default()
        };
        let mut e = started(
            vec![Registration::new("listener", Hears(heard.clone())).with_wake(wake)],
            &clock,
            &changes,
        );
        e.submit(
            "1",
            TOPIC_STREAM,
            crate::units::scripted_end("z.service", "success"),
        )
        .unwrap();
        let said = TopicChanged {
            topic: "a/b".into(),
            payload: String::new(),
        };
        e.submit("2", TOPIC_STREAM, said.kind()).unwrap();
        e.run_until_idle().unwrap();
        assert_eq!(*heard.lock().unwrap(), ["a/b"]);
    }

    #[test_id(trg92ua)]
    #[test]
    fn a_unit_ran_reaches_only_the_task_that_started_the_unit_or_owns_the_stream_it_landed_on() {
        struct Both([EventKindTag; 2]);
        impl Handler for Both {
            fn interests(&self) -> &[EventKindTag] {
                &self.0
            }
            fn handle(&self, _: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
                vec![]
            }
        }
        let (clock, changes) = quiet();
        let wake = |units: &[&str]| crate::event::Wake {
            units: units.iter().map(|u| u.to_string()).collect(),
            topics: units.iter().map(|u| spira_pub::units::filter(u)).collect(),
            ..Default::default()
        };
        let reg = |name: &'static str, units: &[&str]| {
            Registration::new(name, Both([name, crate::units::UNIT_RAN])).with_wake(wake(units))
        };
        let mut e = started(
            vec![
                reg("declares", &["x.service"]),
                reg("silent", &[]),
                reg("other", &["y.service"]),
            ],
            &clock,
            &changes,
        );
        let ran = |name: &str| {
            crate::units::UnitRan {
                handle: crate::units::UnitHandle::named(name),
                exit: crate::units::Exit::Code(0),
                duration_ms: 1,
            }
            .event_kind()
        };
        let before: Vec<u64> = ["declares", "silent", "other"]
            .iter()
            .map(|t| runs(&e, t))
            .collect();
        e.submit("u/1", "units", ran("x.service")).unwrap();
        e.run_until_idle().unwrap();
        let after: Vec<u64> = ["declares", "silent", "other"]
            .iter()
            .map(|t| runs(&e, t))
            .collect();
        assert_eq!(
            (
                after[0] - before[0],
                after[1] - before[1],
                after[2] - before[2]
            ),
            (0, 0, 0),
            "declaring a unit does not hand a row its unit.ran"
        );
        e.submit("u/2", "units", ran("z.service")).unwrap();
        e.run_until_idle().unwrap();
        let last: Vec<u64> = ["declares", "silent", "other"]
            .iter()
            .map(|t| runs(&e, t))
            .collect();
        assert_eq!(last, after, "another unit's unit.ran starts no run");
        let own = crate::units::UnitRan {
            handle: crate::units::UnitHandle::of("silent", "k").unwrap(),
            exit: crate::units::Exit::Code(0),
            duration_ms: 1,
        }
        .event_kind();
        e.submit("u/3", "units", own).unwrap();
        e.run_until_idle().unwrap();
        let started: Vec<u64> = ["declares", "silent", "other"]
            .iter()
            .map(|t| runs(&e, t))
            .collect();
        assert_eq!(
            (
                started[0] - last[0],
                started[1] - last[1],
                started[2] - last[2]
            ),
            (0, 1, 0),
            "the end of a unit a task started reaches that task alone"
        );
        e.submit("u/4", "silent", ran("z.service")).unwrap();
        e.run_until_idle().unwrap();
        let landed: Vec<u64> = ["declares", "silent", "other"]
            .iter()
            .map(|t| runs(&e, t))
            .collect();
        assert_eq!(
            (
                landed[0] - started[0],
                landed[1] - started[1],
                landed[2] - started[2]
            ),
            (0, 1, 0),
            "an end landed on a task's own stream reaches that task alone"
        );
    }

    #[test_id(ttb2c5q)]
    #[test]
    fn a_write_to_a_staging_name_in_a_declared_directory_starts_no_run_and_the_landing_rename_does()
    {
        let (clock, changes) = quiet();
        let (reg, _) = watching("a", &["d"], None, 0, Delivery::AtOnce);
        let mut e = started(vec![reg], &clock, &changes);
        file_changed(&mut e, 1, &["d/state.json.tmp", "d/cockpit.tmp9f3"], false);
        e.run_until_idle().unwrap();
        assert_eq!(wake_runs(&e, "a", "signal"), 0);
        file_changed(&mut e, 2, &["d/state.json"], false);
        e.run_until_idle().unwrap();
        assert_eq!(wake_runs(&e, "a", "signal"), 1);
        file_changed(&mut e, 3, &["d/page.tmpl"], false);
        e.run_until_idle().unwrap();
        assert_eq!(
            wake_runs(&e, "a", "signal"),
            2,
            "a name that merely contains .tmp is a file"
        );
    }

    #[test_id(tcrzy87)]
    #[test]
    fn a_file_change_waits_out_the_min_gap_like_a_store_change() {
        let (clock, changes) = quiet();
        let (reg, _) = watching("a", &["d"], None, 30_000, Delivery::AtOnce);
        let mut e = started(vec![reg], &clock, &changes);
        clock.advance(5_000);
        file_changed(&mut e, 1, &["d/x"], false);
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "a"), 1);
        clock.advance(25_000);
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "a"), 2);
    }

    #[test_id(twvr3w2)]
    #[test]
    fn an_overflowed_file_change_wakes_every_task_with_files_once_and_delivers_what_each_declared()
    {
        let (clock, changes) = quiet();
        let ((a, seen), (b, _), none) = (
            watching("a", &["d", "e"], None, 0, Delivery::AtOnce),
            watching("b", &["f"], None, 0, Delivery::AtOnce),
            watching("none", &[], None, 0, Delivery::AtOnce),
        );
        let mut e = started(vec![a, b, none.0], &clock, &changes);
        file_changed(&mut e, 1, &[], true);
        file_changed(&mut e, 2, &[], true);
        e.run_until_idle().unwrap();
        assert_eq!((runs(&e, "a"), runs(&e, "b"), runs(&e, "none")), (2, 2, 1));
        assert_eq!(seen.lock().unwrap().last().unwrap(), &["d", "e"]);
    }

    #[test_id(tkfd2jj)]
    #[test]
    fn a_due_from_a_task_with_no_prefixes_and_no_period_runs_it_then_and_not_before() {
        struct Dues;
        impl Handler for Dues {
            fn interests(&self) -> &[EventKindTag] {
                &["a"]
            }
            fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
                if ev.at == 0 {
                    vec![Command::Due { at: 45_000 }]
                } else {
                    vec![]
                }
            }
        }
        let (clock, changes) = quiet();
        let reg = Registration::new("a", Dues).with_wake(crate::event::Wake::default());
        let mut e = started(vec![reg], &clock, &changes);
        clock.advance(44_999);
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "a"), 1);
        clock.advance(1);
        e.run_until_idle().unwrap();
        assert_eq!((runs(&e, "a"), wake_runs(&e, "a", "timer")), (2, 1));
    }

    #[test_id(t1gyz7z)]
    #[test]
    fn a_due_armed_while_handling_another_stream_runs_the_task_then() {
        struct Dues;
        impl Handler for Dues {
            fn interests(&self) -> &[EventKindTag] {
                &["a", "elsewhere"]
            }
            fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
                if ev.kind.tag == "elsewhere" {
                    vec![Command::Due { at: 45_000 }]
                } else {
                    vec![]
                }
            }
        }
        let (clock, changes) = quiet();
        let mut e = started(
            vec![Registration::new("a", Dues).with_wake(crate::event::Wake::default())],
            &clock,
            &changes,
        );
        e.submit("x/1", "other-stream", EventKind::new("elsewhere", ""))
            .unwrap();
        e.run_until_idle().unwrap();
        clock.advance(44_999);
        e.run_until_idle().unwrap();
        assert_eq!(wake_runs(&e, "a", "timer"), 0);
        clock.advance(1);
        e.run_until_idle().unwrap();
        assert_eq!(wake_runs(&e, "a", "timer"), 1);
    }

    #[test_id(ta93so1)]
    #[test]
    fn a_task_that_reads_no_store_key_is_not_run_by_the_sweep_when_the_store_moves() {
        let (clock, changes) = quiet();
        let (reg, _) = watching("a", &["d"], None, 0, Delivery::AtOnce);
        let mut e = started(vec![reg], &clock, &changes);
        changes.set(2);
        clock.advance(120_000);
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "a"), 1);
    }

    /// Task "a" with `d` on demand and `w` at once, no period.
    fn on_demand_d() -> (Registration, Seen) {
        let (reg, seen) = watching("a", &["d", "w"], None, 0, Delivery::AtOnce);
        let wake = crate::event::Wake {
            by_cause: vec![(Cause::File("d".into()), Delivery::OnDemand)],
            ..reg.wake.clone().unwrap()
        };
        (reg.with_wake(wake), seen)
    }

    fn hundred_on_demand_over_an_hour(e: &mut Engine, clock: &VirtualClock) -> Vec<String> {
        let paths: Vec<String> = (0..100).map(|i| format!("d/f{i}")).collect();
        for (i, p) in paths.iter().enumerate() {
            file_changed(e, i as u64, &[p], false);
            e.run_until_idle().unwrap();
            clock.advance(36_000);
            e.run_until_idle().unwrap();
        }
        let mut want = paths;
        want.sort();
        want
    }

    #[test_id(t72xcm4)]
    #[test]
    fn n_events_on_an_on_demand_cause_over_an_hour_run_the_task_zero_times_and_its_next_run_sees_all_n(
    ) {
        let (clock, changes) = quiet();
        let (reg, seen) = on_demand_d();
        let mut e = started(vec![reg], &clock, &changes);
        let mut want = hundred_on_demand_over_an_hour(&mut e, &clock);
        assert_eq!(runs(&e, "a"), 1, "only the boot run");
        file_changed(&mut e, 1000, &["w/x"], false);
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "a"), 2);
        want.push("w/x".into());
        want.sort();
        assert_eq!(seen.lock().unwrap().last().unwrap(), &want);
    }

    #[test_id(t7dot3e)]
    #[test]
    fn an_explicit_wake_carries_the_held_on_demand_paths_once() {
        let (clock, changes) = quiet();
        let (reg, seen) = on_demand_d();
        let mut e = started(vec![reg], &clock, &changes);
        let want = hundred_on_demand_over_an_hour(&mut e, &clock);
        e.wake("a");
        e.run_until_idle().unwrap();
        assert_eq!(seen.lock().unwrap().last().unwrap(), &want);
        e.wake("a");
        e.run_until_idle().unwrap();
        assert_eq!(
            (runs(&e, "a"), seen.lock().unwrap().last().unwrap().len()),
            (3, 0)
        );
    }

    #[test_id(t574p7j)]
    #[test]
    fn an_on_demand_store_prefix_is_never_swept_and_a_reload_does_not_arm_it() {
        let (clock, changes) = quiet();
        let reading =
            |name: &'static str, reads: Vec<&'static str>, by_cause: Vec<(Cause, Delivery)>| {
                Registration::new(
                    name,
                    Looker {
                        tag: name,
                        seen: Seen::default(),
                    },
                )
                .with_wake(crate::event::Wake {
                    reads,
                    by_cause,
                    ..Default::default()
                })
            };
        let held = vec![(Cause::Read("held/"), Delivery::OnDemand)];
        let mut e = started(
            vec![
                reading("a", vec!["held/", "live/"], held.clone()),
                reading("b", vec!["held/"], held),
            ],
            &clock,
            &changes,
        );
        for i in 0..60u64 {
            changes.set(2 + i);
            changed_at(&mut e, &format!("h{i}"), 2 + i, &["held/k"], false);
            e.run_until_idle().unwrap();
            if i == 30 {
                changed_at(&mut e, "reload", 2 + i, &[], true);
                e.run_until_idle().unwrap();
            }
            clock.advance(60_000);
            e.run_until_idle().unwrap();
        }
        assert_eq!(
            runs(&e, "b"),
            1,
            "an all-on-demand task is armed by neither a signal, a reload nor a sweep"
        );
        assert_eq!(
            runs(&e, "a"),
            2,
            "only the reload, which may have moved live/, ran the mixed task; the sweep did not"
        );
        changed_at(&mut e, "live", 100, &["live/k"], false);
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "a"), 3);
    }

    fn reading(
        name: &'static str,
        reads: Vec<&'static str>,
        by_cause: Vec<(Cause, Delivery)>,
    ) -> Registration {
        Registration::new(
            name,
            Looker {
                tag: name,
                seen: Seen::default(),
            },
        )
        .with_wake(crate::event::Wake {
            reads,
            by_cause,
            ..Default::default()
        })
    }

    #[test_id(tl6ujr6)]
    #[test]
    fn one_change_hitting_a_batch_and_an_at_once_cause_runs_at_the_earlier_and_never_for_on_demand_alone(
    ) {
        let (clock, changes) = quiet();
        let causes = vec![
            (Cause::Read("slow/"), Delivery::Batch { window_ms: 5_000 }),
            (Cause::Read("held/"), Delivery::OnDemand),
        ];
        let mut e = started(
            vec![reading("a", vec!["slow/", "fast/", "held/"], causes)],
            &clock,
            &changes,
        );
        changed_at(&mut e, "c1", 2, &["slow/x", "fast/y", "held/z"], false);
        e.run_until_idle().unwrap();
        assert_eq!(
            runs(&e, "a"),
            2,
            "the at-once cause is ready now, before the batch window"
        );
        changed_at(&mut e, "c2", 3, &["slow/x", "held/z"], false);
        e.run_until_idle().unwrap();
        clock.advance(4_999);
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "a"), 2, "the batch cause waits out its window");
        clock.advance(1);
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "a"), 3);
    }

    #[test_id(tvghfr7)]
    #[test]
    fn the_sweep_still_runs_a_mixed_task_when_an_at_once_read_may_have_lost_its_notification() {
        for (heard, ran) in [
            (vec![], true),
            (vec!["other/k"], false),
            (vec!["held/k"], false),
            (vec!["held/k", "other/k"], false),
        ] {
            let (clock, changes) = quiet();
            let held = vec![(Cause::Read("held/"), Delivery::OnDemand)];
            let mut e = started(
                vec![reading("a", vec!["held/", "live/"], held)],
                &clock,
                &changes,
            );
            changes.set(2);
            if !heard.is_empty() {
                changed_at(&mut e, "c", 2, &heard, false);
                e.run_until_idle().unwrap();
            }
            let before = runs(&e, "a");
            clock.advance(60_000);
            e.run_until_idle().unwrap();
            assert_eq!(runs(&e, "a") > before, ran, "heard {heard:?}");
        }
    }

    #[test_id(tkjqrx3)]
    #[test]
    fn a_revision_the_store_source_never_announced_is_swept_and_one_it_announced_is_not() {
        let (clock, changes) = quiet();
        let mut e = started(
            vec![
                woken("a", &["a/"], false, 0, &[], false),
                woken("b", &["b/"], false, 0, &[], false),
            ],
            &clock,
            &changes,
        );
        changes.set(2);
        changed_at(&mut e, "c2", 2, &["b/x"], false);
        e.run_until_idle().unwrap();
        let before = (runs(&e, "a"), runs(&e, "b"));
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        assert_eq!(
            (runs(&e, "a"), runs(&e, "b")),
            before,
            "rev 2 was announced with its keys: no row is swept for it"
        );
        changes.set(3);
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        assert_eq!(
            (runs(&e, "a"), runs(&e, "b")),
            (before.0 + 1, before.1 + 1),
            "rev 3 was never announced: each row that reads the store is swept once"
        );
    }

    #[test_id(t6h67iv)]
    #[test]
    fn a_lost_revision_is_swept_though_a_later_one_was_announced_for_other_rows() {
        let (clock, changes) = quiet();
        let mut e = started(
            vec![
                woken("a", &["a/"], false, 0, &[], false),
                woken("b", &["b/"], false, 0, &[], false),
            ],
            &clock,
            &changes,
        );
        let boot = (wake_runs(&e, "a", "sweep"), wake_runs(&e, "b", "sweep"));
        changes.set(2);
        changes.set(3);
        changed_after(&mut e, "c3", 3, Some(2), &["b/x"], false);
        e.run_until_idle().unwrap();
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        assert_eq!(
            (
                wake_runs(&e, "a", "sweep") - boot.0,
                wake_runs(&e, "b", "sweep") - boot.1,
                wake_runs(&e, "b", "signal")
            ),
            (1, 0, 1)
        );
    }

    #[test_id(t6m83sr)]
    #[test]
    fn a_lost_revision_sweeps_a_row_waiting_on_a_deadline_and_takes_the_deadline() {
        let (clock, changes) = quiet();
        let mut e = started(
            vec![woken("a", &["a/"], false, 0, &[3_600_000], false)],
            &clock,
            &changes,
        );
        let boot = (wake_runs(&e, "a", "sweep"), wake_runs(&e, "a", "timer"));
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        assert_eq!(wake_runs(&e, "a", "sweep"), boot.0, "nothing unheard");
        changes.set(2);
        changes.set(3);
        changed_after(&mut e, "c3", 3, Some(2), &["b/x"], false);
        e.run_until_idle().unwrap();
        for _ in 0..2 {
            clock.advance(60_000);
            e.run_until_idle().unwrap();
        }
        assert_eq!(wake_runs(&e, "a", "sweep"), boot.0 + 1);
        clock.advance(3_600_000);
        e.run_until_idle().unwrap();
        assert_eq!(
            wake_runs(&e, "a", "timer"),
            boot.1,
            "the woken run took the deadline"
        );
    }

    #[test_id(tfdjnuw)]
    #[test]
    fn a_revision_never_announced_sweeps_a_row_waiting_on_a_deadline_once() {
        let (clock, changes) = quiet();
        let mut e = started(
            vec![woken("a", &["a/"], false, 0, &[3_600_000], false)],
            &clock,
            &changes,
        );
        let boot = wake_runs(&e, "a", "sweep");
        changes.set(2);
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        assert_eq!(wake_runs(&e, "a", "sweep"), boot + 1);
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        assert_eq!(wake_runs(&e, "a", "sweep"), boot + 1);
    }

    #[test_id(tgsebew)]
    #[test]
    fn revisions_the_store_skipped_between_announcements_are_not_swept() {
        let (clock, changes) = quiet();
        let mut e = started(
            vec![
                woken("a", &["a/"], false, 0, &[], false),
                woken("b", &["b/"], false, 0, &[], false),
            ],
            &clock,
            &changes,
        );
        let boot = (wake_runs(&e, "a", "sweep"), wake_runs(&e, "b", "sweep"));
        changes.set(2);
        changed_after(&mut e, "c2", 2, None, &["b/x"], false);
        e.run_until_idle().unwrap();
        changes.set(7);
        changed_after(&mut e, "c7", 7, Some(2), &["b/y"], false);
        e.run_until_idle().unwrap();
        for _ in 0..2 {
            clock.advance(60_000);
            e.run_until_idle().unwrap();
        }
        assert_eq!(
            (wake_runs(&e, "a", "sweep"), wake_runs(&e, "b", "sweep")),
            boot
        );
    }

    #[test_id(thoxpxz)]
    #[test]
    fn a_held_list_past_window_paths_collapses_to_the_declared_on_demand_files() {
        let (clock, changes) = quiet();
        let (reg, seen) = on_demand_d();
        let mut e = started(vec![reg], &clock, &changes);
        let paths: Vec<String> = (0..=WINDOW).map(|i| format!("d/f{i}")).collect();
        let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
        file_changed(&mut e, 1, &refs, false);
        e.run_until_idle().unwrap();
        e.wake("a");
        e.run_until_idle().unwrap();
        assert_eq!(seen.lock().unwrap().last().unwrap(), &["d"]);
    }

    #[test_id(t4g30a7)]
    #[test]
    fn a_by_cause_entry_naming_an_undeclared_cause_is_refused_at_open() {
        let (reg, _) = watching("a", &["d"], None, 0, Delivery::AtOnce);
        let wake = crate::event::Wake {
            by_cause: vec![(Cause::File("nope".into()), Delivery::OnDemand)],
            ..reg.wake.clone().unwrap()
        };
        let err = Engine::open(
            MemJournal::new(),
            Arc::new(VirtualClock::new(0)),
            vec![reg.with_wake(wake)],
            1,
        )
        .err()
        .expect("refused");
        let text = err.to_string();
        assert!(text.contains("task a") && text.contains("nope"), "{text}");
    }

    /// 100 file changes, `gap_ms` apart, to one task whose subscription delivers as `delivery`.
    fn burst(delivery: Delivery, gap_ms: u64) -> (u64, Vec<Vec<String>>) {
        let (clock, changes) = quiet();
        let (reg, seen) = watching("a", &["d"], None, 0, delivery);
        let mut e = started(vec![reg], &clock, &changes);
        let paths: Vec<String> = (0..100).map(|i| format!("d/f{i}")).collect();
        for (i, p) in paths.iter().enumerate() {
            file_changed(&mut e, i as u64, &[p], false);
            if gap_ms > 0 {
                e.run_until_idle().unwrap();
                clock.advance(gap_ms);
            }
        }
        e.run_until_idle().unwrap();
        clock.advance(10_000);
        e.run_until_idle().unwrap();
        let seen = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|d| !d.is_empty())
            .cloned()
            .collect();
        (wake_runs(&e, "a", "signal"), seen)
    }

    #[test_id(t7v5oec)]
    #[test]
    fn a_hundred_events_in_one_delivery_window_are_one_run_that_sees_all_of_them() {
        let want: Vec<String> = {
            let mut w: Vec<String> = (0..100).map(|i| format!("d/f{i}")).collect();
            w.sort();
            w
        };
        let (at_once_runs, at_once) = burst(Delivery::AtOnce, 0);
        let (batch_runs, batch) = burst(Delivery::Batch { window_ms: 5_000 }, 20);
        assert_eq!((at_once_runs, batch_runs), (1, 1));
        assert_eq!(
            (at_once, batch),
            (vec![want.clone()], vec![want]),
            "the same source and task: only the subscription's delivery differs"
        );
    }

    #[test_id(t8as44i)]
    #[test]
    fn a_batch_subscription_runs_its_task_after_the_window_and_not_at_the_first_event() {
        let (clock, changes) = quiet();
        let (reg, _) = watching("a", &["d"], None, 0, Delivery::Batch { window_ms: 5_000 });
        let mut e = started(vec![reg], &clock, &changes);
        file_changed(&mut e, 1, &["d/x"], false);
        e.run_until_idle().unwrap();
        clock.advance(4_999);
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "a"), 1);
        clock.advance(1);
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "a"), 2);
    }

    /// A journal that keeps every event shipped, committed or memory-only, as a shipper would see it.
    struct Shipped {
        inner: Arc<MemJournal>,
        sent: std::sync::Mutex<Vec<Event>>,
    }

    impl Journal for Shipped {
        fn record(&self, ev: &Event) {
            self.sent.lock().unwrap().push(ev.clone());
            self.inner.record(ev)
        }
        fn record_memory_only(&self, ev: &Event) {
            self.sent.lock().unwrap().push(ev.clone());
            self.inner.record_memory_only(ev)
        }
        fn boot(&self) -> Result<Boot> {
            self.inner.boot()
        }
        fn commit(&self, t: &Turn) -> Result<()> {
            self.inner.commit(t)
        }
        fn poison(&self, p: &Poison) -> Result<()> {
            self.inner.poison(p)
        }
        fn poisoned(&self, stream: &StreamKey) -> Result<Option<Poison>> {
            self.inner.poisoned(stream)
        }
        fn poisoned_all(&self) -> Result<Vec<Poison>> {
            self.inner.poisoned_all()
        }
    }

    #[test_id(tcz9v4k)]
    #[test]
    fn every_cause_a_shipped_event_names_is_itself_shipped_from_a_tick_through_its_effect_outcome()
    {
        let clock = VirtualClock::new(0);
        let shipper = Arc::new(Shipped {
            inner: MemJournal::new(),
            sent: Default::default(),
        });
        let regs = vec![woken("a", &[], true, 0, &[], true)];
        let mut e = Engine::open(shipper.clone(), Arc::new(clock.clone()), regs, 1).unwrap();
        e.start("a", EventKind::new("a", ""));
        e.run_until_idle().unwrap();
        clock.advance(30_000);
        e.run_until_idle().unwrap();
        let key = e.pending_effects()[0].key.clone();
        assert!(e.complete(&key, Outcome::Succeeded(String::new())).unwrap());
        e.run_until_idle().unwrap();

        let sent = shipper.sent.lock().unwrap().clone();
        let ids: std::collections::BTreeSet<_> = sent.iter().map(|ev| ev.id.clone()).collect();
        assert!(
            sent.iter()
                .any(|ev| ev.kind.tag.starts_with("effect.") && ev.cause.is_some()),
            "the run reached an effect, or this checks nothing"
        );
        let missing: Vec<_> = sent
            .iter()
            .filter_map(|ev| ev.cause.as_ref())
            .filter(|c| !ids.contains(*c))
            .collect();
        assert!(missing.is_empty(), "causes never shipped: {missing:?}");
    }

    #[test_id(tkutig1)]
    #[test]
    fn a_due_time_arms_the_tick_with_a_timer_wake_and_is_the_next_timer() {
        let (clock, changes) = quiet();
        let mut e = started(
            vec![woken("a", &["a/"], false, 0, &[45_000], false)],
            &clock,
            &changes,
        );
        assert_eq!(e.next_timer_at(), Some(45_000));
        clock.advance(44_999);
        e.run_until_idle().unwrap();
        assert_eq!(wake_runs(&e, "a", "timer"), 0);
        clock.advance(1);
        e.run_until_idle().unwrap();
        assert_eq!(wake_runs(&e, "a", "timer"), 1);
    }

    #[test_id(tohbnms)]
    #[test]
    fn a_wake_waits_out_the_min_gap_and_a_polling_task_keeps_its_own_timer() {
        let (clock, changes) = quiet();
        let mut e = started(
            vec![woken("a", &["a/"], true, 30_000, &[], false)],
            &clock,
            &changes,
        );
        clock.advance(5_000);
        changed(&mut e, "c1", &["a/x"], false);
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "a"), 1, "not before the gap is out");
        assert_eq!(e.next_timer_at(), Some(30_000));
        clock.advance(25_000);
        e.run_until_idle().unwrap();
        assert_eq!(
            runs(&e, "a"),
            2,
            "one run at 30 s, not a second for the poll timer"
        );
        clock.advance(30_000);
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "a"), 3, "its own cadence goes on");
    }

    #[test_id(tsmpoft)]
    #[test]
    fn a_task_woken_by_a_store_change_and_not_yet_run_shows_that_wake_as_next_due() {
        let (clock, changes) = quiet();
        let mut e = started(
            vec![woken("a", &["a/"], false, 30_000, &[], false)],
            &clock,
            &changes,
        );
        let due = |e: &Engine| e.status().tasks[0].next_due_at;
        clock.advance(5_000);
        changed(&mut e, "c1", &["a/x"], false);
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "a"), 1, "the wake has not run");
        assert_eq!(due(&e), Some(30_000));
        clock.advance(25_000);
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "a"), 2);
        assert_eq!(
            due(&e),
            Some(60_000),
            "a wake that ran is no longer owed; the sweep is next"
        );
    }

    #[test_id(t4jaf3v)]
    #[test]
    fn without_a_sweep_a_store_change_wakes_nothing_and_a_row_with_no_period_arms_no_poll() {
        let clock = VirtualClock::new(0);
        let regs = vec![woken("a", &["a/"], false, 0, &[10], false)];
        let mut e = Engine::open(MemJournal::new(), Arc::new(clock.clone()), regs, 1).unwrap();
        e.start("a", EventKind::new("a", ""));
        e.run_until_idle().unwrap();
        changed(&mut e, "c1", &["a/x"], false);
        e.run_until_idle().unwrap();
        assert_ne!(e.next_timer_at(), Some(30_000));
        assert_eq!(runs(&e, "a"), 1);
    }

    #[test_id(tetkger)]
    #[test]
    fn the_earliest_due_of_a_stream_wins_and_is_gone_once_the_tick_has_run() {
        let (clock, changes) = quiet();
        let mut e = started(
            vec![woken("a", &["a/"], false, 0, &[50_000, 40_000], false)],
            &clock,
            &changes,
        );
        assert_eq!(e.next_timer_at(), Some(40_000));
        clock.advance(40_000);
        e.run_until_idle().unwrap();
        assert_eq!(wake_runs(&e, "a", "timer"), 1);
        assert_eq!(
            e.next_timer_at(),
            Some(60_000),
            "the later due did not outlive the tick it was beaten by"
        );
        clock.advance(10_000);
        e.run_until_idle().unwrap();
        assert_eq!(wake_runs(&e, "a", "timer"), 1);
    }

    #[test_id(tfyyyyw)]
    #[test]
    fn a_polling_task_given_a_due_time_runs_at_it_and_keeps_its_cadence_after() {
        let (clock, changes) = quiet();
        let mut e = started(
            vec![woken("a", &["a/"], true, 30_000, &[10_000], false)],
            &clock,
            &changes,
        );
        assert_eq!(e.next_timer_at(), Some(10_000));
        clock.advance(10_000);
        e.run_until_idle().unwrap();
        assert_eq!(wake_runs(&e, "a", "timer"), 1);
        assert_eq!(
            e.next_timer_at(),
            Some(40_000),
            "its own cadence re-armed from the due tick"
        );
    }

    /// A tick that re-arms every 30 s and acts on every tick, the boot tick included; with `probe`, it acts on the probe's answer, twice.
    struct Actor {
        tags: [&'static str; 2],
        tag: &'static str,
        probe: bool,
    }

    impl Handler for Actor {
        fn interests(&self) -> &[EventKindTag] {
            &self.tags
        }
        fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
            let write = |k: &str| Command::Effect(EffectSpec::keyed("write", k, "", 1_000));
            if ev.kind.tag == EFFECT_SUCCEEDED {
                return vec![write("w1"), write("w2")];
            }
            let mut cmds = vec![Command::Timer {
                at: ev.at + 30_000,
                kind: EventKind::new(self.tag, "again"),
            }];
            if !self.probe {
                cmds.push(write("w"));
            } else if ev.at > 0 {
                cmds.push(Command::Probe(EffectSpec::probe("look", "", 10_000)));
            }
            cmds
        }
    }

    fn acting(
        name: &'static str,
        reads: &[&'static str],
        polls: bool,
        probe: bool,
    ) -> Registration {
        Registration::new(
            name,
            Actor {
                tags: [name, EFFECT_SUCCEEDED],
                tag: name,
                probe,
            },
        )
        .with_wake(crate::event::Wake {
            reads: reads.to_vec(),
            period_ms: polls.then_some(30_000),
            ..Default::default()
        })
    }

    fn found(e: &Engine, sink: &Arc<crate::wide::MemSink>) -> (u64, usize) {
        (
            e.status().tasks.iter().map(|t| t.sweep_found).sum(),
            sweep_found_records(sink).len(),
        )
    }

    fn booted(
        regs: Vec<Registration>,
        clock: &VirtualClock,
        changes: &Arc<crate::changes::ScriptedChanges>,
    ) -> (Engine, Arc<crate::wide::MemSink>) {
        let sink = crate::wide::MemSink::new();
        let streams: Vec<String> = regs.iter().map(|r| r.name.clone()).collect();
        let mut e = Engine::open(MemJournal::new(), Arc::new(clock.clone()), regs, 1)
            .unwrap()
            .with_sweep(60_000, changes.clone())
            .with_sink(sink.clone());
        for s in &streams {
            e.start(s, EventKind::new(s, ""));
        }
        e.run_until_idle().unwrap();
        (e, sink)
    }

    #[test_id(t0zagdc)]
    #[test]
    fn a_store_change_waiting_when_a_due_is_reached_runs_the_row_once_with_the_due_as_its_cause() {
        let (clock, changes) = quiet();
        let (mut e, sink) = booted(
            vec![woken("a", &["a/"], false, 30_000, &[30_000], false)],
            &clock,
            &changes,
        );
        clock.advance(5_000);
        changed(&mut e, "c1", &["a/x"], false);
        e.run_until_idle().unwrap();
        clock.advance(25_000);
        e.run_until_idle().unwrap();
        let causes: Vec<_> = sink
            .records()
            .iter()
            .filter(|r| r.get("unit") == Some(&RUN_UNIT.into()))
            .map(|r| r.get("cause").cloned())
            .collect();
        assert_eq!(causes[1..], [Some("timer".into())]);
    }

    #[test_id(to8fhp6)]
    #[test]
    fn a_boot_tick_is_never_found_on_the_sweep() {
        let (clock, changes) = quiet();
        let regs = vec![
            acting("only", &["a/"], false, false),
            acting("polled", &["a/"], true, false),
            Registration::new(
                "bare",
                Actor {
                    tags: ["bare", EFFECT_SUCCEEDED],
                    tag: "bare",
                    probe: false,
                },
            ),
        ];
        let (e, sink) = booted(regs, &clock, &changes);
        assert!(
            e.status()
                .tasks
                .iter()
                .all(|t| t.runs_by_wake.get("sweep") == Some(&1)),
            "every row booted"
        );
        assert_eq!(found(&e, &sink), (0, 0));
    }

    #[test_id(tzyg3wt)]
    #[test]
    fn a_rows_own_cadence_tick_is_never_found_on_the_sweep_when_the_store_moved() {
        let (clock, changes) = quiet();
        let regs = vec![
            Registration::new(
                "bare",
                Actor {
                    tags: ["bare", EFFECT_SUCCEEDED],
                    tag: "bare",
                    probe: false,
                },
            ),
            acting("polled", &["a/"], true, false),
        ];
        let (mut e, sink) = booted(regs, &clock, &changes);
        changes.set(7);
        for _ in 0..3 {
            clock.advance(30_000);
            e.run_until_idle().unwrap();
        }
        assert_eq!(wake_runs(&e, "polled", "sweep"), 4);
        assert_eq!(found(&e, &sink), (0, 0));
    }

    #[test_id(ty76yxc)]
    #[test]
    fn a_polled_row_a_change_woke_between_cadence_ticks_is_not_found_on_the_sweep() {
        let (clock, changes) = quiet();
        let (mut e, sink) = booted(
            vec![acting("polled", &["a/"], true, false)],
            &clock,
            &changes,
        );
        changes.set(7);
        clock.advance(10_000);
        changed(&mut e, "c1", &["a/x"], false);
        e.run_until_idle().unwrap();
        clock.advance(20_000);
        e.run_until_idle().unwrap();
        assert_eq!(found(&e, &sink), (0, 0));
    }

    #[test_id(tnegw96)]
    #[test]
    fn a_change_queued_when_the_sweep_falls_due_wakes_the_row_and_is_not_a_miss() {
        let (clock, changes) = quiet();
        let (mut e, sink) = booted(
            vec![woken("a", &["a/"], false, 0, &[], true)],
            &clock,
            &changes,
        );
        changes.set(7);
        changed(&mut e, "c1", &["a/x"], false);
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        assert!(runs(&e, "a") >= 2, "the row ran");
        assert_eq!(found(&e, &sink), (0, 0));
    }

    #[test_id(tdue0wk)]
    #[test]
    fn a_due_time_and_the_sweep_falling_due_together_run_the_row_once_as_woken() {
        let (clock, changes) = quiet();
        let (mut e, sink) = booted(
            vec![woken("a", &["a/"], false, 0, &[60_000], true)],
            &clock,
            &changes,
        );
        changes.set(7);
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        assert_eq!(
            (wake_runs(&e, "a", "timer"), wake_runs(&e, "a", "sweep")),
            (1, 1),
            "one run as woken; the sweep's is the boot tick"
        );
        changed_at(&mut e, "c1", 8, &["a/x"], false);
        e.run_until_idle().unwrap();
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        assert_eq!(found(&e, &sink), (0, 0));
    }

    #[test_id(tlim41q)]
    #[test]
    fn a_change_naming_the_reads_before_the_probe_answers_clears_the_sweep_find() {
        for (named, want) in [(true, (0, 0)), (false, (1, 1))] {
            let (clock, changes) = quiet();
            let (mut e, sink) =
                booted(vec![acting("only", &["a/"], false, true)], &clock, &changes);
            changes.set(7);
            clock.advance(60_000);
            e.run_until_idle().unwrap();
            let probe = e
                .pending_effects()
                .into_iter()
                .find(|p| p.spec.name == "look")
                .expect("the sweep's tick probed")
                .key;
            if named {
                changed(&mut e, "c1", &["a/x"], false);
            }
            assert!(e
                .complete(&probe, Outcome::Succeeded(String::new()))
                .unwrap());
            e.run_until_idle().unwrap();
            clock.advance(60_000);
            e.run_until_idle().unwrap();
            assert_eq!(
                found(&e, &sink),
                want,
                "named: {named}; two effects admitted by the answer count once"
            );
        }
    }

    #[test_id(tp3nd1w)]
    #[test]
    fn a_sweep_during_a_pending_effect_starts_no_run_and_the_next_after_it_ends_does() {
        let (clock, changes) = quiet();
        let regs = vec![acting("only", &["a/"], false, true)];
        let mut e = Engine::open(MemJournal::new(), Arc::new(clock.clone()), regs, 1)
            .unwrap()
            .with_sweep(4_000, changes.clone());
        e.start("only", EventKind::new("only", ""));
        e.run_until_idle().unwrap();
        changes.set(7);
        clock.advance(4_000);
        e.run_until_idle().unwrap();
        assert_eq!(
            wake_runs(&e, "only", "sweep"),
            2,
            "the boot tick and the sweep's, whose probe is now in flight"
        );
        changes.set(8);
        clock.advance(4_000);
        e.run_until_idle().unwrap();
        assert_eq!(
            wake_runs(&e, "only", "sweep"),
            2,
            "a wake is already carrying the row"
        );
        let look = e
            .pending_effects()
            .into_iter()
            .find(|p| p.spec.name == "look")
            .unwrap()
            .key;
        assert!(e
            .complete(&look, Outcome::Succeeded(String::new()))
            .unwrap());
        e.run_until_idle().unwrap();
        for write in e.pending_effects() {
            assert!(e
                .complete(&write.key, Outcome::Failed("scripted".into()))
                .unwrap());
        }
        e.run_until_idle().unwrap();
        assert!(e.pending_effects().is_empty());
        clock.advance(4_000);
        e.run_until_idle().unwrap();
        assert_eq!(
            wake_runs(&e, "only", "sweep"),
            3,
            "the row's last_rev was left, so it runs"
        );
    }

    #[test_id(t7kq2ve)]
    #[test]
    fn a_sweep_find_followed_by_a_change_naming_its_reads_reports_nothing() {
        let (clock, changes) = quiet();
        let (mut e, audit) = audited(&clock, &changes);
        changes.set(7);
        sweep_once(&mut e, &clock);
        assert!(audit.0.lock().unwrap().is_empty(), "held");
        changed_at(&mut e, "c1", 8, &["a/x"], false);
        e.run_until_idle().unwrap();
        sweep_once(&mut e, &clock);
        assert!(audit.0.lock().unwrap().is_empty());
    }

    #[test_id(t0m6xcr)]
    #[test]
    fn a_sweep_find_followed_by_a_change_naming_other_keys_reports_once_with_their_prefixes() {
        let (clock, changes) = quiet();
        let (mut e, audit) = audited(&clock, &changes);
        changes.set(7);
        changed_at(&mut e, "c0", 5, &["z/1"], false);
        e.run_until_idle().unwrap();
        sweep_once(&mut e, &clock);
        changed_at(&mut e, "c1", 8, &["edges/x/1", "edges/y"], false);
        e.run_until_idle().unwrap();
        sweep_once(&mut e, &clock);
        let found = audit.0.lock().unwrap().clone();
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].lost, found[0].changed.clone()),
            (false, vec!["edges/".to_string(), "z/".to_string()])
        );
    }

    #[test_id(t5w8hjn)]
    #[test]
    fn a_sweep_find_followed_by_silence_reports_lost_at_the_next_sweep() {
        let (clock, changes) = quiet();
        let (mut e, audit) = audited(&clock, &changes);
        changes.set(7);
        sweep_once(&mut e, &clock);
        assert!(audit.0.lock().unwrap().is_empty());
        sweep_once(&mut e, &clock);
        let found = audit.0.lock().unwrap().clone();
        assert_eq!(found.len(), 1);
        assert!(found[0].lost);
    }

    #[test_id(tm2r7ey)]
    #[test]
    fn a_reload_after_a_sweep_find_discards_it() {
        let (clock, changes) = quiet();
        let (mut e, audit) = audited(&clock, &changes);
        changes.set(7);
        sweep_once(&mut e, &clock);
        changed_at(&mut e, "c1", 8, &[], true);
        e.run_until_idle().unwrap();
        sweep_once(&mut e, &clock);
        assert!(audit.0.lock().unwrap().is_empty());
    }

    #[test_id(tb6v0kd)]
    #[test]
    fn a_change_at_or_below_the_found_revision_leaves_the_find_held_for_the_next_sweep() {
        let (clock, changes) = quiet();
        let (mut e, audit) = audited(&clock, &changes);
        changes.set(7);
        sweep_once(&mut e, &clock);
        changed_at(&mut e, "c1", 6, &["z/1"], false);
        e.run_until_idle().unwrap();
        assert!(audit.0.lock().unwrap().is_empty());
        sweep_once(&mut e, &clock);
        let found = audit.0.lock().unwrap().clone();
        assert_eq!(found.len(), 1);
        assert!(found[0].lost, "the source never announced rev 7");
    }

    #[test_id(tn4y9xs)]
    #[test]
    fn prefixes_heard_before_a_tick_that_a_change_woke_are_not_reported_as_changed() {
        let (clock, changes) = quiet();
        let (mut e, audit) = audited(&clock, &changes);
        changed_at(&mut e, "c0", 5, &["z/1"], false);
        changed_at(&mut e, "c1", 6, &["a/x"], false);
        e.run_until_idle().unwrap();
        changes.set(7);
        sweep_once(&mut e, &clock);
        sweep_once(&mut e, &clock);
        let found = audit.0.lock().unwrap().clone();
        assert_eq!(found.len(), 1);
        assert!(found[0].changed.is_empty(), "{:?}", found[0].changed);
    }

    /// A task that arms one timer and one due time on its boot tick, each at an absolute time.
    struct Armer {
        tags: [&'static str; 2],
        timer: Option<u64>,
        due: Option<u64>,
    }

    impl Handler for Armer {
        fn interests(&self) -> &[EventKindTag] {
            &self.tags
        }
        fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
            if ev.at != 0 || ev.kind.tag != self.tags[0] {
                return vec![];
            }
            self.timer
                .map(|at| Command::Timer {
                    at,
                    kind: EventKind::new(self.tags[1], ""),
                })
                .into_iter()
                .chain(self.due.map(|at| Command::Due { at }))
                .collect()
        }
    }

    /// A tick that re-arms its period from the moment it runs.
    struct Cadence;

    impl Handler for Cadence {
        fn interests(&self) -> &[EventKindTag] {
            &["a"]
        }
        fn handle(&self, ctx: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
            vec![Command::Timer {
                at: ctx.now() + 30_000,
                kind: EventKind::new("a", ""),
            }]
        }
    }

    fn cadence() -> Registration {
        Registration::new("a", Cadence).with_wake(crate::event::Wake {
            reads: vec!["a/"],
            period_ms: Some(30_000),
            ..Default::default()
        })
    }

    fn armer(timer: Option<u64>, due: Option<u64>) -> Registration {
        Registration::new(
            "a",
            Armer {
                tags: ["a", "a.late"],
                timer,
                due,
            },
        )
        .with_wake(crate::event::Wake {
            reads: vec!["a/"],
            ..Default::default()
        })
    }

    /// An engine on `journal` that was never handed a boot tick: what a restart is.
    fn restarted(
        journal: &Arc<MemJournal>,
        regs: Vec<Registration>,
        clock: &VirtualClock,
        changes: &Arc<crate::changes::ScriptedChanges>,
        sink: &Arc<crate::wide::MemSink>,
    ) -> Engine {
        Engine::open(journal.clone(), Arc::new(clock.clone()), regs, 1)
            .unwrap()
            .with_sweep(60_000, changes.clone())
            .with_sink(sink.clone())
    }

    fn first_life(
        journal: &Arc<MemJournal>,
        regs: Vec<Registration>,
        clock: &VirtualClock,
        changes: &Arc<crate::changes::ScriptedChanges>,
    ) {
        let mut e = Engine::open(journal.clone(), Arc::new(clock.clone()), regs, 1)
            .unwrap()
            .with_sweep(60_000, changes.clone());
        e.start("a", EventKind::new("a", ""));
        e.run_until_idle().unwrap();
    }

    #[test_id(tjk0wsc)]
    #[test]
    fn boot_deletes_every_stored_row_of_a_task_the_runtime_no_longer_registers() {
        let (clock, changes) = quiet();
        let journal = MemJournal::new();
        let at = 0;
        let row = |task: &str, skey: &str| StateRow {
            task: task.into(),
            skey: skey.into(),
            value: "[]".into(),
            at,
        };
        journal
            .commit(&Turn {
                state: vec![
                    row("gone", CARRY_KEY),
                    row("gone", "k/1"),
                    row(SCHEDULER_TASK, "wake/gone"),
                    row("a", "k/1"),
                ],
                effects: vec![EffectRow {
                    task: "gone".into(),
                    ekey: "e".into(),
                    request_id: "gone-req".into(),
                    stream: StreamKey("gone".into()),
                    spec: EffectSpec {
                        name: "gone.act".into(),
                        input: String::new(),
                        deadline_ms: 1000,
                        key: "e".into(),
                    },
                    requested_at: at,
                    deadline_at: 1000,
                }],
                tasks: ["gone".to_string()].into(),
                ..Default::default()
            })
            .unwrap();
        let sink = crate::wide::MemSink::new();
        let mut e = Engine::open(
            journal.clone(),
            Arc::new(clock.clone()),
            vec![woken("a", &["a/"], false, 0, &[], false)],
            1,
        )
        .unwrap()
        .with_sweep(60_000, changes.clone())
        .with_sink(sink.clone());
        e.start("a", EventKind::new("a", ""));
        e.run_until_idle().unwrap();
        let left = journal.boot().unwrap();
        let owners: Vec<&str> = left.state.iter().map(|r| r.task.as_str()).collect();
        assert!(
            !owners.contains(&"gone") && left.state.iter().all(|r| r.skey != "wake/gone"),
            "{owners:?}"
        );
        assert!(left.state.iter().any(|r| r.task == "a" && r.skey == "k/1"));
        assert!(left.effects.is_empty(), "{:?}", left.effects);
        let named: Vec<_> = sink
            .records()
            .into_iter()
            .filter(|f| f.get("unit") == Some(&"boot.forgot_task".into()))
            .collect();
        assert_eq!(named.len(), 1, "logged once per name");
    }

    #[test_id(tu3c9wk)]
    #[test]
    fn a_restarted_task_whose_reads_have_not_moved_does_not_run_and_a_change_then_runs_it_once() {
        let (clock, changes) = quiet();
        let journal = MemJournal::new();
        first_life(
            &journal,
            vec![woken("a", &["a/"], false, 0, &[], false)],
            &clock,
            &changes,
        );
        clock.advance(10_000);
        let sink = crate::wide::MemSink::new();
        let mut e = restarted(
            &journal,
            vec![woken("a", &["a/"], false, 0, &[], false)],
            &clock,
            &changes,
            &sink,
        );
        e.run_until_idle().unwrap();
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "a"), 0, "the store is where the task last ran");
        changes.set(2);
        changed_at(&mut e, "c2", 2, &["a/x"], false);
        e.run_until_idle().unwrap();
        assert_eq!((runs(&e, "a"), wake_runs(&e, "a", "signal")), (1, 1));
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "a"), 1);
    }

    #[test_id(tn7s4vd)]
    #[test]
    fn a_timer_armed_before_a_restart_fires_once_whether_it_fell_due_in_the_gap_or_not() {
        for (restart_at, fires_at) in [(30_000u64, 60_000u64), (90_000, 90_000)] {
            let (clock, changes) = quiet();
            let journal = MemJournal::new();
            first_life(&journal, vec![armer(Some(60_000), None)], &clock, &changes);
            clock.advance(restart_at);
            let mut e = restarted(
                &journal,
                vec![armer(Some(60_000), None)],
                &clock,
                &changes,
                &crate::wide::MemSink::new(),
            );
            e.run_until_idle().unwrap();
            let fired = |e: &Engine| wake_runs(e, "a", "timer");
            assert_eq!(
                fired(&e),
                u64::from(restart_at >= 60_000),
                "restart at {restart_at}"
            );
            clock.advance(fires_at - restart_at);
            e.run_until_idle().unwrap();
            clock.advance(60_000);
            e.run_until_idle().unwrap();
            assert_eq!(fired(&e), 1, "restart at {restart_at}");
        }
    }

    #[test_id(tq2m8ze)]
    #[test]
    fn a_due_time_armed_before_a_restart_fires_once_whether_it_fell_due_in_the_gap_or_not() {
        for (restart_at, fires_at) in [(30_000u64, 60_000u64), (90_000, 90_000)] {
            let (clock, changes) = quiet();
            let journal = MemJournal::new();
            first_life(&journal, vec![armer(None, Some(60_000))], &clock, &changes);
            clock.advance(restart_at);
            let mut e = restarted(
                &journal,
                vec![armer(None, Some(60_000))],
                &clock,
                &changes,
                &crate::wide::MemSink::new(),
            );
            e.run_until_idle().unwrap();
            assert_eq!(
                wake_runs(&e, "a", "timer"),
                u64::from(restart_at >= 60_000),
                "restart at {restart_at}"
            );
            clock.advance(fires_at - restart_at);
            e.run_until_idle().unwrap();
            clock.advance(60_000);
            e.run_until_idle().unwrap();
            assert_eq!(wake_runs(&e, "a", "timer"), 1, "restart at {restart_at}");
        }
    }

    struct Rearmer {
        tag: &'static str,
        every: Option<u64>,
    }

    impl Handler for Rearmer {
        fn interests(&self) -> &[EventKindTag] {
            std::slice::from_ref(&self.tag)
        }
        fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
            self.every
                .map(|ms| Command::Due { at: ev.at + ms })
                .into_iter()
                .collect()
        }
    }

    fn wake_row_writes(journal: &Arc<MemJournal>, name: &str) -> usize {
        let skey = format!("{WAKE_KEY_PREFIX}{name}");
        journal
            .commits()
            .iter()
            .filter(|t| {
                t.state
                    .iter()
                    .any(|r| r.task == SCHEDULER_TASK && r.skey == skey)
            })
            .count()
    }

    #[test_id(tnaqs8l)]
    #[test]
    fn a_task_woken_by_a_file_while_the_store_moves_elsewhere_stores_no_wake_row() {
        let (clock, changes) = quiet();
        let journal = MemJournal::new();
        let reg = Registration::new(
            "a",
            Rearmer {
                tag: "a",
                every: None,
            },
        )
        .with_wake(crate::event::Wake {
            files: vec!["d".into()],
            ..Default::default()
        });
        let mut e = Engine::open(journal.clone(), Arc::new(clock.clone()), vec![reg], 1)
            .unwrap()
            .with_sweep(60_000, changes.clone());
        e.start("a", EventKind::new("a", ""));
        e.run_until_idle().unwrap();
        let (before, ran) = (wake_row_writes(&journal, "a"), runs(&e, "a"));
        for i in 0..50u64 {
            changes.set(2 + i);
            file_changed(&mut e, i + 1, &["d"], false);
            clock.advance(2_000);
            e.run_until_idle().unwrap();
        }
        assert_eq!(runs(&e, "a") - ran, 50, "each file change ran the task");
        assert_eq!(
            wake_row_writes(&journal, "a"),
            before,
            "fifty file wakes with nothing of the task's own to save must store no wake row"
        );
    }

    #[test_id(tr5nh8e)]
    #[test]
    fn a_task_that_re_arms_its_due_time_each_run_stores_its_wake_row_once_a_slack_not_once_a_run() {
        let (clock, changes) = quiet();
        let journal = MemJournal::new();
        let reg = || {
            Registration::new(
                "a",
                Rearmer {
                    tag: "a",
                    every: Some(3_000),
                },
            )
            .with_wake(crate::event::Wake {
                reads: vec!["a/"],
                ..Default::default()
            })
        };
        let mut e = Engine::open(journal.clone(), Arc::new(clock.clone()), vec![reg()], 1)
            .unwrap()
            .with_sweep(60_000, changes.clone());
        e.start("a", EventKind::new("a", ""));
        e.run_until_idle().unwrap();
        let (before, ran) = (wake_row_writes(&journal, "a"), runs(&e, "a"));
        for _ in 0..100 {
            clock.advance(3_000);
            e.run_until_idle().unwrap();
        }
        assert_eq!(runs(&e, "a") - ran, 100, "the due time fired each time");
        let writes = wake_row_writes(&journal, "a") - before;
        assert!(
            writes <= 300_000 / REARM_SLACK_MS as usize + 1,
            "a hundred re-arms over five minutes stored the wake row {writes} times"
        );
        drop(e);
        clock.advance(120_000);
        let mut e = restarted(
            &journal,
            vec![reg()],
            &clock,
            &changes,
            &crate::wide::MemSink::new(),
        );
        e.run_until_idle().unwrap();
        assert_eq!(
            wake_runs(&e, "a", "timer"),
            1,
            "a restart after the saved due time fires it once"
        );
    }

    #[test_id(tb5r1xh)]
    #[test]
    fn a_period_armed_before_a_restart_fires_once_whether_it_fell_due_in_the_gap_or_not() {
        for restart_at in [30_000u64, 90_000] {
            let (clock, changes) = quiet();
            let journal = MemJournal::new();
            first_life(&journal, vec![cadence()], &clock, &changes);
            clock.advance(restart_at);
            let mut e = restarted(
                &journal,
                vec![cadence()],
                &clock,
                &changes,
                &crate::wide::MemSink::new(),
            );
            e.run_until_idle().unwrap();
            clock.advance(30_000u64.saturating_sub(restart_at));
            e.run_until_idle().unwrap();
            assert_eq!(
                runs(&e, "a"),
                1,
                "restart at {restart_at}: the period fired once"
            );
            assert_eq!(
                e.next_timer_at()
                    .filter(|t| *t > clock.now_ms())
                    .map(|t| t - clock.now_ms()),
                Some(30_000),
                "restart at {restart_at}: and was re-armed"
            );
        }
    }

    const MIN: u64 = 60_000;

    fn gapped(min_gap_ms: u64) -> Registration {
        watching("a", &["d"], None, min_gap_ms, Delivery::AtOnce).0
    }

    /// Restarts the engine on `journal` and hands the row its file: the engine, once idle.
    fn delivered_after_restart(
        journal: &Arc<MemJournal>,
        reg: Registration,
        clock: &VirtualClock,
        changes: &Arc<crate::changes::ScriptedChanges>,
    ) -> Engine {
        let mut e = restarted(
            journal,
            vec![reg],
            clock,
            changes,
            &crate::wide::MemSink::new(),
        );
        file_changed(&mut e, 1, &["d"], false);
        e.run_until_idle().unwrap();
        e
    }

    fn after(e: &mut Engine, clock: &VirtualClock, ms: u64) -> u64 {
        clock.advance(ms);
        e.run_until_idle().unwrap();
        runs(e, "a")
    }

    #[test_id(td1kvjo)]
    #[test]
    fn a_min_gap_counts_from_the_last_run_however_often_the_engine_restarts_inside_it() {
        let (clock, changes) = quiet();
        clock.advance(60 * MIN);
        let journal = MemJournal::new();
        first_life(&journal, vec![gapped(20 * MIN)], &clock, &changes);
        for restart in 1..=5 {
            clock.advance(3 * MIN);
            let e = delivered_after_restart(&journal, gapped(20 * MIN), &clock, &changes);
            assert_eq!(runs(&e, "a"), 0, "restart {restart}");
        }
        clock.advance(5 * MIN);
        let e = delivered_after_restart(&journal, gapped(20 * MIN), &clock, &changes);
        assert_eq!(runs(&e, "a"), 1);
    }

    #[test_id(tgw5kgw)]
    #[test]
    fn a_backstop_counts_from_the_last_run_across_a_restart_and_runs_once_when_it_fell_due_while_down(
    ) {
        let backstop = || {
            Registration::new(
                "a",
                Looker {
                    tag: "a",
                    seen: Seen::default(),
                },
            )
            .with_wake(crate::event::Wake {
                reads: vec!["a/"],
                backstop_ms: Some(10 * MIN),
                ..Default::default()
            })
        };
        for (down_for, at_restart) in [(4 * MIN, 0), (25 * MIN, 1)] {
            let (clock, changes) = quiet();
            clock.advance(60 * MIN);
            let journal = MemJournal::new();
            first_life(&journal, vec![backstop()], &clock, &changes);
            clock.advance(down_for);
            let mut e = restarted(
                &journal,
                vec![backstop()],
                &clock,
                &changes,
                &crate::wide::MemSink::new(),
            );
            assert_eq!(after(&mut e, &clock, 0), at_restart, "down for {down_for}");
            if at_restart == 0 {
                assert_eq!(
                    after(&mut e, &clock, 10 * MIN - down_for - 1),
                    0,
                    "short of one period after the last run"
                );
                assert_eq!(after(&mut e, &clock, 1), 1);
            } else {
                assert_eq!(
                    after(&mut e, &clock, 10 * MIN - 1),
                    1,
                    "the missed passes are one pass"
                );
            }
        }
    }

    #[test_id(t6ce9nh)]
    #[test]
    fn a_row_with_no_saved_last_run_has_no_gap_to_wait() {
        let (clock, changes) = quiet();
        clock.advance(60 * MIN);
        let journal = MemJournal::new();
        let mut first = restarted(
            &journal,
            vec![gapped(20 * MIN)],
            &clock,
            &changes,
            &crate::wide::MemSink::new(),
        );
        first.start("a", EventKind::new("a", ""));
        assert_eq!(after(&mut first, &clock, 0), 1, "no saved row at all");
        let key = (SCHEDULER_TASK.to_string(), "wake/a".to_string());
        let mut saved = journal
            .state_row(&key)
            .expect("the first life kept its wake row");
        let mut row: serde_json::Value = serde_json::from_str(&saved.value).unwrap();
        row.as_object_mut().unwrap().remove("ran_at");
        saved.value = row.to_string();
        journal
            .commit(&Turn {
                state: vec![saved],
                ..Default::default()
            })
            .unwrap();
        clock.advance(MIN);
        let e = delivered_after_restart(&journal, gapped(20 * MIN), &clock, &changes);
        assert_eq!(runs(&e, "a"), 1, "a row saved with no last run");
    }

    #[test_id(tg8zsd5)]
    #[test]
    fn a_shortened_min_gap_is_measured_from_the_saved_last_run() {
        let (clock, changes) = quiet();
        clock.advance(60 * MIN);
        let journal = MemJournal::new();
        first_life(&journal, vec![gapped(20 * MIN)], &clock, &changes);
        clock.advance(2 * MIN);
        let mut e = delivered_after_restart(&journal, gapped(5 * MIN), &clock, &changes);
        assert_eq!(after(&mut e, &clock, 3 * MIN - 1), 0);
        assert_eq!(after(&mut e, &clock, 1), 1);
    }

    #[test_id(trjl74x)]
    #[test]
    fn a_saved_last_run_later_than_now_counts_as_now() {
        let (clock, changes) = quiet();
        clock.advance(60 * MIN);
        let journal = MemJournal::new();
        first_life(&journal, vec![gapped(20 * MIN)], &clock, &changes);
        let key = (SCHEDULER_TASK.to_string(), "wake/a".to_string());
        let mut saved = journal
            .state_row(&key)
            .expect("the first life kept its wake row");
        let mut row: serde_json::Value = serde_json::from_str(&saved.value).unwrap();
        row["ran_at"] = (600 * MIN).into();
        saved.value = row.to_string();
        journal
            .commit(&Turn {
                state: vec![saved],
                ..Default::default()
            })
            .unwrap();
        let mut e = delivered_after_restart(&journal, gapped(20 * MIN), &clock, &changes);
        assert_eq!(after(&mut e, &clock, 20 * MIN - 1), 0);
        assert_eq!(after(&mut e, &clock, 1), 1);
    }

    #[test_id(td01431)]
    #[test]
    fn the_saved_last_run_lags_by_no_more_than_the_slack_and_stores_no_other_rows_wake_row() {
        let (clock, changes) = quiet();
        let journal = MemJournal::new();
        let backstop = crate::event::Wake {
            files: vec!["d".into()],
            backstop_ms: Some(10 * MIN),
            ..Default::default()
        };
        let regs = vec![
            Registration::new(
                "a",
                Looker {
                    tag: "a",
                    seen: Seen::default(),
                },
            )
            .with_wake(backstop),
            woken("p", &["p/"], false, 0, &[], false),
        ];
        let mut e = Engine::open(journal.clone(), Arc::new(clock.clone()), regs, 1)
            .unwrap()
            .with_sweep(60_000, changes.clone());
        e.start("a", EventKind::new("a", ""));
        e.start("p", EventKind::new("p", ""));
        e.run_until_idle().unwrap();
        changes.set(2);
        changed_at(&mut e, "c2", 2, &["p/x"], false);
        e.run_until_idle().unwrap();
        let (before, others) = (
            wake_row_writes(&journal, "a"),
            wake_row_writes(&journal, "p"),
        );
        let key = (SCHEDULER_TASK.to_string(), "wake/a".to_string());
        let ran = runs(&e, "a");
        for seq in 1..=30 {
            clock.advance(10_000);
            file_changed(&mut e, seq, &["d"], false);
            e.run_until_idle().unwrap();
            let saved: serde_json::Value =
                serde_json::from_str(&journal.state_row(&key).unwrap().value).unwrap();
            let lag = clock.now_ms() - saved["ran_at"].as_u64().expect("a saved last run");
            assert!(
                lag <= REARM_SLACK_MS,
                "run {seq}: the saved last run lags by {lag} ms"
            );
        }
        assert_eq!(runs(&e, "a") - ran, 30, "each delivery ran the task");
        assert_eq!(
            wake_row_writes(&journal, "p"),
            others,
            "another row's wake row rode a turn that only saved a run time"
        );
        let writes = wake_row_writes(&journal, "a") - before;
        assert!(
            writes <= 300_000 / REARM_SLACK_MS as usize,
            "thirty runs over five minutes stored the wake row {writes} times"
        );
    }

    #[test_id(tm4l1fg)]
    #[test]
    fn a_gap_no_longer_than_the_slack_stores_no_run_time() {
        let (clock, changes) = quiet();
        let journal = MemJournal::new();
        let mut e = Engine::open(
            journal.clone(),
            Arc::new(clock.clone()),
            vec![gapped(REARM_SLACK_MS)],
            1,
        )
        .unwrap()
        .with_sweep(60_000, changes.clone());
        e.start("a", EventKind::new("a", ""));
        e.run_until_idle().unwrap();
        let (before, ran) = (wake_row_writes(&journal, "a"), runs(&e, "a"));
        for seq in 1..=5 {
            clock.advance(2 * REARM_SLACK_MS);
            file_changed(&mut e, seq, &["d"], false);
            e.run_until_idle().unwrap();
        }
        assert_eq!(
            (runs(&e, "a") - ran, wake_row_writes(&journal, "a")),
            (5, before)
        );
    }

    #[test_id(tz8k3pa)]
    #[test]
    fn a_saved_revision_that_is_absent_unreadable_or_ahead_is_named_and_the_task_does_not_run() {
        for case in ["absent", "unreadable", "ahead"] {
            let (clock, changes) = quiet();
            let journal = MemJournal::new();
            first_life(
                &journal,
                vec![woken("a", &["a/"], false, 0, &[], false)],
                &clock,
                &changes,
            );
            let row = (SCHEDULER_TASK.to_string(), "wake/a".to_string());
            let mut saved = journal
                .state_row(&row)
                .expect("the first life kept its wake row");
            match case {
                "absent" => journal.forget_state(&row),
                "unreadable" => saved.value = "{not json".into(),
                _ => {
                    let mut row: WakeRow = serde_json::from_str(&saved.value).unwrap();
                    row.rev = Some(9);
                    saved.value = serde_json::to_string(&row).unwrap();
                }
            }
            if case != "absent" {
                journal
                    .commit(&Turn {
                        state: vec![saved],
                        ..Default::default()
                    })
                    .unwrap();
            }
            clock.advance(10_000);
            let sink = crate::wide::MemSink::new();
            let mut e = restarted(
                &journal,
                vec![woken("a", &["a/"], false, 0, &[], false)],
                &clock,
                &changes,
                &sink,
            );
            e.run_until_idle().unwrap();
            changes.set(2);
            changed_at(&mut e, "c2", 2, &["a/x"], false);
            clock.advance(60_000);
            e.run_until_idle().unwrap();
            assert_eq!(runs(&e, "a"), 0, "{case}");
            let why = e.status().tasks[0].stalled.clone().unwrap_or_default();
            assert!(why.contains("saved revision"), "{case}: {why}");
            let lines: Vec<_> = sink
                .records()
                .into_iter()
                .filter(|r| r.get("unit") == Some(&"scheduler.restore".into()))
                .collect();
            assert_eq!(lines.len(), 1, "{case}");
            assert!(
                lines[0]
                    .get("restore.stalled")
                    .is_some_and(|v| format!("{v:?}").contains("a: saved revision")),
                "{case}: {:?}",
                lines[0]
            );
        }
    }

    #[test_id(tm3u5ry)]
    #[test]
    fn a_restart_that_cannot_read_the_stores_revision_names_the_task_and_does_not_run_it() {
        let (clock, changes) = quiet();
        let journal = MemJournal::new();
        first_life(
            &journal,
            vec![woken("a", &["a/"], false, 0, &[], false)],
            &clock,
            &changes,
        );
        let unread = Arc::new(crate::changes::ScriptedChanges::default());
        let sink = crate::wide::MemSink::new();
        let mut e = restarted(
            &journal,
            vec![woken("a", &["a/"], false, 0, &[], false)],
            &clock,
            &unread,
            &sink,
        );
        e.run_until_idle().unwrap();
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "a"), 0);
        assert!(e.status().tasks[0]
            .stalled
            .as_deref()
            .is_some_and(|why| why.contains("revision is unreadable")));
    }

    #[test_id(twlugii)]
    #[test]
    fn a_change_that_leaves_a_task_as_it_was_commits_no_turn_and_its_revision_rides_the_next_one() {
        let (clock, changes) = quiet();
        let journal = MemJournal::new();
        let regs = || vec![woken("a", &["a/"], false, 0, &[], false)];
        let mut first = Engine::open(journal.clone(), Arc::new(clock.clone()), regs(), 1)
            .unwrap()
            .with_sweep(60_000, changes.clone());
        first.start("a", EventKind::new("a", ""));
        first.run_until_idle().unwrap();
        let committed = journal.commits().len();
        changes.set(2);
        changed_at(&mut first, "c2", 2, &["a/x"], false);
        first.run_until_idle().unwrap();
        assert_eq!(
            (runs(&first, "a"), journal.commits().len()),
            (2, committed),
            "the task ran and stored nothing"
        );
        first.halt_at_boot("stop").unwrap();
        first.run_until_idle().unwrap();
        clock.advance(10_000);
        let mut e = restarted(
            &journal,
            regs(),
            &clock,
            &changes,
            &crate::wide::MemSink::new(),
        );
        e.run_until_idle().unwrap();
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        assert_eq!(
            runs(&e, "a"),
            0,
            "the halt's turn carried the revision the task ran at"
        );
    }

    #[test_id(t9ekylk)]
    #[test]
    fn a_declared_row_that_never_saved_a_revision_is_not_reported_stalled() {
        let (clock, changes) = quiet();
        let sink = crate::wide::MemSink::new();
        let mut e = restarted(
            &MemJournal::new(),
            vec![woken("a", &["a/"], false, 0, &[], false)],
            &clock,
            &changes,
            &sink,
        );
        assert!(
            e.status().tasks[0].stalled.is_some(),
            "restored before declared"
        );
        e.declare("a", "a", EventKind::new("a", ""));
        e.run_until_idle().unwrap();
        assert_eq!(e.status().tasks[0].stalled, None);
        assert!(sink
            .records()
            .iter()
            .all(|r| r.get("unit") != Some(&"scheduler.restore".into())));
    }

    #[test_id(tovl9d0)]
    #[test]
    fn a_deadline_saved_before_a_restart_fires_though_the_stores_revision_cannot_be_read() {
        let (e, journal, clock, _, _) = woken_mid_pass(Rearming::default());
        drop(e);
        let unread = Arc::new(crate::changes::ScriptedChanges::default());
        let mut e = restarted(
            &journal,
            rearming(Rearming::default()),
            &clock,
            &unread,
            &crate::wide::MemSink::new(),
        );
        e.declare("a", "a", EventKind::new("a", ""));
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "a"), 0);
        clock.advance_to(600_000);
        answered(&mut e);
        assert_eq!(wake_runs(&e, "a", "timer"), 1);
    }

    /// Takes its due time away on each tick and arms it again `rearm` later, once its probe answers;
    /// a later tick also arms `timer`, and the `boom` event panics.
    #[derive(Clone, Copy, Default)]
    struct Rearming {
        rearm: Option<u64>,
        timer: Option<u64>,
    }

    impl Handler for Rearming {
        fn interests(&self) -> &[EventKindTag] {
            &["a", "a.late", "boom", EFFECT_SUCCEEDED]
        }
        fn handle(&self, ctx: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
            assert_ne!(ev.kind.tag, "boom", "the stream is quarantined");
            if ev.kind.tag == "a" {
                let first = (ctx.now() == 0).then_some(Command::Due { at: 600_000 });
                let timer = self
                    .timer
                    .filter(|_| ctx.now() > 0)
                    .map(|at| Command::Timer {
                        at,
                        kind: EventKind::new("a.late", ""),
                    });
                return first
                    .into_iter()
                    .chain(timer)
                    .chain([Command::Probe(EffectSpec::probe("look", "", 60_000))])
                    .collect();
            }
            self.rearm
                .filter(|_| ctx.now() > 0)
                .map(|at| Command::Due { at })
                .into_iter()
                .collect()
        }
    }

    fn answered(e: &mut Engine) {
        e.run_until_idle().unwrap();
        for p in e.pending_effects() {
            e.complete(&p.key, Outcome::Succeeded(String::new()))
                .unwrap();
        }
        e.run_until_idle().unwrap();
    }

    fn rearming(handler: Rearming) -> Vec<Registration> {
        vec![
            Registration::new("a", handler).with_wake(crate::event::Wake {
                reads: vec!["a/"],
                ..Default::default()
            }),
        ]
    }

    /// A task holding a due time at 600 s, woken by a change at 10 s and left with its probe unanswered.
    fn woken_mid_pass(
        handler: Rearming,
    ) -> (
        Engine,
        Arc<MemJournal>,
        VirtualClock,
        Arc<crate::changes::ScriptedChanges>,
        usize,
    ) {
        let (clock, changes) = quiet();
        let journal = MemJournal::new();
        let mut e = Engine::open(
            journal.clone(),
            Arc::new(clock.clone()),
            rearming(handler),
            1,
        )
        .unwrap()
        .with_sweep(60_000, changes.clone());
        e.start("a", EventKind::new("a", ""));
        answered(&mut e);
        let committed = journal.commits().len();
        clock.advance(10_000);
        changes.set(2);
        changed_at(&mut e, "c2", 2, &["a/x"], false);
        e.run_until_idle().unwrap();
        assert_eq!(runs(&e, "a"), 2, "the change ran the task");
        (e, journal, clock, changes, committed)
    }

    /// The due time of each wake row committed since the `from`th turn.
    fn stored_dues(journal: &Arc<MemJournal>, from: usize) -> Vec<Option<u64>> {
        journal
            .commits_from(from)
            .iter()
            .flat_map(|t| &t.state)
            .filter(|r| r.skey == "wake/a")
            .map(|r| serde_json::from_str::<WakeRow>(&r.value).unwrap().due_at)
            .collect()
    }

    /// The wake rows committed by one woken pass, its probe answered.
    fn writes_of_a_woken_pass(rearm: Option<u64>) -> Vec<Option<u64>> {
        let (mut e, journal, _, _, committed) = woken_mid_pass(Rearming { rearm, timer: None });
        answered(&mut e);
        stored_dues(&journal, committed)
    }

    #[test_id(t92yun7)]
    #[test]
    fn a_pass_that_re_arms_the_due_time_it_took_commits_no_turn() {
        assert_eq!(
            writes_of_a_woken_pass(Some(600_000)),
            Vec::<Option<u64>>::new()
        );
    }

    #[test_id(tue2ymm)]
    #[test]
    fn a_pass_that_drops_the_due_time_it_took_commits_the_disarm_once() {
        assert_eq!(writes_of_a_woken_pass(None), [None]);
    }

    #[test_id(tps3yoa)]
    #[test]
    fn a_timer_armed_by_a_pass_is_stored_at_once_with_the_due_time_it_took_and_a_restart_fires_each_once(
    ) {
        let (e, journal, clock, changes, committed) = woken_mid_pass(Rearming {
            rearm: None,
            timer: Some(900_000),
        });
        assert_eq!(stored_dues(&journal, committed), [Some(600_000)]);
        drop(e);
        let mut e = restarted(
            &journal,
            rearming(Rearming::default()),
            &clock,
            &changes,
            &crate::wide::MemSink::new(),
        );
        let held = e.restorable().deadlines;
        assert_eq!(
            held.values().copied().collect::<Vec<_>>(),
            [900_000, 600_000],
            "the timer, then the due time: {held:?}"
        );
        for at in [600_000, 900_000, 1_200_000] {
            clock.advance_to(at);
            answered(&mut e);
        }
        assert_eq!(wake_runs(&e, "a", "timer"), 2);
    }

    #[test_id(tm96s35)]
    #[test]
    fn an_outcome_parked_on_a_quarantined_stream_still_lets_the_disarm_be_stored() {
        let (mut e, journal, _, _, committed) = woken_mid_pass(Rearming::default());
        e.submit("b", "a", EventKind::new("boom", "")).unwrap();
        e.run_until_idle().unwrap();
        assert_eq!(
            stored_dues(&journal, committed),
            Vec::<Option<u64>>::new(),
            "the probe is still out"
        );
        answered(&mut e);
        assert_eq!(stored_dues(&journal, committed), [None]);
    }

    #[test_id(t4p29fx)]
    #[test]
    fn a_task_stalled_by_a_revision_ahead_of_the_stores_stores_one_a_restart_accepts() {
        let (clock, changes) = quiet();
        let journal = MemJournal::new();
        let regs = || vec![woken("a", &["a/"], false, 0, &[], false)];
        first_life(&journal, regs(), &clock, &changes);
        let key = (SCHEDULER_TASK.to_string(), "wake/a".to_string());
        let mut saved = journal
            .state_row(&key)
            .expect("the first life kept its wake row");
        let mut row: WakeRow = serde_json::from_str(&saved.value).unwrap();
        row.rev = Some(9);
        saved.value = serde_json::to_string(&row).unwrap();
        journal
            .commit(&Turn {
                state: vec![saved],
                ..Default::default()
            })
            .unwrap();
        let mut e = restarted(
            &journal,
            regs(),
            &clock,
            &changes,
            &crate::wide::MemSink::new(),
        );
        e.start("a", EventKind::new("a", ""));
        e.run_until_idle().unwrap();
        let mut again = restarted(
            &journal,
            regs(),
            &clock,
            &changes,
            &crate::wide::MemSink::new(),
        );
        again.run_until_idle().unwrap();
        assert_eq!(again.status().tasks[0].stalled, None);
    }

    #[test_id(tx0w5nc)]
    #[test]
    fn a_timer_re_armed_under_its_id_for_a_later_time_fires_at_the_later_time_after_a_restart() {
        struct Backoff;
        impl Handler for Backoff {
            fn interests(&self) -> &[EventKindTag] {
                &["a", "a.late"]
            }
            fn handle(&self, ctx: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
                vec![Command::Timer {
                    at: ctx.now() + 100_000,
                    kind: EventKind::new("a.late", ""),
                }]
            }
        }
        let regs = || {
            vec![
                Registration::new("a", Backoff).with_wake(crate::event::Wake {
                    reads: vec!["a/"],
                    ..Default::default()
                }),
            ]
        };
        let (clock, changes) = quiet();
        let journal = MemJournal::new();
        let mut first = Engine::open(journal.clone(), Arc::new(clock.clone()), regs(), 1)
            .unwrap()
            .with_sweep(60_000, changes.clone());
        first.start("a", EventKind::new("a", ""));
        first.run_until_idle().unwrap();
        clock.advance(100_000);
        first.run_until_idle().unwrap();
        clock.advance(50_000);
        let mut e = restarted(
            &journal,
            regs(),
            &clock,
            &changes,
            &crate::wide::MemSink::new(),
        );
        e.run_until_idle().unwrap();
        clock.advance(40_000);
        e.run_until_idle().unwrap();
        assert_eq!(
            wake_runs(&e, "a", "timer"),
            0,
            "the re-armed time is still ahead"
        );
        clock.advance(10_000);
        e.run_until_idle().unwrap();
        assert_eq!(wake_runs(&e, "a", "timer"), 1);
    }
}
