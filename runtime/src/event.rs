//! The contract: events, commands, handlers.

use serde::{Deserialize, Serialize};
pub use task_names::EventKindTag;
pub use unit_model::EventKind;

use crate::ports::Rng;
use crate::ports::SeededRng;
use crate::wide::Wide;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct EventId(pub String);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct StreamKey(pub String);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CorrelationId(pub String);

/// The widest id the store keeps (`runtime_effect.request_id`).
pub const EVENT_ID_MAX: usize = 255;

/// One short of the column, so no derived id is exactly `EVENT_ID_MAX` chars: that width
/// marks a row the store truncated (migrations/0032).
const KEPT: usize = EVENT_ID_MAX - 18;

/// FNV-1a over `plain`, the digest `derive_id` appends.
pub fn fnv1a(plain: &str) -> u64 {
    plain.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ b as u64).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The id scheme's definition: an id that fits is itself, a longer one is its first 237
/// chars, `#`, and 16 hex digits of the hash of the whole, so a chain of derivations stays
/// fixed-width and an id already written derives to itself.
pub fn derive_id(plain: String) -> String {
    if plain.chars().count() <= EVENT_ID_MAX {
        return plain;
    }
    let head: String = plain.chars().take(KEPT).collect();
    format!("{head}#{:016x}", fnv1a(&plain))
}

pub const EFFECT_REQUESTED: EventKindTag = "effect.requested";
pub const EFFECT_SUCCEEDED: EventKindTag = "effect.succeeded";
pub const EFFECT_FAILED: EventKindTag = "effect.failed";
pub const EFFECT_TIMED_OUT: EventKindTag = "effect.timed_out";
/// A write an `Observe` task asked for and the engine recorded instead of running. It is never
/// an open effect: no restart, and no later switch to `Act`, runs it.
pub const EFFECT_SHADOWED: EventKindTag = "effect.shadowed";
/// A cross-stream emit an `Observe` task asked for, recorded on its own stream instead of
/// landing on the target; its body is a [`ShadowedEmit`]. Nothing ever delivers it.
pub const EMIT_SHADOWED: EventKindTag = "emit.shadowed";
/// A write an `Act` task asked for while the scheduler was halted; resuming requests it.
pub const EFFECT_HELD: EventKindTag = "effect.held";

/// The stream that carries the scheduler's halt state and the writes held under it.
pub const HALT_STREAM: &str = "scheduler.halt";
pub const SCHEDULER_HALTED: EventKindTag = "scheduler.halted";
pub const SCHEDULER_RESUMED: EventKindTag = "scheduler.resumed";
/// Whether this installation may change anything: an empty body says it may, any other says why
/// not. It holds Work effects as a halt does, apart from the halt and kept by no restart.
pub const SCHEDULER_LEASE: EventKindTag = "scheduler.lease";

/// A look: an operator's request that a task (or every task) run once now. Memory-only: a restart must not replay it.
pub const SCHEDULER_LOOK: EventKindTag = "scheduler.look";
pub const LOOK_STREAM: &str = "scheduler.look";

/// The body of a [`SCHEDULER_LOOK`] event, as JSON: `task` is `None` for every task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Look {
    pub task: Option<String>,
    pub actor: String,
    pub reason: String,
}

impl Look {
    pub fn kind(&self) -> EventKind {
        EventKind::new(
            SCHEDULER_LOOK,
            &serde_json::to_string(self).unwrap_or_default(),
        )
    }

    pub fn parse(body: &str) -> Option<Self> {
        serde_json::from_str(body).ok()
    }

    pub fn detail(&self) -> String {
        format!("{}: {}", self.actor, self.reason)
    }
}

/// The store changed under the scheduler's watch. Memory-only: the engine never journals it, and
/// one lost is what a later sweep of [`crate::changes::Changes`] catches.
pub const STORE_CHANGED: EventKindTag = "store.changed";
pub const STORE_STREAM: &str = "store.changed";

/// Files a task declared changed under the files source's watch. Memory-only like [`STORE_CHANGED`]:
/// a change lost is what the task's own sweep or period catches.
pub const FILE_STREAM: &str = "file.changed";
pub const FILE_CHANGED: EventKindTag = "file.changed";

/// The body of a [`FILE_CHANGED`] event, as JSON: one per drained batch of the watch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChanged {
    /// Counts the source's submissions, so each has its own id.
    pub seq: u64,
    /// The changed paths, in the order the watch reported them.
    pub paths: Vec<String>,
    /// The watch lost events, so any watched path may have changed.
    pub overflow: bool,
    /// Paths of `paths` rewritten with the content they already held: no task is woken for them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unchanged: Vec<String>,
    /// Paths of `paths` that were only taken away (deleted or renamed out): a task that declared arrivals only is not woken for them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gone: Vec<String>,
}

/// What a forge delivery reduced to: the one fact a row is woken on. Journaled, so a restart does not lose a wake it was told of.
pub const FORGE_STREAM: &str = "forge.changed";
pub const FORGE_CHANGED: EventKindTag = "forge.changed";

/// The kinds of change a forge delivery is reduced to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForgeKind {
    Issue,
    PullRequest,
    Check,
    Push,
    /// A workflow job was queued.
    JobQueued,
    /// A workflow job was picked up by a runner or finished: it is no longer waiting for one.
    JobLeftQueue,
}

impl ForgeKind {
    pub const ALL: [ForgeKind; 6] = [
        ForgeKind::Issue,
        ForgeKind::PullRequest,
        ForgeKind::Check,
        ForgeKind::Push,
        ForgeKind::JobQueued,
        ForgeKind::JobLeftQueue,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ForgeKind::Issue => "issue",
            ForgeKind::PullRequest => "pull_request",
            ForgeKind::Check => "check",
            ForgeKind::Push => "push",
            ForgeKind::JobQueued => "job_queued",
            ForgeKind::JobLeftQueue => "job_left_queue",
        }
    }
}

/// The body of a [`FORGE_CHANGED`] event, as JSON. A wake, never a message: nothing of the delivery but this survives.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeChanged {
    pub repository: String,
    pub kind: ForgeKind,
    /// The issue, pull request or job the change is on; none for a push, or a check naming no pull request.
    pub number: Option<u64>,
    /// What was done to an issue, for an action the list of open issues must come to agree with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// When the delivery was made, in milliseconds on the source's clock; none on one journaled before it was stamped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub made_ms: Option<u64>,
}

impl ForgeChanged {
    pub fn kind(&self) -> EventKind {
        EventKind::new(
            FORGE_CHANGED,
            &serde_json::to_string(self).unwrap_or_default(),
        )
    }

    pub fn submit_id(delivery: &str) -> String {
        format!("{FORGE_STREAM}/{delivery}")
    }

    pub fn parse(body: &str) -> Option<Self> {
        serde_json::from_str(body).ok()
    }
}

thread_local! {
    static DECLARES_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many times this thread has called [`declares`]: the observable a test reads to show a lookup replaced the comparison.
pub fn declares_calls() -> usize {
    DECLARES_CALLS.with(|c| c.get())
}

fn is_pattern(file: &std::path::Path) -> bool {
    file.file_name()
        .is_some_and(|n| n.to_string_lossy().contains('*'))
}

/// Whether the declared `file`, whose name holds one `*`, names `path` in the same directory.
fn names(file: &std::path::Path, path: &std::path::Path) -> bool {
    let (Some(pattern), Some(name)) = (
        file.file_name().and_then(|n| n.to_str()),
        path.file_name().and_then(|n| n.to_str()),
    ) else {
        return false;
    };
    let Some((head, tail)) = pattern.split_once('*') else {
        return false;
    };
    path.parent() == file.parent()
        && name.len() >= head.len() + tail.len()
        && name.starts_with(head)
        && name.ends_with(tail)
}

/// Whether `path` is the declared `file` itself, a file directly in it, or a name its `*` takes: the rule a `file.changed` is matched by.
/// [`FileIndex`] answers the same question by lookup; this is the one-pair rule it is tested against.
pub fn declares(file: &std::path::Path, path: &str) -> bool {
    DECLARES_CALLS.with(|c| c.set(c.get() + 1));
    let path = std::path::Path::new(path);
    if is_pattern(file) {
        return names(file, path);
    }
    path == file || path.parent() == Some(file)
}

/// Declared paths, each with what its declarer attached, found by lookup: a path is covered by the
/// entries declaring it or its parent, the same answer [`declares`] gives per pair.
#[derive(Clone, Debug)]
pub struct FileIndex<T = ()> {
    by_path: std::collections::HashMap<std::path::PathBuf, Vec<(std::path::PathBuf, T)>>,
    /// The entries whose name holds a `*`, by the directory they are in.
    by_pattern: std::collections::HashMap<std::path::PathBuf, Vec<(std::path::PathBuf, T)>>,
}

impl<T> FileIndex<T> {
    pub fn new(entries: impl IntoIterator<Item = (std::path::PathBuf, T)>) -> Self {
        let mut by_path: std::collections::HashMap<_, Vec<_>> = std::collections::HashMap::new();
        let mut by_pattern: std::collections::HashMap<_, Vec<_>> = std::collections::HashMap::new();
        for (file, t) in entries {
            match file.parent().filter(|_| is_pattern(&file)) {
                Some(dir) => by_pattern
                    .entry(dir.to_path_buf())
                    .or_default()
                    .push((file, t)),
                None => by_path.entry(file.clone()).or_default().push((file, t)),
            }
        }
        FileIndex {
            by_path,
            by_pattern,
        }
    }

    /// The declared entries covering `path`: those declaring it, then its parent, then a pattern taking its name.
    pub fn matches<'a>(&'a self, path: &str) -> impl Iterator<Item = (&'a std::path::Path, &'a T)> {
        let path = std::path::Path::new(path);
        let own = self.by_path.get(path);
        let parent = path.parent().and_then(|p| self.by_path.get(p));
        let patterned = path
            .parent()
            .and_then(|p| self.by_pattern.get(p))
            .into_iter()
            .flatten();
        let asked = path.to_path_buf();
        let patterned = patterned.filter(move |(f, _)| names(f, &asked));
        own.into_iter()
            .chain(parent)
            .flatten()
            .chain(patterned)
            .map(|(f, t)| (f.as_path(), t))
    }
}

impl FileIndex {
    pub fn of(files: impl IntoIterator<Item = std::path::PathBuf>) -> Self {
        Self::new(files.into_iter().map(|f| (f, ())))
    }

    pub fn covers(&self, path: &str) -> bool {
        self.matches(path).next().is_some()
    }
}

impl FileChanged {
    pub fn kind(&self) -> EventKind {
        EventKind::new(
            FILE_CHANGED,
            &serde_json::to_string(self).unwrap_or_default(),
        )
    }

    pub fn submit(&self) -> crate::host::Submit {
        crate::host::Submit::new(
            &format!("{FILE_STREAM}/{}", self.seq),
            FILE_STREAM,
            self.kind(),
        )
    }

    pub fn parse(body: &str) -> Option<Self> {
        serde_json::from_str(body).ok()
    }
}

/// The Margin reader's change feed: what its answers and its silences submit. Memory-only like
/// [`STORE_CHANGED`]: the resume point on disk, not the journal, is what a restart reads.
pub const MARGIN_STREAM: &str = "margin.changed";
pub const MARGIN_CHANGED: EventKindTag = "margin.changed";
pub const MARGIN_UNREACHABLE: EventKindTag = "margin.unreachable";

/// Whether Tailscale Funnel forwards the webhook path to the `forge.changed` listener, as `tailscaled`'s own notifications last said.
/// Memory-only: the source says the state again at every start.
pub const FUNNEL_STREAM: &str = "funnel.state";
pub const FUNNEL_STATE: EventKindTag = "funnel.state";

/// The body of a [`FUNNEL_STATE`] event, as JSON.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FunnelState {
    pub forwarding: bool,
    /// The read of `tailscaled` did not finish, so nothing about Funnel was observed; `forwarding` is false and `why` says why.
    pub unknown: bool,
    /// Why Funnel is not forwarding, or why it could not be told; empty while it is.
    pub why: String,
    /// Why the listener is dormant although deliveries are expected (`spira_config::funnel::dormancy`); empty otherwise.
    #[serde(default)]
    pub dormant: String,
}

impl FunnelState {
    pub fn could_not_tell(why: impl Into<String>) -> Self {
        FunnelState {
            forwarding: false,
            unknown: true,
            why: why.into(),
            dormant: String::new(),
        }
    }

    pub fn kind(&self) -> EventKind {
        EventKind::new(
            FUNNEL_STATE,
            &serde_json::to_string(self).unwrap_or_default(),
        )
    }

    pub fn parse(body: &str) -> Option<Self> {
        serde_json::from_str(body).ok()
    }
}

/// A message on a broker topic some task declared. Memory-only: the broker keeps the retained value and says it again on every subscribe.
pub const TOPIC_STREAM: &str = "topic.changed";
pub const TOPIC_CHANGED: EventKindTag = "topic.changed";

/// The body of a [`TOPIC_CHANGED`] event, as JSON.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicChanged {
    pub topic: String,
    /// Empty when the publisher cleared the topic.
    pub payload: String,
}

/// What a run's `Ctx::delivered` carries for each message a `Wake::topics` task is woken by: this, then the [`TopicChanged`] body.
pub const TOPIC_PREFIX: &str = "topic:";

impl TopicChanged {
    pub fn kind(&self) -> EventKind {
        EventKind::new(
            TOPIC_CHANGED,
            &serde_json::to_string(self).unwrap_or_default(),
        )
    }

    pub fn parse(body: &str) -> Option<Self> {
        serde_json::from_str(body).ok()
    }

    pub fn delivery(&self) -> String {
        format!("{TOPIC_PREFIX}{}", self.kind().body)
    }

    pub fn from_delivery(entry: &str) -> Option<Self> {
        entry.strip_prefix(TOPIC_PREFIX).and_then(Self::parse)
    }
}

/// Whether the broker is subscribed to, said by the `topic.changed` source when it changes. Memory-only.
pub const TOPIC_FEED: EventKindTag = "topic.feed";

/// The body of a [`TOPIC_FEED`] event, as JSON.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicFeed {
    pub up: bool,
    /// Why the broker is not subscribed to; empty while it is.
    pub why: String,
}

impl TopicFeed {
    pub fn kind(&self) -> EventKind {
        EventKind::new(TOPIC_FEED, &serde_json::to_string(self).unwrap_or_default())
    }

    pub fn parse(body: &str) -> Option<Self> {
        serde_json::from_str(body).ok()
    }
}

/// Whether an event of this tag is memory-only: never journaled, and lost with the process.
pub fn memory_only_tag(tag: &str) -> bool {
    [
        SCHEDULER_LOOK,
        SCHEDULER_LEASE,
        STORE_CHANGED,
        FILE_CHANGED,
        MARGIN_CHANGED,
        MARGIN_UNREACHABLE,
        FUNNEL_STATE,
        TOPIC_CHANGED,
        TOPIC_FEED,
    ]
    .contains(&tag)
}

/// Where a run that found work on the sweep alone is reported, memory-only.
pub const WAKE_AUDIT_STREAM: &str = "watch.wake-audit";
pub const WAKE_SWEEP_FOUND: EventKindTag = "wake.sweep_found";

/// The body of a [`WAKE_SWEEP_FOUND`] event, as JSON.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SweepFound {
    pub task: String,
    pub count: u64,
    pub rev: u64,
    pub reads: Vec<String>,
    /// The source lost a change: the table passed every revision the engine heard.
    pub lost: bool,
    /// Distinct key prefixes heard since the row's previous tick.
    #[serde(default)]
    pub changed: Vec<String>,
}

/// The body of a [`STORE_CHANGED`] event, as JSON.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreChanged {
    /// The revision the in-process copy now holds.
    pub rev: u64,
    /// The distinct keys the applied events named, in answer order; empty on a reload.
    pub keys: Vec<String>,
    /// Every view was read afresh, so any key may have changed.
    pub reload: bool,
    /// The revision the source's previous announced answer ended at; `None` for the first, or when the sender does not say.
    #[serde(default)]
    pub after: Option<u64>,
    /// Keys of `keys` rewritten with nothing any task decides from changed: the revision moved, no task is woken for them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unmoved: Vec<String>,
}

impl StoreChanged {
    pub fn kind(&self) -> EventKind {
        EventKind::new(
            STORE_CHANGED,
            &serde_json::to_string(self).unwrap_or_default(),
        )
    }

    /// The submission for this change, its id keyed by the revision (and apart for a reload).
    pub fn submit(&self) -> crate::host::Submit {
        let id = if self.reload {
            format!("{STORE_STREAM}/reload/{}", self.rev)
        } else {
            format!("{STORE_STREAM}/{}", self.rev)
        };
        crate::host::Submit::new(&id, STORE_STREAM, self.kind())
    }

    pub fn parse(body: &str) -> Option<Self> {
        serde_json::from_str(body).ok()
    }
}

/// An append-only fact owned by one stream. `at` is event time in milliseconds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub id: EventId,
    pub stream: StreamKey,
    pub kind: EventKind,
    pub at: u64,
    pub cause: Option<EventId>,
    pub correlation: CorrelationId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectSpec {
    pub name: String,
    pub input: String,
    pub deadline_ms: u64,
    /// The act's idempotency key within its task (the contract's Act table names it): one
    /// request per `(task, key)` is in flight at a time.
    pub key: String,
}

impl EffectSpec {
    /// An effect requested under the idempotency key its task's Act table names.
    pub fn keyed(
        name: impl Into<String>,
        key: impl Into<String>,
        input: impl Into<String>,
        deadline_ms: u64,
    ) -> Self {
        EffectSpec {
            name: name.into(),
            input: input.into(),
            deadline_ms,
            key: key.into(),
        }
    }

    /// A probe: memory-only and outside single flight, so its key is its name.
    pub fn probe(name: impl Into<String>, input: impl Into<String>, deadline_ms: u64) -> Self {
        let name = name.into();
        EffectSpec {
            key: name.clone(),
            name,
            input: input.into(),
            deadline_ms,
        }
    }
}

/// The body of an [`EMIT_SHADOWED`] event: where the emit would have gone, and what.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowedEmit {
    pub stream: StreamKey,
    pub kind: EventKind,
}

/// `Emit` on a task's own stream is carried across a restart, `Effect` and `Schedule` are kept
/// until answered or fired; every other event lives in the engine's memory only, shipped to the
/// event history and forgotten by a restart. `Note`, `Probe` and `Timer` are not even shipped, so
/// they are for work the next poll repeats anyway, and a handler that must not lose a fact emits it.
pub enum Command {
    Emit(EventKind),
    /// An event on another stream: how one task wakes another. Its id is the causing event's,
    /// the handler, the command's index and the target stream. A halt does not hold it (it is not
    /// an effect); under `Observe` it is recorded as [`EMIT_SHADOWED`] on the handler's own
    /// stream and never delivered.
    EmitTo {
        stream: StreamKey,
        kind: EventKind,
    },
    Effect(EffectSpec),
    Schedule {
        at: u64,
        kind: EventKind,
    },
    Note(EventKind),
    Probe(EffectSpec),
    /// A write whose repeat changes nothing, so it is held in memory as a `Probe` is. Unlike
    /// one it is a write: it runs only where an `Effect` would run now, and is dropped under
    /// `Observe` or a halt that holds its plane, for the next poll to ask again.
    Quiet(EffectSpec),
    /// One pending timer per (stream, tag): arming it again replaces the one waiting.
    Timer {
        at: u64,
        kind: EventKind,
    },
    /// Run this task's tick no later than `at`. The earliest per stream wins and it clears when
    /// the stream's tick dispatches; without a sweep it is ignored.
    Due {
        at: u64,
    },
}

/// How a subscription hands what it heard to its task: a property of the subscription the
/// scheduler holds, never of the source that emitted or the task that decides.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Delivery {
    /// The run is armed as soon as something is heard; what arrives before it runs is one delivery.
    #[default]
    AtOnce,
    /// The run is armed `window_ms` after the first thing heard; everything heard in the window is one delivery.
    Batch { window_ms: u64 },
    /// What is heard is held and wakes nothing; the task's next run for another cause carries it.
    OnDemand,
}

impl Delivery {
    /// How long after the first thing heard the run is armed; `None` when nothing arms it.
    pub fn delay_ms(self) -> Option<u64> {
        match self {
            Delivery::AtOnce => Some(0),
            Delivery::Batch { window_ms } => Some(window_ms),
            Delivery::OnDemand => None,
        }
    }
}

/// One thing a task declares it decides from: a store prefix as written in `Wake::reads`, or a path as written in `Wake::files`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cause {
    Read(&'static str),
    File(std::path::PathBuf),
}

/// What a task declares it decides from, so the engine wakes it on a change rather than a poll.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Wake {
    /// Key prefixes of the store the task reads; a `store.changed` naming one wakes it.
    pub reads: Vec<&'static str>,
    /// Files or directories the task reads; a `file.changed` naming one, or a file directly under one, wakes it.
    pub files: Vec<std::path::PathBuf>,
    /// Files under a declared directory whose change never wakes the task: it writes them itself or decides nothing from them.
    pub ignored: Vec<std::path::PathBuf>,
    /// Entries of `files` whose removal is no change to the task: it reads what arrives there.
    pub arrivals: Vec<std::path::PathBuf>,
    /// Installed units whose end wakes it, heard on `unit/<name>/ran`, which `topics` must also select; a name may be a glob pattern, and `*` is every unit.
    pub units: Vec<String>,
    /// A declared unit's end waits only its delay, never `min_gap_ms` or an effect in flight.
    pub units_past_gap: bool,
    /// Forge kinds whose `forge.changed` wakes it.
    pub forge: Vec<ForgeKind>,
    /// MQTT filters; a `topic.changed` naming a topic one selects wakes it, and the run carries the message.
    pub topics: Vec<String>,
    /// The shortest time between two of its ticks, wake or not.
    pub min_gap_ms: u64,
    /// The period of a task whose duty is a period: its own timer stands. `None` runs no tick because time passed.
    pub period_ms: Option<u64>,
    /// A task that keeps its event wakes and also runs when no tick of any cause has run for this long.
    pub backstop_ms: Option<u64>,
    pub delivery: Delivery,
    /// The keys under `reads` that moved since the task's previous tick are delivered with its run, as `Ctx::delivered` entries.
    pub keys: bool,
    /// Deliveries that differ from `delivery`, one per declared cause.
    pub by_cause: Vec<(Cause, Delivery)>,
}

impl Wake {
    pub fn delivery_of_read(&self, prefix: &str) -> Delivery {
        self.by_cause
            .iter()
            .find(|(c, _)| matches!(c, Cause::Read(p) if *p == prefix))
            .map_or(self.delivery, |(_, d)| *d)
    }

    pub fn delivery_of_file(&self, file: &std::path::Path) -> Delivery {
        self.by_cause
            .iter()
            .find(|(c, _)| matches!(c, Cause::File(f) if f == file))
            .map_or(self.delivery, |(_, d)| *d)
    }

    /// The cause an entry of `by_cause` names that `reads` and `files` do not declare.
    pub fn undeclared_cause(&self) -> Option<&Cause> {
        self.by_cause.iter().map(|(c, _)| c).find(|c| match c {
            Cause::Read(p) => !self.reads.contains(p),
            Cause::File(f) => !self.files.contains(f),
        })
    }

    pub fn on_demand_files(&self) -> Vec<String> {
        self.files
            .iter()
            .filter(|f| self.delivery_of_file(f) == Delivery::OnDemand)
            .map(|f| f.to_string_lossy().into_owned())
            .collect()
    }

    /// The soonest a change to the declared reads arms a run, `None` when every read is on demand.
    pub fn read_delay_ms(&self) -> Option<u64> {
        if self.reads.is_empty() {
            return self.delivery.delay_ms();
        }
        self.reads
            .iter()
            .filter_map(|p| self.delivery_of_read(p).delay_ms())
            .min()
    }
}

/// What a handler may read besides the event: time and randomness, both pinned to the
/// (event, handler) pair so a redelivery sees the same values.
pub struct Ctx {
    now: u64,
    offset: u64,
    delivered: Vec<String>,
    facts: Option<Result<decider::Facts, String>>,
    rng: std::cell::RefCell<SeededRng>,
    wide: Wide,
}

impl Ctx {
    pub fn new(now: u64, seed: u64) -> Self {
        Self::with(now, seed, 0, Wide::default())
    }

    pub fn with(now: u64, seed: u64, offset: u64, wide: Wide) -> Self {
        Ctx {
            now,
            offset,
            delivered: Vec::new(),
            facts: None,
            rng: std::cell::RefCell::new(SeededRng::new(seed)),
            wide,
        }
    }

    /// What the subscriptions heard since the task's previous tick: the files that changed, once each.
    pub fn delivered(&self) -> &[String] {
        &self.delivered
    }

    /// What the scheduler fetched of the facts the task declared: `Err` is why it could not; `None` for a task that declared none.
    pub fn facts(&self) -> Option<&Result<decider::Facts, String>> {
        self.facts.as_ref()
    }

    pub fn with_facts(mut self, facts: Option<Result<decider::Facts, String>>) -> Self {
        self.facts = facts;
        self
    }

    pub fn with_delivered(mut self, delivered: Vec<String>) -> Self {
        self.delivered = delivered;
        self
    }

    /// The place of the event being handled in this process's dispatch order.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// The wide event of this unit of work: add a field with `set`, nothing else.
    pub fn event(&self) -> &Wide {
        &self.wide
    }

    pub(crate) fn into_event(self) -> Wide {
        self.wide
    }

    pub fn now(&self) -> u64 {
        self.now
    }

    pub fn rand_u64(&self) -> u64 {
        self.rng.borrow_mut().next_u64()
    }
}

/// Every event the handlers have seen, per stream, in dispatch order — up to and including
/// the one being handled.
#[derive(Default, Clone, Debug)]
pub struct Projection {
    streams: std::collections::BTreeMap<StreamKey, Vec<Event>>,
    pushed: std::collections::BTreeMap<StreamKey, usize>,
    local: std::collections::BTreeSet<EventId>,
    local_held: std::collections::BTreeMap<StreamKey, usize>,
}

/// Events of one stream a handler is guaranteed to see: the newest `WINDOW`, however long the
/// stream. The view holds up to twice that, trimmed in one move so a push stays cheap.
pub const WINDOW: usize = 1000;

impl Projection {
    pub fn push(&mut self, ev: &Event) {
        *self.pushed.entry(ev.stream.clone()).or_default() += 1;
        let seen = self.streams.entry(ev.stream.clone()).or_default();
        seen.push(ev.clone());
        if seen.len() >= 2 * WINDOW {
            for gone in seen.drain(..seen.len() - WINDOW) {
                if self.local.remove(&gone.id) {
                    *self.local_held.entry(ev.stream.clone()).or_default() -= 1;
                }
            }
        }
    }

    /// Push an event the journal does not hold, then drop the stream's oldest such events past
    /// `keep`, except the newest of each kind (a handler's carried state) and those `protect` names.
    pub fn push_local(&mut self, ev: &Event, keep: usize, protect: impl Fn(&EventId) -> bool) {
        self.push(ev);
        if self.local.insert(ev.id.clone()) {
            *self.local_held.entry(ev.stream.clone()).or_default() += 1;
        }
        let held = self.streams.entry(ev.stream.clone()).or_default();
        let count = self.local_held.entry(ev.stream.clone()).or_default();
        let mut i = 0;
        while *count > keep && i < held.len() {
            let e = &held[i];
            let newest_of_kind = !held[i + 1..]
                .iter()
                .any(|later| later.kind.tag == e.kind.tag && self.local.contains(&later.id));
            if self.local.contains(&e.id) && !newest_of_kind && !protect(&e.id) {
                self.local.remove(&e.id);
                held.remove(i);
                *count -= 1;
            } else {
                i += 1;
            }
        }
    }

    pub fn events(&self, stream: &StreamKey) -> &[Event] {
        self.streams.get(stream).map_or(&[], |v| v.as_slice())
    }

    /// Events pushed over all streams; trimming a stream never lowers it.
    pub fn total(&self) -> usize {
        self.pushed.values().sum()
    }

    /// Events pushed on one stream; trimming never lowers it.
    pub fn pushed(&self, stream: &StreamKey) -> usize {
        self.pushed.get(stream).copied().unwrap_or(0)
    }

    pub fn count(&self, stream: &StreamKey, tag: &str) -> usize {
        self.events(stream)
            .iter()
            .filter(|e| e.kind.tag == tag)
            .count()
    }
}

pub trait Handler: Send + Sync {
    fn interests(&self) -> &[EventKindTag];
    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command>;

    /// An effect's outcome is offered to the handler that requested it and to no other, unless
    /// this says `true`: then every outcome it is interested in is offered to it, whoever asked.
    fn watches_foreign_outcomes(&self) -> bool {
        false
    }
}

/// `Observe` runs a task's probes and records its writes as `effect.shadowed` without running
/// them; `Act` runs both.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Observe,
    Act,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Observe => "observe",
            Mode::Act => "act",
        }
    }
}

/// What a halt does to a task's effects. `Work` (claim, round, land, sweeps) is held while the
/// scheduler is halted; `Signal` (waking a reader, paging, mailing the operator) keeps running,
/// so a stopped world can still reach the operator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Plane {
    #[default]
    Work,
    Signal,
}

impl Plane {
    pub fn as_str(self) -> &'static str {
        match self {
            Plane::Work => "work",
            Plane::Signal => "signal",
        }
    }
}

pub struct Registration {
    pub name: String,
    pub handler: Box<dyn Handler>,
    pub mode: Mode,
    /// The task's plane: `Signal` is shorthand for every one of its effects on the signal plane.
    pub plane: Plane,
    /// The effects on the signal plane whatever the task's plane: those whose only act is to
    /// page, send mail or publish a signal.
    pub signal_effects: Vec<&'static str>,
    /// Every effect the task declares, for `status`; the plane of each is [`Self::plane_of`].
    pub effects: Vec<&'static str>,
    /// How the task's carry is kept: one row per irreducible fact, rather than the whole carry
    /// under one key. `None` keeps the whole carry.
    pub rows: Option<RowCodec>,
    /// The carried state a task has before its first turn, as the JSON its stream would emit.
    pub default_carry: Option<fn() -> Result<String, String>>,
    pub wake: Option<Wake>,
    /// The facts the scheduler fetches before each call of the handler and hands over in [`Ctx::facts`].
    pub facts: Vec<decider::Ask>,
    /// Why the task's own config check refused the resolved values; the task then runs inert.
    pub refused: Option<String>,
    /// An engine check: run by the engine, reported under `checks` in status and never among its tasks.
    pub check: bool,
}

/// A task's carry as keyed rows. `split` names the irreducible facts of a carry body, one row
/// each; a row that stops being named is deleted from the store. `join`
/// is its inverse over the rows a boot finds: whatever it leaves out is rebuilt by the first tick.
#[derive(Clone, Copy)]
pub struct RowCodec {
    pub stream: &'static str,
    /// Other streams the same carry may be emitted on; the newest of them is the one kept.
    pub also: &'static [&'static str],
    pub tag: EventKindTag,
    pub split: fn(&str) -> std::collections::BTreeMap<String, String>,
    pub join: fn(&std::collections::BTreeMap<String, String>) -> String,
}

impl Registration {
    /// In `Act` on the `Work` plane; a service takes the mode of every task from its configured
    /// table and the plane from its task row.
    pub fn new(name: &str, handler: impl Handler + 'static) -> Self {
        Registration {
            name: name.into(),
            handler: Box::new(handler),
            mode: Mode::Act,
            plane: Plane::Work,
            signal_effects: vec![],
            effects: vec![],
            rows: None,
            default_carry: None,
            wake: None,
            facts: vec![],
            refused: None,
            check: false,
        }
    }

    pub fn as_check(mut self) -> Self {
        self.check = true;
        self
    }

    pub fn with_mode(mut self, mode: Mode) -> Self {
        self.mode = mode;
        self
    }

    pub fn with_plane(mut self, plane: Plane) -> Self {
        self.plane = plane;
        self
    }

    /// Adds `names` to the effects on the signal plane.
    pub fn with_signal_effects(mut self, names: &[&'static str]) -> Self {
        for n in names {
            if !self.signal_effects.contains(n) {
                self.signal_effects.push(n);
            }
        }
        self
    }

    /// The effects the task declares, listed in `status` with their planes.
    pub fn with_effects(mut self, names: &[&'static str]) -> Self {
        self.effects = names.to_vec();
        self
    }

    pub fn with_wake(mut self, wake: Wake) -> Self {
        self.wake = Some(wake);
        self
    }

    pub fn with_facts(mut self, facts: &[decider::Ask]) -> Self {
        self.facts = facts.to_vec();
        self
    }

    pub fn with_refused(mut self, refused: Option<String>) -> Self {
        self.refused = refused;
        self
    }

    pub fn with_default_carry(mut self, default_carry: fn() -> Result<String, String>) -> Self {
        self.default_carry = Some(default_carry);
        self
    }

    pub fn with_rows(mut self, rows: RowCodec) -> Self {
        self.rows = Some(rows);
        self
    }

    /// The plane of this task's effect `name`: a halt holds it only on `Work`.
    pub fn plane_of(&self, name: &str) -> Plane {
        if self.plane == Plane::Signal || self.signal_effects.contains(&name) {
            Plane::Signal
        } else {
            Plane::Work
        }
    }
}

/// A [`RowCodec`] over `stream` and `tag` that keeps what `parts` names (see [`crate::rows`]).
#[macro_export]
macro_rules! row_codec {
    ($stream:expr, $tag:expr, $parts:expr) => {
        $crate::event::RowCodec {
            stream: $stream,
            also: &[],
            tag: $tag,
            split: |b| $crate::rows::split(b, $parts),
            join: |r| $crate::rows::join(r, $parts),
        }
    };
}

impl From<EffectSpec> for task_names::Act {
    fn from(spec: EffectSpec) -> Self {
        task_names::Act {
            effect: spec.name,
            key: spec.key,
            input: spec.input,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test_id(t8yl6bz)]
    #[test]
    fn the_index_yields_exactly_the_declared_entries_that_declares_accepts() {
        let declared = ["run/world.halted", "run", "a/b/", "a", "", "rel/f"];
        let paths = [
            "run/world.halted",
            "run/other",
            "run/world.halted/x",
            "run/sub/deep",
            "run/world.halted.tmp",
            "a/b",
            "a/b/",
            "a/b/c",
            "a/b/c/d",
            "x",
            "rel/f",
            "rel/f/g",
            "../run",
            "",
        ];
        let index = FileIndex::of(declared.iter().map(PathBuf::from));
        for path in paths {
            let mut want: Vec<&str> = declared
                .iter()
                .copied()
                .filter(|d| declares(std::path::Path::new(d), path))
                .collect();
            let mut got: Vec<String> = index
                .matches(path)
                .map(|(f, _)| f.to_string_lossy().into_owned())
                .collect();
            want.sort();
            got.sort();
            assert_eq!(got, want, "path {path:?}");
        }
        assert!(
            index.matches("run/world.halted").next().is_some()
                && index.matches("run/world.halted/x").next().is_some(),
            "the matcher must be able to find something"
        );
        assert!(!index.covers("zzz/q/r"));
    }

    #[test_id(tq9zy16)]
    #[test]
    fn a_declared_name_pattern_covers_only_the_names_it_takes_in_its_own_directory() {
        let declared = ["run/hold-*.pid"];
        let index = FileIndex::of(declared.iter().map(PathBuf::from));
        for (path, want) in [
            ("run/hold-x.pid", true),
            ("run/hold-.pid", true),
            ("run/hold-x.lease", false),
            ("run/hold.pid", false),
            ("run/x.pid", false),
            ("run/sub/hold-x.pid", false),
            ("hold-x.pid", false),
            ("run", false),
            ("run/hold-x.pid/y", false),
        ] {
            assert_eq!(
                (
                    index.covers(path),
                    declares(std::path::Path::new(declared[0]), path)
                ),
                (want, want),
                "path {path:?}"
            );
        }
    }

    fn local_event(n: usize, stream: &str, tag: &str) -> Event {
        Event {
            id: EventId(format!("e{n}")),
            stream: StreamKey(stream.into()),
            kind: EventKind::new(tag, ""),
            at: n as u64,
            cause: None,
            correlation: CorrelationId(format!("e{n}")),
        }
    }

    #[test_id(t3264qk)]
    #[test]
    fn local_events_past_the_keep_drop_oldest_first_but_the_newest_of_each_kind_and_the_protected_stay(
    ) {
        let mut p = Projection::default();
        let stream = StreamKey("s".into());
        p.push(&local_event(0, "s", "journaled"));
        p.push_local(&local_event(1, "s", "a"), 2, |_| false);
        p.push_local(&local_event(2, "s", "b"), 2, |_| false);
        for n in 3..8 {
            p.push_local(&local_event(n, "s", "b"), 2, |id| id.0 == "e4");
        }
        let held: Vec<&str> = p.events(&stream).iter().map(|e| e.id.0.as_str()).collect();
        assert_eq!(
            held,
            ["e0", "e1", "e4", "e7"],
            "the journaled event, the newest `a`, the protected one and the newest `b`"
        );
        p.push_local(&local_event(8, "other", "a"), 2, |_| false);
        assert_eq!(
            p.events(&StreamKey("other".into())).len(),
            1,
            "the keep is per stream"
        );
    }
}
