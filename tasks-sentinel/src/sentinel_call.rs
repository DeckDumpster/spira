//! # sentinel-call — contract
//!
//! Pattern P2 of [[scheduler-consolidation-2026-11-03]] (§1 row A `call`). Today: `sentinel --call-only`
//! (`sentinel/src/pass.rs:56`, `call.rs:61`). Paths below are relative to `spira-releases/current/`.
//!
//! **Code vs catalogue.** There is no `sentinel-call` or `dwarf-launch` binary; the call is
//! `systemd-run … dwarf --home <home> <rune>` (`sentinel/src/call.rs:679-702`, `SPIRA_CALL`
//! default `systemd-run`, `cfg.rs:444`), and every dwarf unit carries
//! `ExecStopPost=… sentinel --call-only` (`call.rs:506-515`) — the "sentinel-call" child is that re-entry.
//!
//! ## Tick
//!
//! - Calendar `*-*-* *:*:00` (timer `spira-call-prod.timer`), single-flight. Today single-flight is
//!   the OS flock on `$SPIRA_RUN/call.lock`, waited up to `SPIRA_CALL_LOCK_WAIT` (`call.rs:858-895`,
//!   `cfg.rs:243`); in-process it is the task's own `running` state.
//! - Also woken by: `unit.ran` for any `spira-dwarf-*` unit (replaces the ExecStopPost re-entry,
//!   `call.rs:513`); `sentinel-pass` reaching CHECK 7 (`pass.rs:520`) emits `call.wanted` instead
//!   of running the call body itself.
//!
//! ## Observe — `sentinel-call.observe` (probe, 5 s)
//!
//! Snapshot `{ world, skew, capacity, live_by_rune, ready_by_rune, urgent, express_ready, throttle }`:
//!
//! | Field | Today | Contract source |
//! |---|---|---|
//! | `world` halted/draining | files `$SPIRA_RUN/world.halted`, `world.draining` (`call.rs:188-195`) | `world.state` projection (none exists yet — gap, unverified) |
//! | `skew` | `spira_config::release_skew::skew` (`call.rs:467-485`) | library call, same fn |
//! | `capacity` | `dwarf::capacity::pause_state($SPIRA_RUN/capacity-pause)` (`call.rs:72`, `cfg.rs:466`) | library call into `dwarf::capacity` |
//! | `live_by_rune` | `systemctl --user list-units spira-dwarf-<rune>-*` (`call.rs:211-238`, `pass.rs:624-655`) or pidfiles | `unit.facts` (S6) over prefix `spira-dwarf-` |
//! | `ready_by_rune` | `spira-claim bulk-ready-by-rune` (`call.rs:44-57`), `rune-ready <f>` (`call.rs:317-325`) | spira-claim library: `bulk_ready_by_rune`, `rune_ready` over the S7b ready projection |
//! | `urgent` | `spira-claim urgent <task runes>` (`call.rs:382-402`) | spira-claim library `urgent` |
//! | `express_ready` | `spira-claim rune-exclude` + `ready-count … --express` (`call.rs:349-376`) | spira-claim library `ready_count` |
//! | `throttle` | `$SPIRA_RUN/queue-throttled` stamp (`cfg.rs:471-475`, `call.rs:793`) | file read, woken by `throttle/queue` |
//! | youngest reactive dwarf | pidfile mtimes in `$SPIRA_RUN` (`call.rs:405-428`) | `unit.facts` start times |
//!
//! A failed ready or express answer is `None`, never 0 (`call.rs:314-325`, sp-hh599).
//!
//! ## Decide
//!
//! Pure `decide(carry, snap) -> (carry, Vec<Call>, Option<Preempt>)`, ported from the existing
//! pure helpers: `check7_pool_decision`, `ck7_pool`, `ck7_throttled`, `ck7_fill_cap`
//! (`call.rs:127-173`) plus the gates of `call_rune` (`call.rs:577-675`: world, skew, capacity,
//! fleet ceiling `SPIRA_MAX_LIVE_DWARVES`, elastic hold-back) and the loop of `ck7_call_body` (`call.rs:728-850`). The per-pass time budget
//! (`SPIRA_SENTINEL_PASS_BUDGET_SECS`, `call.rs:773`) becomes moot: decide is O(runes), no IO.
//! Carry: `in_flight: {unit → rune}` (units started, no `unit.ran` yet).
//! Fixtures: the existing `call::tests` table tests (`call.rs:951-1000`) and `tests.rs:593-670`.
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `sentinel-call.unit_start` (`unit.start` of `spira-dwarf-<rune>-<now>` running `dwarf --home <home> <rune>`, props from `call_argv` `call.rs:519-533`) | unit | 10 s (unverified) | unit name | world halted/draining, skew, capacity paused/unknown, rune not on roster, `dwarf` not resolvable (`call.rs:680`) |
//! | `sentinel-call.preempt` (stop youngest reactive dwarf; today `slay.sh --bead` `call.rs:451-462`) | unit (`unit.stop`) | 30 s (unverified) | `(bead, express)` | no reactive dwarf; no task rune can take the slot (`call.rs:439-445`) |
//! | `sentinel-call.preempt_log` (append `lane-preemptions`, `call.rs:459-462`) | host | 1 s | `(bead, express)` | — |
//! | `sentinel-call.metric` (otel `call` event, `call.rs:704`) | host | 1 s | unit name | — |
//!
//! The dwarf session is the long leg: `unit.start` returns at unit creation; `unit.ran` closes it.
//!
//! ## States
//!
//! `idle → observing → deciding → starting → idle`; per started unit `started → running → ran`.
//!
//! | State × event | → |
//! |---|---|
//! | idle × tick / `call.wanted` / `unit.ran(spira-dwarf-*)` | observing |
//! | observing × tick | observing (coalesced; single-flight) |
//! | observing × probe ok | deciding |
//! | observing × probe failed/timed out | idle (no call; logged once) |
//! | deciding × decide → no calls | idle (silent) |
//! | deciding × decide → calls | starting |
//! | starting × all `unit_start` outcomes | idle |
//! | unit started × `unit.start` ok | running (in `in_flight`) |
//! | unit started × `unit.start` failed | ran(failed) — slot not counted |
//! | running × `unit.ran` | ran → removed from `in_flight`, emits `call.wanted` |
//!
//! ## Silence
//!
//! Nothing ready, or every gate closed: the probe only. The gate-refusal log lines of today
//! (`call.rs:189,76,603,651`) become a `Note` only when the refusal reason **changes**.
//!
//! ## Replaces
//!
//! `spira-call-prod.service`/`.timer` and `world guard` ExecStartPre; every dwarf unit's
//! `ExecStopPost=sentinel --call-only`; `call.lock`. Children retired: `spira-claim` ×4 verbs,
//! `systemctl list-units`, `systemd-run`, `slay.sh`. Keys pinned (S10): `SPIRA_RUN`, `SPIRA_MAX_DWARVES`,
//! `SPIRA_MAX_LIVE_DWARVES`, `SPIRA_QUEUE_THROTTLE_OVERRIDE`,
//! `SPIRA_CALL_LOCK_WAIT` (retired), `SPIRA_CALL`, `SPIRA_SYSTEMCTL`, `SPIRA_THROTTLE_STAMP`,
//! `SPIRA_CAPACITY_PAUSE`, `SPIRA_SENTINEL_PASS_BUDGET_SECS` (`cfg.rs:239-247,442-476`), per-rune
//! `RUNE_*` (`call.rs:256,268-272,299-305,520`). The CLI modes `--call`, `--call-argv`, `--world-gate`,
//! `--call-pass` (`pass.rs:84-95`) stay until `dwarf --escape` calls the library.
//!
//! ## The port
//!
//! `decide` is `sentinel::plan::plan` (the sentinel library's pure CHECK 7) over the snapshot.
//! Each call is a `unit.start` through the Units port under the naming rule
//! `spira-run-sentinel_2dcall-<rune>_2d<at>_2d<n>` (`runtime::units::unit_name`), carried in
//! `in_flight` until its `unit.ran` (matched by `UnitRan::key_for`) or until the observe no
//! longer lists it live. The dwarf starts under the properties `call_argv` gave it
//! (`units::dwarf_props`: no time bound, no IO class or weight) as `UnitProps` on the start; its `ExecStopPost` refill (the `--call-only` re-exec) is
//! retired: the refill is the dwarf's own `unit.ran` on this stream, and the minute calendar. `SPIRA_CALL`, `SPIRA_SYSTEMCTL`
//! and `SPIRA_SENTINEL_PASS_BUDGET_SECS` are retired (the port replaces the first two, decide
//! is O(runes)); the throttle stamp and the capacity pause are the paths under `SPIRA_RUN`
//! the binary defaulted them to.
//!
//! ## Reverse
//!
//! Release rollback restores the timer and ExecStopPost; or set the task to `Observe` — every
//! `unit_start` is journaled `effect.shadowed` and the old timer may be re-enabled by hand.
//!

use crate::Host;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use runtime::event::*;
use runtime::units::{self, UnitRan, UnitSpec, UNIT_RAN};
use sentinel::plan;
use serde::{Deserialize, Serialize};
use spira_config::holds::{self, Band, BandRead, Hold, LiftedBy};
use spira_store::lc_call::ThreadReads;

use crate::view_reads;
use task_kernel::shape::{self as kit, Act, Shape};

pub const NAME: &str = "sentinel-call";
pub const STREAM: &str = task_kernel::shape::SENTINEL_CALL_STREAM;
pub const TICK: EventKindTag = "sentinel-call.tick";
pub const STATE: EventKindTag = task_kernel::shape::SENTINEL_CALL_STATE;
/// Emitted by [`super::sentinel_pass`] at CHECK 7 and when a dwarf unit ends; wakes the call.
pub const CALL_WANTED: EventKindTag = task_kernel::shape::CALL_WANTED;
/// A gate's refusal, noted (memory only) when the reason changes.
pub const REFUSED: EventKindTag = "sentinel-call.refused";
pub const OBSERVE: &str = "sentinel-call.observe";
pub const UNIT_START: &str = "sentinel-call.unit_start";
pub const PREEMPT: &str = "sentinel-call.preempt";
pub const PREEMPT_LOG: &str = "sentinel-call.preempt_log";
pub const METRIC: &str = "sentinel-call.metric";
pub const HOLD_LIFT: &str = "sentinel-call.hold_lift";
/// The hold file's write of a [`HOLD_LIFT`], which the host program runs.
pub const HOLD_WRITE: &str = "sentinel-call.hold_write";
/// The prefix every dwarf unit the binary started carries; still counted while any is live.
pub const DWARF_PREFIX: &str = units::DWARF_PREFIX;
/// The shortest time between two passes, and how long after a failure it looks again.
pub const CADENCE_MS: u64 = 60_000;
pub const OBSERVE_DEADLINE_MS: u64 = 5_000;

/// The Act table: each effect and its deadline.
pub const ACTS: &[(&str, u64)] = &[
    (UNIT_START, 10_000),
    (PREEMPT, 30_000),
    (PREEMPT_LOG, 1_000),
    (METRIC, 1_000),
    (HOLD_LIFT, 1_000),
];
/// Hand-offs decide returns as acts that are emitted, not run.
pub const EMITS: &[EventKindTag] = &[];
pub const EFFECTS: &[&str] = &[OBSERVE, UNIT_START, PREEMPT, PREEMPT_LOG, METRIC, HOLD_LIFT];
/// The pinned keys registered in `spira/conf.d`.
pub const KEYS: &[&str] = &[
    "SPIRA_RUN",
    "SPIRA_RUNES",
    "SPIRA_MAX_DWARVES",
    "SPIRA_MAX_LIVE_DWARVES",
    "SPIRA_LIMIT_CPU",
    "SPIRA_LIMIT_MEMORY",
    "SPIRA_LIMIT_NETWORK",
    "SPIRA_QUEUE_THROTTLE_OVERRIDE",
];
/// Keys the contract pins that `spira/conf.d` does not register: none. The five the contract
/// listed are retired or are paths under `SPIRA_RUN` (the module doc, "The port").
pub const UNREGISTERED: &[&str] = &[];

pub const SHAPE: Shape = Shape {
    name: NAME,
    stream: STREAM,
    tick: TICK,
    state: STATE,
    observe: OBSERVE,
    observe_deadline_ms: OBSERVE_DEADLINE_MS,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum World {
    #[default]
    Running,
    Halted,
    Draining,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Capacity {
    #[default]
    Clear,
    Paused,
    Unknown,
}

/// One live dwarf unit, for the youngest-reactive-dwarf preemption.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveUnit {
    pub unit: String,
    pub rune: String,
    pub bead: String,
    pub started_ms: u64,
}

/// A rune's own call settings (`RUNE_SINGLE_FLIGHT`, `RUNE_ELASTIC`, `RUNE_USES`, `RUNE_REACTIVE`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuneCfg {
    pub single_flight: bool,
    pub elastic: bool,
    pub uses: Vec<String>,
    pub reactive: bool,
}

impl Default for RuneCfg {
    /// `rune_get`'s own defaults: a task rune, not single-flight, not elastic.
    fn default() -> Self {
        RuneCfg {
            single_flight: false,
            elastic: false,
            uses: vec![],
            reactive: false,
        }
    }
}

/// One row of `spira-claim urgent`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UrgentBead {
    pub id: String,
    pub p0: bool,
    pub express: bool,
}

/// The observe snapshot. A ready count that could not be read is `None`, never 0 (sp-hh599).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub world: World,
    /// The release skew refusal, when there is one.
    pub skew: Option<String>,
    pub capacity: Capacity,
    /// The pause of each rune that signs in from its own Claude config directory.
    pub capacity_by_rune: BTreeMap<String, Capacity>,
    pub live_by_rune: BTreeMap<String, u32>,
    pub ready_by_rune: BTreeMap<String, Option<u32>>,
    /// The rank of each rune's best ready bead; a rune absent here has none read.
    pub rank_by_rune: BTreeMap<String, plan::Rank>,
    /// `None` when the machine could not answer: the reactive runes yield.
    pub urgent: Option<Vec<UrgentBead>>,
    pub express_ready: Option<u32>,
    pub throttle: bool,
    pub reactive_dwarves: Vec<LiveUnit>,
    /// Every roster rune's live dwarf that a pidfile names, newest first.
    #[serde(default)]
    pub live_dwarves: Vec<LiveUnit>,
    /// The fleet ceiling `SPIRA_MAX_LIVE_DWARVES`, as pinned.
    pub max_live: Option<u32>,
    /// The `build-disk` limit `SPIRA_MAX_DWARVES`, as pinned.
    pub max_dwarves: Option<u32>,
    /// The limits of the other bound classes (`cpu`, `memory`, `network`); an unset one is absent.
    pub class_limits: BTreeMap<String, u32>,
    /// The callable runes in roster order; empty reads the order of `ready_by_rune`.
    pub roster: Vec<String>,
    /// Each rune's call settings; a rune missing here has `RuneCfg::default()`.
    pub runes: BTreeMap<String, RuneCfg>,
    /// Live dwarves of no rune on the roster: they count toward the fleet ceiling only.
    pub other_live: u32,
    /// The units this task started that are still live, by name.
    pub live_units: Vec<String>,
    /// The standing overload holds, oldest first.
    pub holds: Vec<Hold>,
    /// The `host/pressure` band as read while a hold stands; `None` when no read was made.
    pub band: Option<BandRead>,
    /// When the probe read the world; it names the units a call starts.
    pub now_ms: u64,
    /// What the claim answers above were read at; `None` when they may not be reused.
    pub read_at: Option<ReadAt>,
    /// When the first capacity pause among the default and each rune's own ends, in epoch seconds.
    pub capacity_ends_s: Option<i64>,
    /// Milliseconds until the first of: a snooze or deferral ending, a capacity pause ending, a stack-conflict marker aging out of its block.
    pub next_due_in_ms: Option<u64>,
}

/// What the claim answers depend on: while all of it holds, they are what a new read would say.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReadAt {
    /// The in-process copy's revision of lifecycle, readiness and planning.
    pub rev: u64,
    /// The inputs no store change reports ([`local_inputs`]).
    pub local: String,
    /// When the first snooze or deferral among the beads read ends, in epoch seconds.
    pub until_s: Option<i64>,
    /// The reader's [`reader_stamp`]: a new release judges the same rows by other code and runes.
    pub reader: u64,
}

/// One value for this run of the service, taken at its first use.
pub(crate) fn reader_stamp() -> u64 {
    static STAMP: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *STAMP.get_or_init(now_ms)
}

/// The claim answers of one read, carried to the next tick.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Reading {
    pub at: ReadAt,
    pub ready_by_rune: BTreeMap<String, Option<u32>>,
    pub rank_by_rune: BTreeMap<String, plan::Rank>,
    pub urgent: Option<Vec<UrgentBead>>,
    pub express_ready: Option<u32>,
}

impl ReadAt {
    pub(crate) fn holds(&self, rev: u64, local: &str, now_s: i64) -> bool {
        self.holds_for(rev, local, now_s, reader_stamp())
    }

    pub(crate) fn holds_for(&self, rev: u64, local: &str, now_s: i64, reader: u64) -> bool {
        self.rev == rev
            && self.local == local
            && self.reader == reader
            && self.until_s.is_none_or(|t| now_s < t)
    }
}

impl Reading {
    fn holds(&self, rev: u64, local: &str, now_s: i64) -> bool {
        self.at.holds(rev, local, now_s)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    #[default]
    Idle,
    Observing,
    Deciding,
    Starting,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    Tick,
    CallWanted,
    /// `unit.ran` for a `spira-dwarf-*` unit this task started.
    UnitRan,
    /// `unit.ran` for a unit this task does not know.
    UnitRanForeign,
    ProbeOk,
    ProbeFailed,
    NoCalls,
    Calls,
    AllStarted,
}

/// `state × event → state`, from the contract's States table.
pub static TABLE: &[(State, Trigger, State)] = &[
    (State::Idle, Trigger::Tick, State::Observing),
    (State::Idle, Trigger::CallWanted, State::Observing),
    (State::Idle, Trigger::UnitRan, State::Observing),
    (State::Idle, Trigger::UnitRanForeign, State::Idle),
    (State::Observing, Trigger::Tick, State::Observing),
    (State::Observing, Trigger::ProbeOk, State::Deciding),
    (State::Observing, Trigger::ProbeFailed, State::Idle),
    (State::Deciding, Trigger::NoCalls, State::Idle),
    (State::Deciding, Trigger::Calls, State::Starting),
    (State::Starting, Trigger::AllStarted, State::Idle),
];

/// One started dwarf unit's own leg.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Leg {
    Started,
    Running,
    Ran,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LegTrigger {
    StartOk,
    StartFailed,
    UnitRan,
}

pub static LEG_TABLE: &[(Leg, LegTrigger, Leg)] = &[
    (Leg::Started, LegTrigger::StartOk, Leg::Running),
    (Leg::Started, LegTrigger::StartFailed, Leg::Ran),
    (Leg::Running, LegTrigger::UnitRan, Leg::Ran),
];

/// Carried between ticks: the machine and every unit started with no
/// `unit.ran` yet (unit name → rune); `refusal` is the last gate reason noted, so a refusal is
/// noted only when it changes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub state: State,
    pub in_flight: BTreeMap<String, String>,
    pub refusal: Option<String>,
    /// Since when a task slot has been open on every pass; `None` while none is.
    pub room_since_ms: Option<u64>,
    /// When the scheduler last judged the room. Not in [`ROW_PARTS`]: it moves every pass.
    pub room_at_ms: Option<u64>,
    /// Each bound class as the last pass left it, for `scheduler bound`; `None` before the first pass.
    pub bound: Option<Vec<plan::Bound>>,
    /// The overload holds still standing after the last pass, for `scheduler holds`.
    pub holds: Vec<Hold>,
    /// The limit that bound task work on the last pass.
    pub task_limit: Option<plan::TaskLimit>,
    /// Each rune that ended the last pass with ready work and no call, with why; `None` before the first pass.
    pub uncalled: Option<BTreeMap<String, String>>,
    /// Why the last pass left a planned rune uncalled for want of a slot.
    pub slot_refusal: Option<String>,
    pub reading: Option<Reading>,
    /// The answer to the last builder start, kept apart from the engine's per-task last failure,
    /// which a later effect's failure replaces.
    #[serde(default)]
    pub last_start: Option<LastStart>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastStart {
    pub unit: String,
    pub rune: String,
    pub ok: bool,
    pub detail: Option<String>,
    pub at_ms: u64,
}

fn moved<S: Copy + PartialEq + std::fmt::Debug, E: Copy + PartialEq + std::fmt::Debug>(
    table: &[(S, E, S)],
    state: S,
    event: E,
) -> Result<S, String> {
    table
        .iter()
        .find(|(s, e, _)| *s == state && *e == event)
        .map(|(_, _, to)| *to)
        .ok_or_else(|| format!("{NAME}: {event:?} is not a move from state {state:?}"))
}

/// The next state, or a refusal naming the state the event is illegal in.
pub fn step(state: State, event: Trigger) -> Result<State, String> {
    moved(TABLE, state, event)
}

pub fn step_leg(leg: Leg, event: LegTrigger) -> Result<Leg, String> {
    moved(LEG_TABLE, leg, event)
}

/// What the band does to the standing holds: the ones it lifts, the ones that stand, and why the band could not say.
pub fn hold_verdict(snap: &Snapshot) -> (Vec<(Hold, Band)>, Vec<Hold>, Option<String>) {
    match &snap.band {
        Some(BandRead::Band(b)) if b.clear() => (
            snap.holds.iter().map(|h| (h.clone(), b.clone())).collect(),
            vec![],
            None,
        ),
        Some(BandRead::Band(_)) => (vec![], snap.holds.clone(), None),
        Some(BandRead::Unreadable(why)) => (vec![], snap.holds.clone(), Some(why.clone())),
        None => (
            vec![],
            snap.holds.clone(),
            (!snap.holds.is_empty()).then(|| "host/pressure was not read".to_string()),
        ),
    }
}

/// The world `sentinel::plan` reads, from the snapshot.
pub fn call_world(snap: &Snapshot) -> plan::CallWorld {
    let (_, standing, band_unread) = hold_verdict(snap);
    let roster: Vec<String> = if snap.roster.is_empty() {
        snap.ready_by_rune.keys().cloned().collect()
    } else {
        snap.roster.clone()
    };
    let (mut task, mut reactive) = (vec![], vec![]);
    for name in roster {
        let cfg = snap.runes.get(&name).cloned().unwrap_or_default();
        let rune = plan::Rune {
            live: i64::from(snap.live_by_rune.get(&name).copied().unwrap_or(0)),
            ready: snap
                .ready_by_rune
                .get(&name)
                .copied()
                .flatten()
                .map(i64::from),
            rank: snap.rank_by_rune.get(&name).copied(),
            single_flight: cfg.single_flight,
            elastic: cfg.elastic,
            uses: cfg.uses,
            reactive: cfg.reactive,
            name,
        };
        if rune.reactive {
            reactive.push(rune);
        } else {
            task.push(rune);
        }
    }
    plan::CallWorld {
        world: match snap.world {
            World::Running => plan::World::Running,
            World::Halted => plan::World::Halted,
            World::Draining => plan::World::Draining,
        },
        skew: snap.skew.clone(),
        capacity: plan_capacity(snap.capacity),
        capacity_by_rune: snap
            .capacity_by_rune
            .iter()
            .map(|(r, c)| (r.clone(), plan_capacity(*c)))
            .collect(),
        task,
        reactive,
        other_live: i64::from(snap.other_live),
        limits: snap
            .max_dwarves
            .map(|n| (plan::BUILD_DISK.to_string(), n))
            .into_iter()
            .chain(snap.class_limits.iter().map(|(c, n)| (c.clone(), *n)))
            .map(|(c, n)| (c, i64::from(n)))
            .collect(),
        max_live_dwarves: snap.max_live.map(i64::from),
        throttled: snap.throttle,
        express_ready: snap.express_ready.map(|n| n > 0),
        urgent: snap.urgent.as_ref().map(|u| {
            u.iter()
                .map(|b| plan::Urgent {
                    id: b.id.clone(),
                    p0: b.p0,
                    express: b.express,
                })
                .collect()
        }),
        reactive_dwarves: snap
            .reactive_dwarves
            .iter()
            .map(|d| plan::ReactiveDwarf {
                rune: d.rune.clone(),
                bead: d.bead.clone(),
                started_ms: d.started_ms,
            })
            .collect(),
        live_dwarves: snap
            .live_dwarves
            .iter()
            .map(|d| plan::LiveDwarf {
                rune: d.rune.clone(),
                bead: d.bead.clone(),
            })
            .collect(),
        holds: standing
            .into_iter()
            .map(|h| plan::SlotHold {
                id: h.id,
                bead: h.bead,
            })
            .collect(),
        band_unread,
    }
}

fn plan_capacity(c: Capacity) -> plan::Capacity {
    match c {
        Capacity::Clear => plan::Capacity::Open,
        Capacity::Paused => plan::Capacity::Paused,
        Capacity::Unknown => plan::Capacity::Unknown,
    }
}

/// What a `unit_start` act asks the runner to start.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Start {
    pub rune: String,
    pub key: String,
    pub require_express: bool,
}

/// What a `preempt` act asks the runner to stop, and its log line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preempt {
    pub rune: String,
    pub bead: String,
    pub express: String,
    pub at_ms: u64,
}

/// What a `hold_lift` act lifts a hold on: the band that cleared, and when.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HoldLift {
    pub id: String,
    pub band: Band,
    pub at_ms: u64,
}

/// The calls (`unit_start` per rune) and at most one preemption, from the snapshot alone.
pub fn decide(carry: &Carry, snap: &Snapshot) -> (Carry, Vec<Act>) {
    let p = plan::plan(&call_world(snap));
    let mut next = carry.clone();
    next.state = State::Idle;
    next.in_flight
        .retain(|unit, _| snap.live_units.contains(unit));
    next.refusal = p.refusal.clone();
    next.room_since_ms = if p.task_room == Some(0) {
        None
    } else {
        carry.room_since_ms.or(Some(snap.now_ms))
    };
    next.room_at_ms = Some(snap.now_ms);
    next.bound = Some(p.bound.clone());
    next.holds = hold_verdict(snap).1;
    next.task_limit = p.task_limit.clone();
    next.uncalled = Some(p.uncalled.clone());
    next.slot_refusal = p.slot_refusal.clone();
    next.reading = snap.read_at.clone().map(|at| Reading {
        at,
        ready_by_rune: snap.ready_by_rune.clone(),
        rank_by_rune: snap.rank_by_rune.clone(),
        urgent: snap.urgent.clone(),
        express_ready: snap.express_ready,
    });
    let mut acts = vec![];
    for (hold, band) in hold_verdict(snap).0 {
        let input = serde_json::to_string(&HoldLift {
            id: hold.id.clone(),
            band,
            at_ms: snap.now_ms,
        })
        .unwrap_or_default();
        acts.push(Act::new(HOLD_LIFT, &hold.id).with_input(input));
    }
    if let Some(x) = &p.preempt {
        let key = format!("{}:{}", x.bead, x.express);
        let input = serde_json::to_string(&Preempt {
            rune: x.rune.clone(),
            bead: x.bead.clone(),
            express: x.express.clone(),
            at_ms: snap.now_ms,
        })
        .unwrap_or_default();
        acts.push(Act::new(PREEMPT, &key).with_input(&input));
        acts.push(Act::new(PREEMPT_LOG, &key).with_input(input));
    }
    for (n, c) in p.calls.iter().enumerate() {
        let key = format!("{}-{}-{n}", c.rune, snap.now_ms);
        let Ok(unit) = units::unit_name(NAME, &key) else {
            continue;
        };
        next.in_flight.insert(unit.clone(), c.rune.clone());
        let start = Start {
            rune: c.rune.clone(),
            key,
            require_express: c.require_express,
        };
        acts.push(
            Act::new(UNIT_START, unit)
                .with_input(serde_json::to_string(&start).unwrap_or_default()),
        );
    }
    (next, acts)
}

/// The observe probe's input: the carry (which T3 reads back) and the pinned config the probe
/// reads the world with.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ObserveIn {
    #[serde(flatten)]
    pub carry: Carry,
    #[serde(default)]
    pub pinned: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SentinelCall {
    pub pinned: BTreeMap<String, String>,
}

impl SentinelCall {
    pub fn new(pinned: BTreeMap<String, String>) -> Self {
        SentinelCall { pinned }
    }

    pub fn from_settings<S: task_kernel::Settings>(settings: &S) -> Self {
        Self::new(kit::pin(settings, NAME, KEYS))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, kit::Retrying::new(self, &SHAPE, CADENCE_MS))
            .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("sentinel-call/boot", STREAM, EventKind::new(TICK, ""))
    }

    fn observe(&self, carry: &Carry) -> Vec<Command> {
        let input = ObserveIn {
            carry: carry.clone(),
            pinned: self.pinned.clone(),
        };
        kit::on_tick(&SHAPE, serde_json::to_string(&input).unwrap_or_default())
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Field("state"),
    runtime::rows::Part::Field("refusal"),
    runtime::rows::Part::Field("room_since_ms"),
    runtime::rows::Part::Field("bound"),
    runtime::rows::Part::Field("holds"),
    runtime::rows::Part::Field("task_limit"),
    runtime::rows::Part::Field("slot_refusal"),
    runtime::rows::Part::Field("reading"),
    runtime::rows::Part::Field("last_start"),
    runtime::rows::Part::Map {
        name: "in_flight",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "uncalled",
        drop: &[],
    },
];

impl Handler for SentinelCall {
    fn interests(&self) -> &[EventKindTag] {
        &[
            TICK,
            CALL_WANTED,
            UNIT_RAN,
            EFFECT_SUCCEEDED,
            EFFECT_FAILED,
            EFFECT_TIMED_OUT,
        ]
    }

    fn handle(&self, _ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        // Commands land on the event's own stream, so only this task's stream is answered: a
        // `call.wanted` or `unit.ran` routed here wakes the call; elsewhere the minute does.
        if ev.stream.0 != STREAM {
            return vec![];
        }
        let carry: Carry = kit::carry(&SHAPE, view);
        if ev.kind.tag == TICK || ev.kind.tag == CALL_WANTED {
            return self.observe(&carry);
        }
        if let Some(ran) = UnitRan::from_event_kind(&ev.kind) {
            if ran.key_for(NAME).is_none() {
                return vec![];
            }
            let mut next = carry.clone();
            next.in_flight.remove(&ran.handle.name);
            let mut out = kit::commands(&SHAPE, ACTS, EMITS, &carry, &next, vec![]);
            out.extend(self.observe(&next));
            return out;
        }
        // A start lost at a restart may have started: the next observe says what runs.
        if let Some(spec) = task_kernel::answers::answered_spec(view, ev)
            .filter(|s| s.name == UNIT_START && !task_kernel::answers::lost_at_restart(ev))
        {
            let Ok(start) = serde_json::from_str::<Start>(&spec.input) else {
                return vec![];
            };
            let ok = ev.kind.tag == EFFECT_SUCCEEDED;
            let mut next = carry.clone();
            let unit = units::unit_name(NAME, &start.key).ok();
            if let (false, Some(unit)) = (ok, &unit) {
                next.in_flight.remove(unit);
            }
            next.last_start = Some(LastStart {
                unit: unit.unwrap_or_default(),
                rune: start.rune.clone(),
                ok,
                detail: (!ok).then(|| ev.kind.body.clone()),
                at_ms: ev.at,
            });
            let metric = Act::new(METRIC, &start.key).with_input(
                serde_json::json!({"rune": start.rune, "result": if ok { "ok" } else { "failed" }})
                    .to_string(),
            );
            return kit::commands(&SHAPE, ACTS, EMITS, &carry, &next, vec![metric])
                .into_iter()
                .map(|c| match c {
                    Command::Effect(s) if s.name == METRIC => {
                        Command::Probe(EffectSpec::probe(s.name, s.input, s.deadline_ms))
                    }
                    c => c,
                })
                .collect();
        }
        let Some(snap) = kit::observed::<Snapshot>(&SHAPE, view, ev) else {
            return vec![];
        };
        let (next, acts) = decide(&carry, &snap);
        let mut out = kit::commands(&SHAPE, ACTS, EMITS, &carry, &next, acts);
        out.extend(
            snap.next_due_in_ms
                .map(|ms| Command::Due { at: ev.at + ms }),
        );
        if next.refusal != carry.refusal {
            if let Some(why) = &next.refusal {
                out.push(Command::Note(EventKind::new(REFUSED, why)));
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------------------------
// The runners: the world read in-process, and the calls made through the Units port.

fn pinned_num(pinned: &BTreeMap<String, String>, key: &str) -> Option<u32> {
    pinned.get(key).and_then(|v| v.trim().parse().ok())
}

fn run_dir<E: Host>(e: &E, pinned: &BTreeMap<String, String>) -> PathBuf {
    pinned
        .get("SPIRA_RUN")
        .filter(|r| !r.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| e.run_dir().to_path_buf())
}

/// What a spira-claim verb reads from its environment: the pinned keys, then this process's
/// config, then its environment.
fn claim(pinned: &BTreeMap<String, String>, args: &[String]) -> sentinel::claim::Outcome {
    let lookup = |k: &str| {
        pinned
            .get(k)
            .cloned()
            .or_else(|| spira_config::process::cfg(k).ok())
            .or_else(|| std::env::var(k).ok())
    };
    sentinel::claim::dispatch_in(args, &mut std::io::empty(), &lookup)
}

/// Whether an express bead carries `labels` and none of the `rune-exclude` answer's labels.
fn any_express(
    labels: String,
    exclude: sentinel::claim::Outcome,
    count: impl FnOnce(&[String]) -> sentinel::claim::Outcome,
) -> Result<bool, String> {
    // A refusal prints nothing, and counting with no exclusions would count everything.
    if exclude.code != 0 {
        return Err(format!(
            "rune-exclude for {labels}: exit {}: {}",
            exclude.code,
            exclude.err.trim()
        ));
    }
    let n = count(&[
        "ready-count".into(),
        labels.clone(),
        exclude.out.trim().to_string(),
        "--express".into(),
    ]);
    let unread = |why: String| format!("express ready-count for {labels}: {why}: {}", n.err.trim());
    if n.code != 0 {
        return Err(unread(format!("exit {}", n.code)));
    }
    n.out
        .trim()
        .parse::<u64>()
        .map(|c| c > 0)
        .map_err(|e| unread(format!("{:?} is not a count ({e})", n.out)))
}

/// Whether any labelled rune has express work; `None` when none shows any and one could not be read.
fn express_waiting(
    parts: Vec<(String, sentinel::claim::Outcome)>,
    mut count: impl FnMut(&[String]) -> sentinel::claim::Outcome,
) -> Option<u32> {
    let mut unread = false;
    for (labels, ex) in parts {
        match any_express(labels, ex, &mut count) {
            Ok(true) => return Some(1),
            Ok(false) => {}
            Err(why) => {
                eprintln!("CHECK7 CLAIM-ERROR: {why} — not counted as no express work");
                unread = true;
            }
        }
    }
    (!unread).then_some(0)
}

fn world_of(run: &Path) -> World {
    if run.join("world.halted").is_file() {
        World::Halted
    } else if run.join("world.draining").is_file() {
        World::Draining
    } else {
        World::Running
    }
}

fn skew() -> Option<String> {
    let own = std::env::var(spira_config::RELEASE_ENV)
        .ok()
        .filter(|r| !r.is_empty())?;
    spira_config::release_skew::skew(Path::new(&own)).map(|s| s.describe())
}

fn capacity_of(run: &Path, now_s: i64) -> Capacity {
    capacity_of_dirs(run, "", &[], now_s)
}

/// Each of `runes` that signs in from its own Claude config directories, with them in list order. A
/// config that cannot be read names none: dwarf refuses the session itself then, so the default
/// pause is all that is left to gate on.
fn own_dirs<'a>(runes: impl IntoIterator<Item = &'a String>) -> BTreeMap<String, Vec<PathBuf>> {
    let Some(doc) = spira_config::process::spec()
        .ok()
        .and_then(|spec| spira_config::load(Path::new(&spec)).ok())
    else {
        return BTreeMap::new();
    };
    runes
        .into_iter()
        .filter_map(|r| {
            Some((r.clone(), doc.persona.get(r)?.claude_config_dirs()))
                .filter(|(_, d)| !d.is_empty())
        })
        .collect()
}

/// When the pause of `rune` (the default pause for an empty name) ends, in epoch seconds, while one is in force.
fn capacity_ends(run: &Path, rune: &str, dirs: &[PathBuf], now_s: i64) -> Option<i64> {
    match sentinel::capacity::rune_pause_state(&run.join("capacity-pause"), rune, dirs, now_s) {
        sentinel::capacity::PauseState::Paused { until, .. } => Some(until).filter(|u| *u > now_s),
        _ => None,
    }
}

fn capacity_of_dirs(run: &Path, rune: &str, dirs: &[PathBuf], now_s: i64) -> Capacity {
    match sentinel::capacity::rune_pause_state(&run.join("capacity-pause"), rune, dirs, now_s) {
        sentinel::capacity::PauseState::Open => Capacity::Clear,
        sentinel::capacity::PauseState::Paused { .. } => Capacity::Paused,
        sentinel::capacity::PauseState::Unknown => Capacity::Unknown,
    }
}

/// The pause of the account `rune` signs in on: its own when it has its own directories, paused
/// only when every one is.
fn capacity_of_rune(run: &Path, rune: &str, now_s: i64) -> Capacity {
    match own_dirs([&rune.to_string()]).remove(rune) {
        Some(dirs) => capacity_of_dirs(run, rune, &dirs, now_s),
        None => capacity_of(run, now_s),
    }
}

/// The rune a unit this task started was called for: its key is `<rune>-<at>-<n>`.
fn rune_of_key(key: &str) -> Option<String> {
    key.rsplitn(3, '-').nth(2).map(str::to_string)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// The live dwarf fleet as the fleet ceiling counts it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fleet {
    pub live_by_rune: BTreeMap<String, u32>,
    /// Live dwarves of no rune on the roster.
    pub other_live: u32,
    /// The live units this task started, by name.
    pub live_units: Vec<String>,
}

impl Fleet {
    /// Every live dwarf, on the roster or not: what `SPIRA_MAX_LIVE_DWARVES` bounds.
    pub fn total(&self) -> u32 {
        self.live_by_rune.values().sum::<u32>() + self.other_live
    }
}

/// The live dwarves the unit manager lists, by rune: the units this task started (their key
/// names the rune) and the `spira-dwarf-*` units started by name (`rune_name` gives each rune's
/// `RUNE_NAME`, the name their units carry). The set and the liveness rule are
/// `runtime::units::{dwarf_globs, is_live_dwarf}`, the ones dwarves.sh counts by (sp-bpnmzg:
/// listing `spira-run-sentinel-call-*` unescaped matched none of this task's own units, so
/// the ceiling never bound on them).
pub fn fleet(
    unitp: &dyn units::Units,
    roster: &[String],
    rune_name: &dyn Fn(&str) -> String,
) -> Result<Fleet, String> {
    let mut fleet = Fleet::default();
    let mut seen = std::collections::BTreeSet::new();
    for glob in units::dwarf_globs() {
        for (name, state) in unitp.live_states(&glob).map_err(|e| e.to_string())? {
            if !units::is_live_dwarf(&name, state) || !seen.insert(name.clone()) {
                continue;
            }
            let ran = UnitRan {
                handle: units::UnitHandle::named(&name),
                exit: units::Exit::Unknown,
                duration_ms: 0,
            };
            let rune = match ran.key_for(NAME) {
                Some(key) => {
                    fleet.live_units.push(name.clone());
                    rune_of_key(&key).filter(|r| roster.contains(r))
                }
                None => {
                    let rest = name.trim_start_matches(DWARF_PREFIX);
                    roster
                        .iter()
                        .find(|f| rest.starts_with(&format!("{}-", rune_name(f))))
                        .cloned()
                }
            };
            match rune {
                Some(r) => *fleet.live_by_rune.entry(r).or_default() += 1,
                None => fleet.other_live += 1,
            }
        }
    }
    Ok(fleet)
}

/// Everything an observe reads before the claim answers, and the key of the inputs they turn on.
#[derive(Clone)]
pub(crate) struct Gathered {
    pub run: PathBuf,
    pub roster: Vec<String>,
    pub task: Vec<String>,
    pub express_parts: Vec<(String, sentinel::claim::Outcome)>,
    pub snap: Snapshot,
    pub snap_ms: u64,
    pub local: String,
    /// Whether a stack-conflict marker exists, so one can age out.
    marked: bool,
    /// When the first marker stops blocking, in epoch milliseconds.
    marker_ends_ms: Option<u64>,
}

impl Gathered {
    fn at(&self, now_ms: u64) -> Gathered {
        Gathered {
            snap: Snapshot {
                now_ms,
                ..self.snap.clone()
            },
            snap_ms: now_ms,
            ..self.clone()
        }
    }

    /// Whether the answers stand while no input moves: nothing is live, whose end no file reports,
    /// and no exclusion is full or unread.
    fn stands_unmoved(&self) -> bool {
        let s = &self.snap;
        s.holds.is_empty()
            && s.live_dwarves.is_empty()
            && s.live_units.is_empty()
            && s.live_by_rune.is_empty()
            && s.other_live == 0
            && self
                .express_parts
                .iter()
                .all(|(_, o)| o.code == 0 && !o.out.contains("repo:"))
    }
}

struct HeldGather {
    stamp: u64,
    until_ms: u64,
    gathered: Gathered,
}

static HELD_GATHER: std::sync::Mutex<Option<HeldGather>> = std::sync::Mutex::new(None);
static GATHERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many times the inputs were read in full, for a test to tell a read from a held answer.
pub fn gathers_run() -> u64 {
    GATHERS.load(std::sync::atomic::Ordering::SeqCst)
}

/// The key of everything [`gather_fresh`] reads, taken from stats, directory listings and the
/// unit-move counter, never from a file's content; and whether a holder record exists, whose
/// liveness no file reports.
fn input_stamp<E: Host>(
    e: &E,
    pinned: &BTreeMap<String, String>,
    run: &Path,
    home: &Path,
) -> (u64, bool) {
    use cockpit_collect::probes::inputs::Inputs;
    let mut i = Inputs::bare();
    i.value(
        e.units()
            .map(|u| u as *const dyn runtime::units::Units as *const () as usize),
    );
    i.value(pinned);
    i.value(run);
    for layer in spira_config::process::spec().unwrap_or_default().split(':') {
        i.file(Path::new(layer));
    }
    i.tree(&spira_config::runes::runes_dir(home), 1);
    for name in [
        "world.halted",
        "world.draining",
        "capacity-pause",
        "capacity-pause.d",
        "worktree",
    ] {
        i.tree(&run.join(name), if name == "worktree" { 2 } else { 1 });
    }
    i.tree(&spira_config::scoped_stop::dir(run), 1);
    i.tree(&holds::dir(run), 2);
    i.file(&holds::band_path(run));
    i.tree(&run.join(spira_config::stack_conflict::DIR), 1);
    let mut held: Vec<PathBuf> = std::fs::read_dir(run)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with("dwarf-") || n.starts_with("hold-"))
        })
        .map(|e| e.path())
        .collect();
    held.sort();
    let holders = held.iter().any(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("hold-"))
    });
    for path in held {
        i.file(&path);
    }
    for base in spira_config::build_dir::configured_bases() {
        i.tree(&base, 2);
    }
    i.units(60);
    (i.key(0).digest, holders)
}

fn gather<E: Host>(e: &E, pinned: &BTreeMap<String, String>) -> Result<Gathered, String> {
    let run = run_dir(e, pinned);
    let home = spira_config::resolve::locate_home_for_process()?;
    let (stamp, holders) = input_stamp(e, pinned, &run, &home);
    let now = now_ms();
    if let Some(held) = HELD_GATHER
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .filter(|h| h.stamp == stamp && now < h.until_ms)
    {
        return Ok(held.gathered.at(now));
    }
    let gathered = gather_fresh(e, pinned)?;
    let until_ms = [
        gathered.snap.capacity_ends_s.map(|s| (s * 1000) as u64),
        gathered.marker_ends_ms,
    ]
    .into_iter()
    .flatten()
    .min()
    .unwrap_or(u64::MAX);
    *HELD_GATHER.lock().unwrap_or_else(|p| p.into_inner()) =
        (!holders && gathered.stands_unmoved()).then(|| HeldGather {
            stamp,
            until_ms,
            gathered: gathered.clone(),
        });
    Ok(gathered)
}

fn gather_fresh<E: Host>(e: &E, pinned: &BTreeMap<String, String>) -> Result<Gathered, String> {
    GATHERS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let run = run_dir(e, pinned);
    let home = spira_config::resolve::locate_home_for_process()?;
    let unitp = e.units().ok_or("no unit manager configured")?;
    let roster_all = spira_config::runes::spira_runes(
        &home,
        pinned
            .get("SPIRA_RUNES")
            .map(String::as_str)
            .filter(|v| !v.is_empty()),
    );
    let get = |f: &str, k: &str, d: &str| spira_config::runes::rune_get(&home, f, k, d);
    let mut uses: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let roster: Vec<String> = roster_all
        .split_whitespace()
        .filter(|f| get(f, "RUNE_CALL", "auto") == "auto" && get(f, "RUNE_ROLE", "task") != "party")
        .filter(|f| match spira_config::runes::rune_uses(&home, f) {
            Ok(u) => {
                uses.insert(f.to_string(), u);
                true
            }
            Err(why) => {
                eprintln!("CHECK7 {why} — not calling");
                false
            }
        })
        .map(str::to_string)
        .collect();
    let runes: BTreeMap<String, RuneCfg> = roster
        .iter()
        .map(|f| {
            let cfg = RuneCfg {
                single_flight: get(f, "RUNE_SINGLE_FLIGHT", "0") == "1",
                elastic: get(f, "RUNE_ELASTIC", "0") == "1",
                uses: uses.remove(f).unwrap_or_default(),
                reactive: get(f, "RUNE_REACTIVE", "0") == "1",
            };
            (f.clone(), cfg)
        })
        .collect();
    let snap_ms = now_ms();
    let dirs = own_dirs(&roster);
    let now_s = (snap_ms / 1000) as i64;
    let capacity_ends_s = std::iter::once(capacity_ends(&run, "", &[], now_s))
        .chain(dirs.iter().map(|(r, d)| capacity_ends(&run, r, d, now_s)))
        .flatten()
        .min();
    let capacity_by_rune = dirs
        .into_iter()
        .map(|(r, d)| (r.clone(), capacity_of_dirs(&run, &r, &d, now_s)))
        .collect();
    let mut snap = Snapshot {
        world: world_of(&run),
        skew: skew(),
        capacity: capacity_of(&run, now_s),
        capacity_by_rune,
        capacity_ends_s,
        roster: roster.clone(),
        runes,
        now_ms: snap_ms,
        ..Snapshot::default()
    };
    snap.max_dwarves = pinned_num(pinned, "SPIRA_MAX_DWARVES");
    snap.max_live = pinned_num(pinned, "SPIRA_MAX_LIVE_DWARVES");
    for (class, key) in [
        ("cpu", "SPIRA_LIMIT_CPU"),
        ("memory", "SPIRA_LIMIT_MEMORY"),
        ("network", "SPIRA_LIMIT_NETWORK"),
    ] {
        if let Some(n) = pinned_num(pinned, key) {
            snap.class_limits.insert(class.to_string(), n);
        }
    }
    let rune_name = |f: &str| get(f, "RUNE_NAME", f);
    let fleet = fleet(unitp, &roster, &rune_name)?;
    (snap.live_by_rune, snap.other_live, snap.live_units) =
        (fleet.live_by_rune, fleet.other_live, fleet.live_units);
    let task: Vec<String> = roster
        .iter()
        .filter(|f| !snap.runes[*f].reactive)
        .cloned()
        .collect();
    // Each labelled task rune with its exclusions, which read rune files and build folders only.
    let express_parts: Vec<(String, sentinel::claim::Outcome)> = task
        .iter()
        .filter_map(|f| {
            let p = spira_config::runes::rune_predicate(&home, f)
                .ok()
                .filter(|p| !p.labels.is_empty())?;
            Some((
                p.labels,
                claim(
                    pinned,
                    &["rune-exclude".into(), f.clone(), p.exclude_labels],
                ),
            ))
        })
        .collect();
    scan_pidfiles(&run, &mut snap, &rune_name);
    snap.holds = holds::standing(&run)?;
    snap.band = (!snap.holds.is_empty()).then(|| holds::read_band(&run));
    let local = local_inputs(&run, &snap, &express_parts);
    let markers: Vec<u64> = spira_config::stack_conflict::marked(&run)
        .into_iter()
        .filter_map(|id| spira_config::stack_conflict::age(&run, &id))
        .filter_map(|age| spira_config::stack_conflict::MAX_AGE.checked_sub(age))
        .map(|left| left.as_millis() as u64)
        .collect();
    let (marked, marker_ends_ms) = (
        !markers.is_empty(),
        markers.into_iter().min().map(|left| snap_ms + left),
    );
    Ok(Gathered {
        run,
        roster,
        task,
        express_parts,
        snap,
        snap_ms,
        local,
        marked,
        marker_ends_ms,
    })
}

/// The key of the inputs the claim reads turn on that no store change reports.
pub fn local_key<E: Host>(e: &E, pinned: &BTreeMap<String, String>) -> Result<String, String> {
    gather(e, pinned).map(|g| g.local)
}

/// `sentinel-call.observe`: the world, the fleet, the runes and the machine's ready counts.
pub fn observe<E: Host>(e: &E, input: &str) -> Result<String, String> {
    let req: ObserveIn = serde_json::from_str(input).unwrap_or_default();
    let pinned = &req.pinned;
    let Gathered {
        run,
        roster,
        task,
        express_parts,
        mut snap,
        snap_ms,
        local,
        marked,
        ..
    } = gather(e, pinned)?;
    // Taken before the reads, so a change that lands during them is read again.
    let rev = store_view::shared().and_then(|v| v.claim_rev());
    let now_s = (snap_ms / 1000) as i64;
    match req
        .carry
        .reading
        .as_ref()
        .filter(|r| rev.is_some_and(|rev| r.holds(rev, &local, now_s)))
    {
        Some(r) => {
            (snap.ready_by_rune, snap.urgent, snap.express_ready) =
                (r.ready_by_rune.clone(), r.urgent.clone(), r.express_ready);
            snap.rank_by_rune = r.rank_by_rune.clone();
            snap.read_at = Some(r.at.clone());
        }
        None => {
            // The held view answers only after a store change, which ends what it held. A change
            // in the local inputs alone ends nothing there, so that read goes to the store.
            let moved =
                rev.is_some_and(|rev| req.carry.reading.as_ref().is_some_and(|r| r.at.rev != rev));
            let _held_reads = moved.then(|| ThreadReads::begin(view_reads::from_view));
            let _one_view = sentinel::claim::TickView::begin();
            let published = read_claims(pinned, &roster, &task, express_parts, &mut snap);
            let reusable = answered(published, &snap);
            snap.read_at = rev.filter(|_| reusable).map(|rev| ReadAt {
                rev,
                local,
                until_s: sentinel::claim::TickView::next_due(now_s),
                reader: reader_stamp(),
            });
        }
    }
    snap.throttle = plan::ck7_throttled(
        run.join("queue-throttled").is_file(),
        pinned
            .get("SPIRA_QUEUE_THROTTLE_OVERRIDE")
            .map_or("", String::as_str),
    );
    snap.next_due_in_ms = if marked {
        next_due_in_ms(&run, &snap)
    } else {
        due_in_ms(&snap, std::iter::empty())
    };
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

fn next_due_in_ms(run: &Path, snap: &Snapshot) -> Option<u64> {
    let markers = spira_config::stack_conflict::marked(run)
        .into_iter()
        .filter_map(|id| spira_config::stack_conflict::age(run, &id))
        .filter_map(|age| spira_config::stack_conflict::MAX_AGE.checked_sub(age))
        .map(|left| left.as_millis() as u64);
    due_in_ms(snap, markers)
}

fn due_in_ms(snap: &Snapshot, markers: impl Iterator<Item = u64>) -> Option<u64> {
    let until =
        |s: i64| u64::try_from(s.saturating_mul(1000).saturating_sub(snap.now_ms as i64)).ok();
    snap.read_at
        .iter()
        .filter_map(|r| r.until_s)
        .chain(snap.capacity_ends_s)
        .filter_map(until)
        .chain(markers)
        .filter(|ms| *ms > 0)
        .min()
}

/// Whether every claim read answered; only such a reading is carried to the next tick.
fn answered(published: bool, snap: &Snapshot) -> bool {
    published
        && snap.urgent.is_some()
        && snap.express_ready.is_some()
        && snap.ready_by_rune.values().all(Option::is_some)
}

/// The ready counts, the urgent list and whether express work waits, as spira-claim answers
/// them. `false` when the pass did not publish readiness: the next tick must try again.
fn read_claims(
    pinned: &BTreeMap<String, String>,
    roster: &[String],
    task: &[String],
    express_parts: Vec<(String, sentinel::claim::Outcome)>,
    snap: &mut Snapshot,
) -> bool {
    let bulk = claim(pinned, &["bulk-ready-by-rune".into()]);
    let counts: BTreeMap<String, usize> = if bulk.code == 0 {
        plan::parse_cache(&bulk.out).into_iter().collect()
    } else {
        BTreeMap::new()
    };
    if bulk.code == 0 {
        snap.rank_by_rune = plan::parse_ranks(&bulk.out);
    }
    for f in roster {
        let n = match counts.get(f) {
            Some(n) => Some(*n as u32),
            None => {
                let one = claim(pinned, &["rune-ready".into(), f.clone()]);
                (one.code == 0)
                    .then(|| one.out.trim().parse().ok())
                    .flatten()
            }
        };
        snap.ready_by_rune.insert(f.clone(), n);
    }
    snap.urgent = if task.is_empty() {
        Some(vec![])
    } else {
        let o = claim(
            pinned,
            &std::iter::once("urgent".to_string())
                .chain(task.iter().cloned())
                .collect::<Vec<_>>(),
        );
        (o.code == 0).then(|| {
            o.out
                .lines()
                .filter_map(|l| {
                    let f: Vec<&str> = l.split('\t').collect();
                    let [id, prio, _, express] = f[..] else {
                        return None;
                    };
                    Some(UrgentBead {
                        id: id.into(),
                        p0: prio == "0",
                        express: express == "1",
                    })
                })
                .collect()
        })
    };
    snap.express_ready = express_waiting(express_parts, |args| claim(pinned, args));
    bulk.code == 0
        && !bulk.err.contains(sentinel::claim::NOT_PUBLISHED)
        && !sentinel::claim::readiness_publish_refused()
}

/// What the claim reads turn on that no store change reports: the roster and its settings, the
/// live dwarves (whose end frees a build folder), occupied worktrees, each rune's exclusions
/// (rune files, full build folders), the scoped stops and the stack-conflict markers still
/// young enough to block. Snoozes and deferrals are [`ReadAt::until_s`].
fn local_inputs(
    run: &Path,
    snap: &Snapshot,
    express_parts: &[(String, sentinel::claim::Outcome)],
) -> String {
    let mut stops: Vec<(String, Option<std::time::SystemTime>)> =
        std::fs::read_dir(spira_config::scoped_stop::dir(run))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| {
                (
                    e.file_name().to_string_lossy().into_owned(),
                    e.metadata().and_then(|m| m.modified()).ok(),
                )
            })
            .collect();
    stops.sort();
    let exclusions: Vec<(&str, i32, &str)> = express_parts
        .iter()
        .map(|(labels, o)| (labels.as_str(), o.code, o.out.as_str()))
        .collect();
    let dwarves: Vec<&str> = snap.live_dwarves.iter().map(|d| d.unit.as_str()).collect();
    let mut units = snap.live_units.clone();
    units.sort();
    let mut conflicts: Vec<(String, Option<(String, bool)>)> =
        spira_config::stack_conflict::marked(run)
            .into_iter()
            .map(|id| {
                let marker = spira_config::stack_conflict::recorded(run, &id)
                    .map(|(tip, age)| (tip, age < spira_config::stack_conflict::MAX_AGE));
                (id, marker)
            })
            .collect();
    conflicts.sort();
    let occupied = sentinel::claim::occupied_worktrees(run);
    format!(
        "{:?}",
        (
            &snap.roster,
            &snap.runes,
            &snap.live_by_rune,
            snap.other_live,
            units,
            dwarves,
            exclusions,
            stops,
            conflicts,
            occupied
        )
    )
}

/// The live dwarves the pidfiles in `run` name, for each rune on `snap`'s roster.
fn scan_pidfiles(run: &Path, snap: &mut Snapshot, rune_name: &dyn Fn(&str) -> String) {
    let names: Vec<(String, String)> = snap
        .roster
        .iter()
        .map(|f| (f.clone(), rune_name(f)))
        .collect();
    for entry in std::fs::read_dir(run).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(stem) = name
            .strip_prefix("dwarf-")
            .and_then(|n| n.strip_suffix(".pid"))
        else {
            continue;
        };
        let Some((rune, unit)) = names
            .iter()
            .find(|(_, u)| stem.starts_with(&format!("{u}-")))
        else {
            continue;
        };
        let bead = stem[unit.len() + 1..].to_string();
        if bead.starts_with("sweep-") || !sentinel::dwarf_alive(&entry.path()) {
            continue;
        }
        let started_ms = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_millis() as u64);
        let dwarf = LiveUnit {
            unit: format!("dwarf-{stem}"),
            rune: rune.clone(),
            bead,
            started_ms,
        };
        if snap.runes[rune].reactive {
            snap.reactive_dwarves.push(dwarf.clone());
        }
        snap.live_dwarves.push(dwarf);
    }
    snap.live_dwarves.sort_by(|a, b| {
        b.started_ms
            .cmp(&a.started_ms)
            .then_with(|| a.unit.cmp(&b.unit))
    });
}

/// The dwarf call's unit properties, and `stop_post`, the reap of its session's containers, when
/// the unit ends.
fn start_props(
    timeout: &str,
    cpu_weight: u64,
    stop_post: Vec<String>,
) -> Result<units::UnitProps, String> {
    Ok(units::UnitProps {
        exec_stop_post: vec![stop_post],
        ..units::dwarf_props(timeout, cpu_weight)?
    })
}

/// What a dwarf's start reads of the process, each read again when the start is asked so a world
/// that halted since the probe calls nobody.
pub trait Calling {
    fn run_dir(&self) -> &Path;
    fn skew(&self) -> Option<String>;
    fn capacity(&self, rune: &str) -> Capacity;
    fn home(&self) -> Result<PathBuf, String>;
    fn dwarf(&self) -> Result<String, String>;
    fn unit_env(&self) -> Result<Vec<(String, String)>, String>;
    fn cpu_weight(&self) -> Result<u64, String>;
    /// The command that reaps the session's containers when the unit ends.
    fn stop_post(&self) -> Result<Vec<String>, String>;
}

/// [`Calling`] over this process's config, environment and run directory `0`.
pub struct ProcessCalling(pub PathBuf);

impl Calling for ProcessCalling {
    fn run_dir(&self) -> &Path {
        &self.0
    }
    fn skew(&self) -> Option<String> {
        skew()
    }
    fn capacity(&self, rune: &str) -> Capacity {
        capacity_of_rune(&self.0, rune, (now_ms() / 1000) as i64)
    }
    fn home(&self) -> Result<PathBuf, String> {
        spira_config::resolve::locate_home_for_process()
    }
    fn dwarf(&self) -> Result<String, String> {
        spira_config::release_env::tool("dwarf")
    }
    fn unit_env(&self) -> Result<Vec<(String, String)>, String> {
        spira_config::release_env::dwarf_unit_env()
    }
    fn cpu_weight(&self) -> Result<u64, String> {
        spira_config::process::build_cpu_weight()
    }
    fn stop_post(&self) -> Result<Vec<String>, String> {
        spira_config::session_containers::stop_post_for_process()
    }
}

/// `sentinel-call.unit_start`: the dwarf for one rune, as a unit under the naming rule, refused
/// when the world, the release, the account's capacity or the rune no longer allow it.
pub fn unit_start(
    c: &dyn Calling,
    unitp: &dyn units::Units,
    input: &str,
) -> Result<String, String> {
    let start: Start = serde_json::from_str(input).map_err(|e| format!("{UNIT_START}: {e}"))?;
    match world_of(c.run_dir()) {
        World::Running => {}
        w => {
            return Err(format!(
                "{UNIT_START} {}: the world is {w:?} — not calling",
                start.rune
            ))
        }
    }
    if let Some(s) = c.skew() {
        return Err(format!("{UNIT_START} {}: RELEASE SKEW — {s}", start.rune));
    }
    if c.capacity(&start.rune) != Capacity::Clear {
        return Err(format!(
            "{UNIT_START} {}: the account's capacity is paused or unreadable — not calling",
            start.rune
        ));
    }
    let home = c.home()?;
    if !spira_config::runes::runes_dir(&home)
        .join(format!("{}.rune", start.rune))
        .is_file()
    {
        return Err(format!("{UNIT_START} {}: no rune in the runes", start.rune));
    }
    let dwarf = c
        .dwarf()
        .map_err(|e| format!("{UNIT_START} {}: {e} — not calling", start.rune))?;
    let mut env = c.unit_env()?;
    if start.require_express {
        env.push(("SPIRA_REQUIRE_EXPRESS".into(), "1".into()));
    }
    let unit = UnitSpec {
        task: NAME.into(),
        key: start.key.clone(),
        argv: vec![
            dwarf,
            "--home".into(),
            home.to_string_lossy().into_owned(),
            start.rune.clone(),
        ],
        env,
        cwd: None,
    };
    let timeout = spira_config::runes::rune_get(&home, &start.rune, "RUNE_TIMEOUT_SECONDS", "3600");
    let input = serde_json::to_string(&units::StartSpec {
        unit,
        props: start_props(&timeout, c.cpu_weight()?, c.stop_post()?)?,
    })
    .map_err(|e| e.to_string())?;
    units::effect(unitp, units::UNIT_START, &input)
}

/// `sentinel-call.preempt`: stop the unit the reactive dwarf on `bead` runs in, found by the pid
/// its pidfile under `run` names.
pub fn preempt(run: &Path, unitp: &dyn units::Units, input: &str) -> Result<String, String> {
    let p: Preempt = serde_json::from_str(input).map_err(|e| format!("{PREEMPT}: {e}"))?;
    let home = spira_config::resolve::locate_home_for_process()?;
    let unit_name = spira_config::runes::rune_get(&home, &p.rune, "RUNE_NAME", &p.rune);
    let pidfile = run.join(format!("dwarf-{unit_name}-{}.pid", p.bead));
    let pid: u32 = std::fs::read_to_string(&pidfile)
        .map_err(|err| format!("{PREEMPT}: {}: {err}", pidfile.display()))?
        .split_whitespace()
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("{PREEMPT}: {} names no pid", pidfile.display()))?;
    let mut found = vec![];
    for glob in units::dwarf_globs() {
        found.extend(unitp.list(&glob).map_err(|e| e.to_string())?);
    }
    let unit = found
        .into_iter()
        .find(|d| d.main_pid == Some(pid))
        .ok_or_else(|| format!("{PREEMPT}: no live unit runs pid {pid} for {}", p.bead))?;
    unitp
        .stop(&units::UnitHandle::named(&unit.name))
        .map_err(|e| e.to_string())?;
    Ok(format!(
        "preempted a {} reactive dwarf on {} for P0 express {}",
        p.rune, p.bead, p.express
    ))
}

/// `sentinel-call.preempt_log`: one line in `lane-preemptions`, as the binary wrote it.
pub fn preempt_log<E: Host>(e: &E, input: &str) -> Result<String, String> {
    use std::io::Write;
    let p: Preempt = serde_json::from_str(input).map_err(|e| format!("{PREEMPT_LOG}: {e}"))?;
    let path = e.run_dir().join("lane-preemptions");
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|err| format!("{}: {err}", path.display()))?;
    writeln!(
        f,
        "{}\t{}\t{}\t{}",
        p.at_ms / 1000,
        p.rune,
        p.bead,
        p.express
    )
    .map_err(|err| err.to_string())?;
    Ok(path.display().to_string())
}

/// `sentinel-call.hold_lift`: the hold file's write is [`hold_write`], run where the host runs it;
/// the hold's standing is said on its `stop/` topic whatever the write answered.
pub fn hold_lift<E: Host + Needs>(e: &E, key: &str, spec: &EffectSpec) -> Result<String, String> {
    let l: HoldLift = serde_json::from_str(&spec.input).map_err(|e| format!("{HOLD_LIFT}: {e}"))?;
    let lifted = e.hold_write(&EffectSpec::keyed(
        HOLD_WRITE,
        key,
        spec.input.clone(),
        spec.deadline_ms,
    ));
    e.say_stop(spira_pub::standing::hold_now(e.run_dir(), &l.id));
    lifted
}

/// Lifts one hold on the band that cleared, recording the reading. A hold already lifted by this
/// act is not an error, so a retried act is harmless.
pub fn hold_write(run: &Path, input: &str) -> Result<String, String> {
    let l: HoldLift = serde_json::from_str(input).map_err(|e| format!("{HOLD_LIFT}: {e}"))?;
    match holds::lift(run, &l.id, LiftedBy::Pressure(l.band), l.at_ms) {
        Ok(_) => Ok(format!("lifted {} on a clear host/pressure reading", l.id)),
        Err(err) if holds::lifted(run)?.iter().any(|x| x.hold.id == l.id) => {
            Ok(format!("{} was already lifted ({err})", l.id))
        }
        Err(err) => Err(format!("{HOLD_LIFT}: {err}")),
    }
}

/// `sentinel-call.metric`: the `call` row of the metrics store, in-process.
pub fn metric<E: Host>(e: &E, input: &str) -> Result<String, String> {
    let v: serde_json::Value = serde_json::from_str(input).map_err(|e| format!("{METRIC}: {e}"))?;
    let fields: Vec<(String, serde_json::Value)> = ["rune", "result"]
        .iter()
        .map(|k| (k.to_string(), v[*k].clone()))
        .collect();
    tsd::store::Pusher::new(e.metrics_endpoint().map(String::from))
        .push("call", &tsd::now_iso(), &fields)
        .map_err(|e| e.to_string())?;
    Ok("call".into())
}

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    /// A stop a task lifted, said on its `stop/` topic.
    fn say_stop(&self, said: (String, Option<serde_json::Value>));
    /// [`HOLD_WRITE`], run by the program that runs it.
    fn hold_write(&self, spec: &EffectSpec) -> Result<String, String>;
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host + Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &["lifecycle/", "readiness/", "planning/"],
            looks: &["locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: SentinelCall::boot,
        cadence_ms: |_| CADENCE_MS,
        files: sentinel_call_files::<S>,
        units: |_| vec![],
        forge: &[],
        topics: &[
            spira_pub::topics::WORLD_STATE,
            spira_pub::topics::STOPS,
            spira_pub::topics::QUEUE_THROTTLE,
        ],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |e, _, s| observe(e, &s.input)),
            (PREEMPT_LOG, |e, _, s| preempt_log(e, &s.input)),
            (METRIC, |e, _, s| metric(e, &s.input)),
            (HOLD_LIFT, hold_lift),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| SentinelCall::from_settings(s).registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("sentinel-call.hold_lift", runtime::pools::EffectClass::Host),
    ("sentinel-call.metric", runtime::pools::EffectClass::Host),
    ("sentinel-call.observe", runtime::pools::EffectClass::Store),
    (
        "sentinel-call.preempt_log",
        runtime::pools::EffectClass::Host,
    ),
    ("sentinel-call.preempt", runtime::pools::EffectClass::Unit),
    (
        "sentinel-call.unit_start",
        runtime::pools::EffectClass::Unit,
    ),
];

fn sentinel_call_files<S: task_kernel::Settings>(s: &S) -> Vec<std::path::PathBuf> {
    let run = &s.run_dir();
    let mut files = task_kernel::dirs::run_files(s);
    files.extend(task_kernel::dirs::release_dirs(s));
    files.extend(
        spira_config::resolve::locate_home_for_process()
            .ok()
            .map(|home| spira_config::runes::runes_dir(&home)),
    );
    files.push(run.join("worktree"));
    files.extend(task_kernel::dirs::dirs_to_depth(&run.join("worktree"), 1));
    for base in spira_config::build_dir::configured_bases() {
        files.extend(task_kernel::dirs::dirs_to_depth(&base, 2));
    }
    files.sort();
    files.dedup();
    files
}
#[cfg(test)]
mod decision_tests {
    use super::*;
    use runtime::taskrig::TaskRig;

    fn rune(ready: u32) -> Option<u32> {
        Some(ready)
    }

    fn snap(ready: &[(&str, u32)]) -> Snapshot {
        Snapshot {
            roster: ready.iter().map(|(n, _)| n.to_string()).collect(),
            ready_by_rune: ready
                .iter()
                .map(|(n, r)| (n.to_string(), rune(*r)))
                .collect(),
            urgent: Some(vec![]),
            express_ready: Some(0),
            now_ms: 7_000,
            ..Snapshot::default()
        }
    }

    fn effects(acts: &[Act]) -> Vec<&str> {
        acts.iter().map(|a| a.effect.as_str()).collect()
    }

    fn hold(id: &str) -> Hold {
        Hold {
            id: id.into(),
            placed_by: "t".into(),
            placed_at_ms: 1,
            bead: format!("bead-{id}"),
            release: holds::Release::PressureClear,
        }
    }

    fn band(over: bool) -> Band {
        Band {
            cpu_over: over,
            ..Band::default()
        }
    }

    #[test_id(troo9z5)]
    #[test]
    fn the_state_table_wakes_an_idle_task_on_a_tick_and_ignores_a_foreign_unit() {
        assert_eq!(step(State::Idle, Trigger::Tick), Ok(State::Observing));
        assert_eq!(step(State::Idle, Trigger::UnitRanForeign), Ok(State::Idle));
        let refused = step(State::Starting, Trigger::Tick).unwrap_err();
        assert!(
            refused.contains("Starting") && refused.contains("Tick"),
            "{refused}"
        );
    }

    #[test_id(tk59pn4)]
    #[test]
    fn a_unit_start_that_failed_ends_its_leg_without_running_and_one_that_ran_cannot_restart() {
        assert_eq!(
            step_leg(Leg::Started, LegTrigger::StartOk),
            Ok(Leg::Running)
        );
        assert_eq!(
            step_leg(Leg::Started, LegTrigger::StartFailed),
            Ok(Leg::Ran)
        );
        assert!(step_leg(Leg::Ran, LegTrigger::StartOk).is_err());
    }

    #[test_id(te0vpjk)]
    #[test]
    fn a_clear_band_lifts_every_standing_hold_and_an_over_band_keeps_them() {
        let mut s = snap(&[]);
        s.holds = vec![hold("a"), hold("b")];
        s.band = Some(BandRead::Band(band(false)));
        let (lifted, standing, why) = hold_verdict(&s);
        assert_eq!(
            lifted
                .iter()
                .map(|(h, _)| h.id.as_str())
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert!(standing.is_empty() && why.is_none());
        s.band = Some(BandRead::Band(band(true)));
        let (lifted, standing, why) = hold_verdict(&s);
        assert!(lifted.is_empty() && why.is_none());
        assert_eq!(standing.len(), 2);
    }

    #[test_id(t6mnj9w)]
    #[test]
    fn a_band_that_could_not_be_read_keeps_the_holds_and_says_why() {
        let mut s = snap(&[]);
        s.holds = vec![hold("a")];
        s.band = Some(BandRead::Unreadable("no file".into()));
        let (lifted, standing, why) = hold_verdict(&s);
        assert!(lifted.is_empty());
        assert_eq!(standing.len(), 1);
        assert_eq!(why.as_deref(), Some("no file"));
        s.band = None;
        assert_eq!(
            hold_verdict(&s).2.as_deref(),
            Some("host/pressure was not read")
        );
        s.holds.clear();
        assert_eq!(hold_verdict(&s).2, None);
    }

    #[test_id(ti6c7fn)]
    #[test]
    fn the_call_world_splits_the_roster_into_task_and_reactive_runes_by_their_settings() {
        let mut s = snap(&[("builder", 2), ("watcher", 1)]);
        s.runes.insert(
            "watcher".into(),
            RuneCfg {
                reactive: true,
                single_flight: true,
                ..RuneCfg::default()
            },
        );
        s.live_by_rune.insert("builder".into(), 3);
        s.max_dwarves = Some(4);
        s.class_limits.insert("cpu".into(), 2);
        let w = call_world(&s);
        assert_eq!(w.task.len(), 1);
        assert_eq!(
            (w.task[0].name.as_str(), w.task[0].live, w.task[0].ready),
            ("builder", 3, Some(2))
        );
        assert_eq!(w.reactive.len(), 1);
        assert!(w.reactive[0].single_flight);
        assert_eq!(w.limits.get(plan::BUILD_DISK), Some(&4));
        assert_eq!(w.limits.get("cpu"), Some(&2));
    }

    #[test_id(tc54xpi)]
    #[test]
    fn an_empty_roster_reads_its_order_from_the_ready_counts_and_an_unread_count_is_not_zero() {
        let mut s = snap(&[]);
        s.ready_by_rune.insert("b".into(), None);
        s.ready_by_rune.insert("a".into(), Some(1));
        let w = call_world(&s);
        assert_eq!(
            w.task.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert_eq!(w.task[1].ready, None);
    }

    #[test_id(tri73ri)]
    #[test]
    fn a_halted_world_calls_nothing_and_records_why() {
        let mut s = snap(&[("builder", 3)]);
        s.world = World::Halted;
        let (next, acts) = decide(&Carry::default(), &s);
        assert!(acts.is_empty());
        assert!(next
            .refusal
            .as_deref()
            .is_some_and(|r| r.contains("halted")));
        assert_eq!(next.state, State::Idle);
    }

    #[test_id(tckpt1z)]
    #[test]
    fn a_rune_with_ready_work_is_called_once_under_a_unit_named_for_the_pass() {
        let s = snap(&[("builder", 1)]);
        let (next, acts) = decide(&Carry::default(), &s);
        assert_eq!(effects(&acts), [UNIT_START]);
        let start: Start = serde_json::from_str(&acts[0].input).unwrap();
        assert_eq!(
            (start.rune.as_str(), start.key.as_str()),
            ("builder", "builder-7000-0")
        );
        assert_eq!(
            next.in_flight.get(&acts[0].key).map(String::as_str),
            Some("builder")
        );
        assert_eq!(next.room_at_ms, Some(7_000));
    }

    #[test_id(tf2ollb)]
    #[test]
    fn a_rune_with_no_ready_work_is_not_called() {
        let (next, acts) = decide(&Carry::default(), &snap(&[("builder", 0)]));
        assert!(acts.is_empty());
        assert!(next.in_flight.is_empty());
    }

    fn prank(express: bool, rework: bool, priority: i64) -> Option<plan::Rank> {
        Some(plan::Rank {
            express,
            rework,
            priority,
        })
    }

    fn slot_world(
        builder: (i64, Option<plan::Rank>),
        batcher: (i64, i64, bool, Option<plan::Rank>),
        live_other: i64,
        build_disk: i64,
    ) -> plan::CallWorld {
        let task =
            |name: &str, live, ready, rank, elastic, single_flight, uses: &[&str]| plan::Rune {
                name: name.into(),
                live,
                ready: Some(ready),
                rank,
                elastic,
                single_flight,
                uses: uses.iter().map(|u| u.to_string()).collect(),
                ..plan::Rune::default()
            };
        plan::CallWorld {
            task: vec![
                task(
                    "builder",
                    builder.0,
                    1,
                    builder.1,
                    true,
                    false,
                    &["build-disk"],
                ),
                task(
                    "batcher",
                    batcher.0,
                    batcher.1,
                    batcher.3,
                    false,
                    batcher.2,
                    &[],
                ),
            ],
            other_live: live_other,
            max_live_dwarves: Some(6),
            limits: [("build-disk".to_string(), build_disk)].into(),
            urgent: Some(vec![]),
            express_ready: Some(false),
            ..plan::CallWorld::default()
        }
    }

    fn called(p: &plan::CallPlan) -> Vec<&str> {
        p.calls.iter().map(|c| c.rune.as_str()).collect()
    }

    #[test_id(t6bcne1)]
    #[test]
    fn the_last_slot_goes_to_the_builder_when_the_batcher_is_at_its_single_flight_cap() {
        let w = slot_world(
            (4, prank(true, false, 0)),
            (1, 1, true, prank(false, false, 2)),
            0,
            5,
        );
        let p = plan::plan(&w);
        assert_eq!(called(&p), ["builder"]);
        assert!(!p.uncalled.contains_key("builder"));
    }

    #[test_id(t6bcne2)]
    #[test]
    fn the_last_slot_goes_to_a_p0_express_builder_over_a_lower_ranked_batcher() {
        let w = slot_world(
            (5, prank(true, false, 0)),
            (0, 2, true, prank(false, false, 2)),
            0,
            6,
        );
        let p = plan::plan(&w);
        assert_eq!(called(&p), ["builder"]);
    }

    #[test_id(t6bcne3)]
    #[test]
    fn the_last_slot_stays_for_a_batcher_that_ranks_at_or_above_the_builder() {
        for (batch, build) in [
            (prank(false, false, 0), prank(false, false, 2)),
            (prank(false, false, 2), prank(false, false, 2)),
        ] {
            let w = slot_world((5, build), (0, 1, true, batch), 0, 6);
            let p = plan::plan(&w);
            assert_eq!(called(&p), ["batcher"]);
            assert_eq!(
                p.uncalled.get("builder").map(String::as_str),
                Some("1 fleet slot remaining, held back — batcher has 1 ready bead(s)")
            );
        }
    }

    #[test_id(t6bcne4)]
    #[test]
    fn the_last_slot_stays_for_the_batcher_when_a_rank_is_unread_and_says_so() {
        for (batch, build) in [
            (None, prank(true, false, 0)),
            (prank(false, false, 2), None),
        ] {
            let w = slot_world((5, build), (0, 1, true, batch), 0, 6);
            let p = plan::plan(&w);
            assert_eq!(called(&p), ["batcher"]);
            assert!(p.uncalled["builder"].contains("rank could not be read"));
        }
    }

    #[test_id(t6bcne5)]
    #[test]
    fn a_batcher_refused_for_capacity_does_not_keep_the_last_slot() {
        let mut w = slot_world(
            (5, prank(true, false, 0)),
            (0, 1, true, prank(false, false, 0)),
            0,
            6,
        );
        w.capacity_by_rune
            .insert("batcher".into(), plan::Capacity::Paused);
        assert_eq!(called(&plan::plan(&w)), ["builder"]);
    }

    #[test_id(t6bcne6)]
    #[test]
    fn the_mender_is_still_called_with_a_p0_express_builder_item_waiting() {
        let mut w = slot_world((5, prank(true, false, 0)), (0, 0, true, None), 0, 6);
        w.reactive = vec![plan::Rune {
            name: "mender".into(),
            ready: Some(1),
            reactive: true,
            ..plan::Rune::default()
        }];
        w.urgent = Some(vec![plan::Urgent {
            id: "sp-x".into(),
            p0: true,
            express: true,
        }]);
        assert_eq!(called(&plan::plan(&w)), ["mender"]);
    }

    #[test_id(t6bcne7)]
    #[test]
    fn the_bulk_ready_lines_carry_each_runes_best_rank() {
        let r = plan::parse_ranks("builder 3 1 0 0\nbatcher 1 0 0 2\nspike 0\n");
        assert_eq!(r["builder"], prank(true, false, 0).unwrap());
        assert_eq!(r["batcher"], prank(false, false, 2).unwrap());
        assert!(!r.contains_key("spike"));
    }

    #[test_id(te214ex)]
    #[test]
    fn a_unit_no_longer_live_leaves_the_in_flight_set_and_a_live_one_stays() {
        let mut carry = Carry::default();
        carry.in_flight.insert("gone".into(), "builder".into());
        carry.in_flight.insert("live".into(), "builder".into());
        let mut s = snap(&[]);
        s.live_units = vec!["live".into()];
        let (next, _) = decide(&carry, &s);
        assert_eq!(next.in_flight.keys().collect::<Vec<_>>(), ["live"]);
    }

    #[test_id(ta5dokk)]
    #[test]
    fn the_first_pass_with_room_stamps_when_room_began_and_a_later_one_keeps_that_stamp() {
        let s = snap(&[("builder", 1)]);
        let (first, _) = decide(&Carry::default(), &s);
        assert_eq!(first.room_since_ms, Some(7_000));
        let later = Snapshot { now_ms: 9_000, ..s };
        let (second, _) = decide(&first, &later);
        assert_eq!(second.room_since_ms, Some(7_000));
        assert_eq!(second.room_at_ms, Some(9_000));
    }

    #[test_id(tl2co8q)]
    #[test]
    fn a_clear_band_lifts_each_hold_with_an_act_keyed_by_its_id() {
        let mut s = snap(&[]);
        s.holds = vec![hold("h1")];
        s.band = Some(BandRead::Band(band(false)));
        let (next, acts) = decide(&Carry::default(), &s);
        assert_eq!(effects(&acts), [HOLD_LIFT]);
        assert_eq!(acts[0].key, "h1");
        let lift: HoldLift = serde_json::from_str(&acts[0].input).unwrap();
        assert_eq!((lift.id.as_str(), lift.at_ms), ("h1", 7_000));
        assert!(next.holds.is_empty());
    }

    #[test_id(tcgvhbr)]
    #[test]
    fn a_pass_with_a_reading_carries_the_claim_answers_and_one_without_carries_none() {
        let mut s = snap(&[("builder", 0)]);
        assert_eq!(decide(&Carry::default(), &s).0.reading, None);
        s.read_at = Some(ReadAt {
            rev: 3,
            ..ReadAt::default()
        });
        let reading = decide(&Carry::default(), &s).0.reading.unwrap();
        assert_eq!(reading.at.rev, 3);
        assert_eq!(reading.ready_by_rune.get("builder"), Some(&Some(0)));
    }

    #[test_id(t4gzykj)]
    #[test]
    fn a_reading_holds_only_while_its_revision_inputs_and_deadline_stand() {
        let at = ReadAt {
            rev: 5,
            local: "L".into(),
            until_s: Some(100),
            reader: 42,
        };
        assert!(at.holds_for(5, "L", 99, 42));
        assert!(!at.holds_for(5, "L", 100, 42));
        assert!(!at.holds_for(6, "L", 99, 42));
        assert!(!at.holds_for(5, "M", 99, 42));
        assert!(!at.holds_for(5, "L", 99, 43));
    }

    #[test_id(t4pttvz)]
    #[test]
    fn the_next_wake_is_the_soonest_of_a_snooze_a_capacity_pause_and_a_marker() {
        let mut s = snap(&[]);
        s.now_ms = 10_000;
        s.read_at = Some(ReadAt {
            until_s: Some(30),
            ..ReadAt::default()
        });
        s.capacity_ends_s = Some(25);
        assert_eq!(due_in_ms(&s, std::iter::empty()), Some(15_000));
        assert_eq!(due_in_ms(&s, [4_000, 20_000].into_iter()), Some(4_000));
        assert_eq!(due_in_ms(&snap(&[]), std::iter::empty()), None);
    }

    #[test_id(tuyfw20)]
    #[test]
    fn a_wake_already_past_is_not_asked_for() {
        let mut s = snap(&[]);
        s.now_ms = 50_000;
        s.capacity_ends_s = Some(40);
        assert_eq!(due_in_ms(&s, [0].into_iter()), None);
    }

    #[test_id(tocejmv)]
    #[test]
    fn a_reading_is_carried_only_when_every_claim_answered() {
        let mut s = snap(&[("builder", 1)]);
        assert!(answered(true, &s));
        assert!(!answered(false, &s));
        s.urgent = None;
        assert!(!answered(true, &s));
        s.urgent = Some(vec![]);
        s.express_ready = None;
        assert!(!answered(true, &s));
        s.express_ready = Some(0);
        s.ready_by_rune.insert("x".into(), None);
        assert!(!answered(true, &s));
    }

    fn rig(snapshot: &Snapshot) -> TaskRig {
        let json = serde_json::to_string(snapshot).unwrap();
        TaskRig::new(1, SentinelCall::new(BTreeMap::new()).registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(json.clone()))
            .double(UNIT_START, |_| Ok("started".into()))
            .double(METRIC, |_| Ok("pushed".into()))
    }

    fn boot(rig: &mut TaskRig) {
        let (_, stream, kind) = SentinelCall::boot();
        rig.tick(stream, kind).unwrap();
    }

    fn asked(rig: &TaskRig, name: &str) -> usize {
        rig.requested().iter().filter(|q| q.name == name).count()
    }

    #[test_id(t2k21lo)]
    #[test]
    fn a_tick_observes_then_starts_the_unit_the_snapshot_calls_for_and_counts_it() {
        let mut rig = rig(&snap(&[("builder", 1)]));
        boot(&mut rig);
        assert_eq!(asked(&rig, OBSERVE), 1);
        assert_eq!(asked(&rig, UNIT_START), 1);
        assert_eq!(asked(&rig, METRIC), 1);
        let metric = rig.requested().iter().find(|q| q.name == METRIC).unwrap();
        assert!(
            metric.input.contains("builder") && metric.input.contains("ok"),
            "{}",
            metric.input
        );
    }

    #[test_id(t5ipj3i)]
    #[test]
    fn a_unit_start_that_failed_is_counted_failed_and_recorded_with_its_detail() {
        let json = serde_json::to_string(&snap(&[("builder", 1)])).unwrap();
        let mut rig = TaskRig::new(1, SentinelCall::new(BTreeMap::new()).registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(json.clone()))
            .double(UNIT_START, |_| Err("no slot".into()))
            .double(METRIC, |_| Ok("pushed".into()));
        boot(&mut rig);
        let metric = rig.requested().iter().find(|q| q.name == METRIC).unwrap();
        assert!(metric.input.contains("failed"), "{}", metric.input);
        let state = rig
            .journaled()
            .into_iter()
            .rev()
            .find(|e| e.kind.body.contains("no slot"))
            .expect("the failure detail is recorded");
        assert!(
            state.kind.body.contains("\"ok\":false"),
            "{}",
            state.kind.body
        );
    }

    #[test_id(t1mm48u)]
    #[test]
    fn a_pass_that_refuses_to_call_records_its_reason_in_the_carried_state() {
        let mut s = snap(&[("builder", 1)]);
        s.world = World::Draining;
        let mut rig = rig(&s);
        boot(&mut rig);
        assert_eq!(asked(&rig, UNIT_START), 0);
        let state = rig
            .journaled()
            .into_iter()
            .rev()
            .find(|e| e.kind.tag == STATE)
            .expect("the refusal is recorded");
        assert!(state.kind.body.contains("draining"), "{}", state.kind.body);
    }

    #[test_id(truib9e)]
    #[test]
    fn an_observe_that_timed_out_leaves_the_task_asking_for_nothing_more() {
        let mut rig = TaskRig::new(1, SentinelCall::new(BTreeMap::new()).registration())
            .unwrap()
            .timing_out();
        let (_, stream, kind) = SentinelCall::boot();
        rig.tick(stream, kind).unwrap();
        let asked: Vec<&str> = rig.requested().iter().map(|q| q.name.as_str()).collect();
        assert_eq!(asked, [OBSERVE]);
    }

    /// A host that answers the hold write with `wrote` and keeps what it was asked and said.
    struct Lifting {
        wrote: Result<String, String>,
        asked: std::sync::Mutex<Vec<EffectSpec>>,
        said: std::sync::Mutex<Vec<String>>,
    }

    impl Host for Lifting {
        fn run_dir(&self) -> &Path {
            Path::new("run-here")
        }
        fn lc_socket(&self) -> &Path {
            Path::new("sock-here")
        }
        fn metrics_endpoint(&self) -> Option<&str> {
            None
        }
        fn units(&self) -> Option<&dyn units::Units> {
            None
        }
        fn held_registry(&self, _: &Path, _: &Path) -> spira_config::repos::Registry {
            unreachable!("a lift reads no registry")
        }
        fn unit(&self, _: &EffectSpec) -> Result<String, String> {
            unreachable!("a lift starts no unit")
        }
    }

    impl Needs for Lifting {
        fn say_stop(&self, said: (String, Option<serde_json::Value>)) {
            self.said.lock().unwrap().push(said.0);
        }
        fn hold_write(&self, spec: &EffectSpec) -> Result<String, String> {
            self.asked.lock().unwrap().push(spec.clone());
            self.wrote.clone()
        }
    }

    #[test_id(tv0mwof)]
    #[test]
    fn a_lift_asks_for_the_hold_write_with_its_input_and_says_the_stop_whatever_the_write_answered()
    {
        let input = serde_json::json!({ "id": "h1", "band": band(false), "at_ms": 5 }).to_string();
        let spec = EffectSpec::keyed(HOLD_LIFT, "k", input.clone(), 4_000);
        for wrote in [Ok("lifted h1".to_string()), Err("refused".to_string())] {
            let host = Lifting {
                wrote: wrote.clone(),
                asked: Default::default(),
                said: Default::default(),
            };
            assert_eq!(hold_lift(&host, "k", &spec), wrote);
            let asked = host.asked.lock().unwrap().clone();
            assert_eq!(
                asked
                    .iter()
                    .map(|a| (a.name.as_str(), a.input.as_str(), a.deadline_ms))
                    .collect::<Vec<_>>(),
                [(HOLD_WRITE, input.as_str(), 4_000)]
            );
            assert_eq!(*host.said.lock().unwrap(), [spira_pub::topics::stop("h1")]);
        }
    }
}
