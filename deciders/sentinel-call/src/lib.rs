//! What `sentinel-call` decides: which rune's dwarf to call, which reactive dwarf to preempt,
//! which overload hold to lift, why it refuses, and when to look again. The reads outside the
//! store are the observe probe's answer; the store's claim view is a declared fact.

use std::collections::{BTreeMap, BTreeSet};

use decider::{
    Arg, Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Root, Row, Values,
    Watch,
};
use serde::{Deserialize, Serialize};
use unit_model::fleet::{Class, Direction, Split};
use unit_model::refusal::{Kind, Refusal};
use unit_model::{EventKind, UnitRan, UNIT_RAN};

pub mod plan;

pub const NAME: &str = "sentinel-call";
pub const STREAM: &str = "task.sentinel-call";
pub const TICK: &str = "sentinel-call.tick";
pub const STATE: &str = "sentinel-call.state";
/// Asked for by the `call-wanted` decider and the reconciler; wakes the call.
pub const CALL_WANTED: &str = "call.wanted";
/// Why the call refused, said when the reason changes.
pub const REFUSED: &str = "sentinel-call.refused";
/// A [`REPUBLISH`] call that failed, said when the reason changes.
pub const PUBLISH_FAILED: &str = "sentinel-call.publish_failed";
/// A dwarf's refusal to start that stands until its input changes, said when it first stands.
pub const START_REFUSED: &str = "sentinel-call.start_refused";
pub const OBSERVE: &str = "sentinel-call.observe";
pub const UNIT_START: &str = "sentinel-call.unit_start";
pub const PREEMPT: &str = "sentinel-call.preempt";
pub const PREEMPT_LOG: &str = "sentinel-call.preempt_log";
pub const METRIC: &str = "sentinel-call.metric";
pub const HOLD_LIFT: &str = "sentinel-call.hold_lift";
/// The shortest time between two passes.
pub const CADENCE_MS: u64 = 60_000;
pub const OBSERVE_DEADLINE_MS: u64 = 5_000;
/// The control store's claim view, as the decider declares it.
pub const CLAIMABLE: &str = "claimable";

/// The verb that judges records again and publishes their readiness.
pub const REPUBLISH: &str = "republish-dependents";
pub const REPUBLISH_DEADLINE_MS: u64 = 120_000;
/// The most records one [`REPUBLISH`] call names; a later call names the rest.
pub const MOST_REPUBLISHED: usize = 100;

/// Each request and its deadline.
pub const ACTS: &[(&str, u64)] = &[
    (UNIT_START, 10_000),
    (PREEMPT, 30_000),
    (PREEMPT_LOG, 1_000),
    (METRIC, 1_000),
    (HOLD_LIFT, 1_000),
];
pub const EFFECTS: &[&str] = &[
    OBSERVE,
    UNIT_START,
    PREEMPT,
    PREEMPT_LOG,
    METRIC,
    HOLD_LIFT,
    decider::STORE_CALL,
];
/// The config keys the observe reads the world with.
pub const KEYS: &[&str] = &[
    "SPIRA_RUN",
    "SPIRA_RUNES",
    "SPIRA_MAX_DWARVES",
    "SPIRA_MAX_LIVE_DWARVES",
    "SPIRA_LIMIT_CPU",
    "SPIRA_LIMIT_MEMORY",
    "SPIRA_LIMIT_NETWORK",
    "SPIRA_QUEUE_THROTTLE_OVERRIDE",
    "SPIRA_AGENT",
];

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
    pub directed: Directed,
    /// The unit the start record names; empty when unrecorded.
    pub record_unit: String,
}

/// What a live dwarf's start record says of how it was started.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Directed {
    /// No start record: nothing is known.
    #[default]
    Unrecorded,
    No,
    Yes(Direction),
}

/// A rune's own call settings (`RUNE_SINGLE_FLIGHT`, `RUNE_ELASTIC`, `RUNE_USES`, `RUNE_REACTIVE`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuneCfg {
    pub single_flight: bool,
    pub elastic: bool,
    pub uses: Vec<String>,
    pub reactive: bool,
}

/// One row of `spira-claim urgent`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UrgentBead {
    pub id: String,
    pub p0: bool,
    pub express: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Release {
    PressureClear,
}

/// A standing overload hold, as `spira_config::holds` writes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold {
    pub id: String,
    pub placed_by: String,
    pub placed_at_ms: u64,
    pub bead: String,
    pub release: Release,
}

/// The `host/pressure` band as read: the band, kept whole for the lift that records it, or why
/// it could not be read.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BandRead {
    Band(serde_json::Value),
    Unreadable(String),
}

fn band_clear(band: &serde_json::Value) -> bool {
    band["cpu_over"] == false && band["io_over"] == false
}

/// What the observe read. A ready count that could not be read is `None`, never 0.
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
    /// The ranks and longest wait of each rune's ready beads; a rune absent here has none read.
    pub waiting_by_rune: BTreeMap<String, plan::Waiting>,
    /// `None` when the machine could not answer: the reactive runes yield.
    pub urgent: Option<Vec<UrgentBead>>,
    pub express_ready: Option<u32>,
    pub throttle: bool,
    pub reactive_dwarves: Vec<LiveUnit>,
    /// The refusals to start that still stand: the input each names has not changed.
    pub start_refusals: Vec<Refusal>,
    /// The further sessions each rune's sign-ins can carry; a rune absent here is not limited.
    pub sign_in_room: BTreeMap<String, u32>,
    /// Every roster rune's live dwarf that a pidfile names, newest first.
    pub live_dwarves: Vec<LiveUnit>,
    /// Live dwarves the plan does not read, sweeps and those of no roster rune: for the split only.
    pub unplanned_dwarves: Vec<LiveUnit>,
    /// Every dwarf unit the fleet count counted, by name.
    pub counted_units: BTreeSet<String>,
    /// The fleet ceiling `SPIRA_MAX_LIVE_DWARVES`.
    pub max_live: Option<u32>,
    /// The `build-disk` limit `SPIRA_MAX_DWARVES`.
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
    /// What the claim answers above were read at; `None` when they may not be reused.
    pub read_at: Option<ReadAt>,
    /// When the first capacity pause among the default and each rune's own ends, in epoch seconds.
    pub capacity_ends_s: Option<i64>,
    /// When each stack-conflict marker stops blocking, in epoch milliseconds.
    pub marker_ends_ms: Vec<u64>,
}

/// What the claim answers depend on: while all of it holds, they are what a new read would say.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReadAt {
    /// The in-process copy's revision of lifecycle, readiness and planning.
    pub rev: u64,
    /// The inputs no store change reports.
    pub local: String,
    /// When the first snooze or deferral among the beads read ends, in epoch seconds.
    pub until_s: Option<i64>,
    /// The reading process's stamp: a new release judges the same rows by other code and runes.
    pub reader: u64,
}

impl ReadAt {
    pub fn holds_for(&self, rev: u64, local: &str, now_s: i64, reader: u64) -> bool {
        self.rev == rev
            && self.local == local
            && self.reader == reader
            && self.until_s.is_none_or(|t| now_s < t)
    }
}

/// The claim answers of one read, carried to the next pass.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Reading {
    pub at: ReadAt,
    pub ready_by_rune: BTreeMap<String, Option<u32>>,
    pub waiting_by_rune: BTreeMap<String, plan::Waiting>,
    pub urgent: Option<Vec<UrgentBead>>,
    pub express_ready: Option<u32>,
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
    /// `unit.ran` for a dwarf unit this task started.
    UnitRan,
    /// `unit.ran` for a unit this task does not know.
    UnitRanForeign,
    ProbeOk,
    ProbeFailed,
    RecheckOk,
    RecheckFailed,
    NoCalls,
    Calls,
}

/// `state × event → state`. A wake while observing asks again, as every wake does.
pub static TABLE: &[(State, Trigger, State)] = &[
    (State::Idle, Trigger::Tick, State::Observing),
    (State::Idle, Trigger::CallWanted, State::Observing),
    (State::Idle, Trigger::UnitRan, State::Observing),
    (State::Idle, Trigger::UnitRanForeign, State::Idle),
    (State::Observing, Trigger::Tick, State::Observing),
    (State::Observing, Trigger::CallWanted, State::Observing),
    (State::Observing, Trigger::UnitRan, State::Observing),
    (State::Observing, Trigger::ProbeOk, State::Deciding),
    (State::Observing, Trigger::ProbeFailed, State::Idle),
    (State::Deciding, Trigger::NoCalls, State::Idle),
    (State::Deciding, Trigger::Calls, State::Starting),
    (State::Starting, Trigger::RecheckOk, State::Idle),
    (State::Starting, Trigger::RecheckFailed, State::Idle),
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

/// Carried between passes. `in_flight` is every unit started with no `unit.ran` yet (unit name →
/// rune) and `legs` where each stands; one with no leg carried is running. `refusal` is the last
/// reason said, so a refusal is said only when it changes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub state: State,
    pub in_flight: BTreeMap<String, String>,
    pub legs: BTreeMap<String, Leg>,
    /// The starts the pass decided, waiting on the re-check.
    pub starting: Vec<Start>,
    pub refusal: Option<String>,
    /// Since when a task slot has been open on every pass; `None` while none is.
    pub room_since_ms: Option<u64>,
    /// When the last pass judged the room.
    pub room_at_ms: Option<u64>,
    /// Each bound class as the last pass left it, for `scheduler bound`; `None` before the first pass.
    pub bound: Option<Vec<plan::Bound>>,
    /// The overload holds still standing after the last pass, for `scheduler holds`.
    pub holds: Vec<Hold>,
    /// The live fleet as the last pass counted it, for `scheduler fleet`; `None` before the first pass.
    pub split: Option<Split>,
    /// The limit that bound task work on the last pass.
    pub task_limit: Option<plan::TaskLimit>,
    /// Each rune that ended the last pass with ready work and no call, with why; `None` before the first pass.
    pub uncalled: Option<BTreeMap<String, String>>,
    /// The sessions the last pass left room to start; `None` before the first pass.
    pub open_room: Option<i64>,
    /// Why the last pass left a planned rune uncalled for want of a slot.
    pub slot_refusal: Option<String>,
    pub reading: Option<Reading>,
    /// The answer to the last builder start.
    pub last_start: Option<LastStart>,
    /// The refusals to start that stand, as the last pass read them.
    pub start_refusals: Vec<Refusal>,
    /// When the [`REPUBLISH`] call still unanswered was asked.
    pub publishing_since_ms: Option<u64>,
    /// Each record still marked that a [`REPUBLISH`] call named, with the judgement it was named at.
    pub asked: BTreeMap<String, u64>,
    /// Why the last [`REPUBLISH`] call failed.
    pub publish_failure: Option<String>,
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

/// What the band does to the standing holds: the ones it lifts with the band that lifts them,
/// the ones that stand, and why the band could not say.
pub fn hold_verdict(
    snap: &Snapshot,
) -> (Vec<(Hold, serde_json::Value)>, Vec<Hold>, Option<String>) {
    match &snap.band {
        Some(BandRead::Band(b)) if band_clear(b) => (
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

/// The roster the snapshot read: its own, or the order of the ready counts when it names none.
fn roster(snap: &Snapshot) -> Vec<String> {
    if snap.roster.is_empty() {
        snap.ready_by_rune.keys().cloned().collect()
    } else {
        snap.roster.clone()
    }
}

/// Every live dwarf the fleet ceiling counts, each in one class: directed by its record, else lane
/// for a reactive rune, else pool. A record counts only when the unit listing counted its unit;
/// a rune's live count past its counted records is unrecorded.
pub fn fleet_split(snap: &Snapshot, at_ms: u64) -> Split {
    let mut split = Split {
        at_ms,
        ..Split::default()
    };
    let add = |class: &mut Class, d: &LiveUnit| {
        class.count += 1;
        if !d.bead.is_empty() {
            class.beads.push(d.bead.clone());
        }
    };
    let dwarves = || snap.live_dwarves.iter().chain(&snap.unplanned_dwarves);
    let counted = |d: &&LiveUnit| {
        d.directed != Directed::Unrecorded && snap.counted_units.contains(&d.record_unit)
    };
    for (rune, &live) in &snap.live_by_rune {
        let reactive = snap.runes.get(rune).is_some_and(|c| c.reactive);
        let mut left = live;
        for d in dwarves()
            .filter(|d| d.rune == *rune)
            .filter(counted)
            .take(live as usize)
        {
            let class = match d.directed {
                Directed::Yes(_) => &mut split.directed,
                _ if reactive => &mut split.lane,
                _ => &mut split.pool,
            };
            add(class, d);
            left -= 1;
        }
        split.unrecorded.count += left;
        split.unrecorded.beads.extend(
            dwarves()
                .filter(|d| d.rune == *rune && d.directed == Directed::Unrecorded)
                .filter(|d| !d.bead.is_empty())
                .take(left as usize)
                .map(|d| d.bead.clone()),
        );
    }
    let roster = roster(snap);
    let mut left = snap.other_live;
    for d in dwarves()
        .filter(|d| !roster.contains(&d.rune))
        .filter(counted)
        .take(snap.other_live as usize)
    {
        let class = match d.directed {
            Directed::Yes(_) => &mut split.directed,
            _ => &mut split.other,
        };
        add(class, d);
        left -= 1;
    }
    split.other.count += left;
    for class in [
        &mut split.pool,
        &mut split.directed,
        &mut split.lane,
        &mut split.other,
        &mut split.unrecorded,
    ] {
        class.beads.sort();
    }
    split
}

/// The world `plan` reads, from the snapshot.
pub fn call_world(snap: &Snapshot) -> plan::CallWorld {
    let (_, standing, band_unread) = hold_verdict(snap);
    let (mut task, mut reactive) = (vec![], vec![]);
    for name in roster(snap) {
        let cfg = snap.runes.get(&name).cloned().unwrap_or_default();
        let rune = plan::Rune {
            live: i64::from(snap.live_by_rune.get(&name).copied().unwrap_or(0)),
            ready: snap
                .ready_by_rune
                .get(&name)
                .copied()
                .flatten()
                .map(i64::from),
            waiting: snap.waiting_by_rune.get(&name).cloned().unwrap_or_default(),
            single_flight: cfg.single_flight,
            elastic: cfg.elastic,
            room: snap.sign_in_room.get(&name).copied().map(i64::from),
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
        start_refusals: snap
            .start_refusals
            .iter()
            .filter(|r| r.kind != Kind::Repo)
            .map(|r| (r.rune.clone(), r.text.clone()))
            .collect(),
    }
}

fn plan_capacity(c: Capacity) -> plan::Capacity {
    match c {
        Capacity::Clear => plan::Capacity::Open,
        Capacity::Paused => plan::Capacity::Paused,
        Capacity::Unknown => plan::Capacity::Unknown,
    }
}

/// What a `unit_start` asks the runner to start.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Start {
    pub rune: String,
    pub key: String,
    pub require_express: bool,
}

/// What a start must still find just before it is asked for, read by an observe asked with
/// [`ObserveIn::recheck`]. Its fields are the snapshot's own, so a snapshot reads as one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Recheck {
    pub world: World,
    pub skew: Option<String>,
    pub capacity: Capacity,
    pub capacity_by_rune: BTreeMap<String, Capacity>,
    /// The runes whose rune file is there.
    pub runes: BTreeMap<String, RuneCfg>,
}

/// Why `rune` may not be started on what the re-check read, or `None` when it may.
pub fn start_refusal(rune: &str, r: &Recheck) -> Option<String> {
    if r.world != World::Running {
        return Some(format!(
            "{UNIT_START} {rune}: the world is {:?} — not calling",
            r.world
        ));
    }
    if let Some(s) = &r.skew {
        return Some(format!("{UNIT_START} {rune}: RELEASE SKEW — {s}"));
    }
    if r.capacity_by_rune.get(rune).unwrap_or(&r.capacity) != &Capacity::Clear {
        return Some(format!(
            "{UNIT_START} {rune}: the account's capacity is paused or unreadable — not calling"
        ));
    }
    (!r.runes.contains_key(rune)).then(|| format!("{UNIT_START} {rune}: no rune in the runes"))
}

/// A rune whose start did not happen is uncalled, whatever the plan meant.
fn leave_uncalled(carry: &mut Carry, rune: &str, why: String) {
    carry
        .uncalled
        .get_or_insert_with(BTreeMap::new)
        .insert(rune.to_string(), why);
}

/// What a `preempt` asks the runner to stop, and its log line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preempt {
    pub rune: String,
    pub bead: String,
    pub express: String,
    pub at_ms: u64,
}

/// What a `hold_lift` lifts a hold on: the band that cleared, and when.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HoldLift {
    pub id: String,
    pub band: serde_json::Value,
    pub at_ms: u64,
}

/// The observe's input: the config it reads the world with, the claim answers it may reuse,
/// and the claim view the scheduler fetched for this turn; or, for the re-check, the runes
/// about to be started.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ObserveIn {
    pub pinned: BTreeMap<String, String>,
    pub reading: Option<Reading>,
    pub claimable: Option<String>,
    pub recheck: Option<Vec<String>>,
}

/// The config keys' values, handed to the observe.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub pinned: BTreeMap<String, String>,
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![Ask::read(CLAIMABLE, vec![Arg::text("claimable")])],
        }
    }
}

/// One turn's answer as it is built: the carry, what it asks for, and the times it names.
struct Turn {
    carry: Carry,
    effects: Vec<Effect>,
    wakes: Vec<u64>,
}

impl Turn {
    fn from(carried: &Carry) -> Turn {
        Turn {
            carry: carried.clone(),
            effects: vec![],
            wakes: vec![],
        }
    }

    /// Moves the machine; a move the table refuses leaves it where it is and says so.
    fn step(&mut self, trigger: Trigger) -> bool {
        match step(self.carry.state, trigger) {
            Ok(to) => {
                self.carry.state = to;
                true
            }
            Err(_) => false,
        }
    }

    fn request(&mut self, name: &str, key: &str, input: String) {
        let deadline_ms = ACTS
            .iter()
            .find(|(n, _)| *n == name)
            .map_or(OBSERVE_DEADLINE_MS, |(_, d)| *d);
        self.effects.push(Effect::Request(Request {
            name: name.into(),
            key: key.into(),
            input,
            deadline_ms,
        }));
    }

    fn metric(&mut self, rune: &str, ok: bool) {
        self.effects.push(Effect::Probe(Request {
            name: METRIC.into(),
            key: METRIC.into(),
            input: serde_json::json!({"rune": rune, "result": if ok { "ok" } else { "failed" }})
                .to_string(),
            deadline_ms: 1_000,
        }));
    }

    fn leg(&self, unit: &str) -> Option<Leg> {
        self.carry
            .in_flight
            .contains_key(unit)
            .then(|| self.carry.legs.get(unit).copied().unwrap_or(Leg::Running))
    }

    /// Moves `unit`'s leg; one that has ran leaves the units in flight.
    fn step_leg(&mut self, unit: &str, trigger: LegTrigger) {
        let Some(Ok(to)) = self.leg(unit).map(|leg| step_leg(leg, trigger)) else {
            return;
        };
        if to == Leg::Ran {
            self.carry.in_flight.remove(unit);
            self.carry.legs.remove(unit);
        } else {
            self.carry.legs.insert(unit.to_string(), to);
        }
    }

    fn decision(self) -> Decision<Carry> {
        Decision {
            effects: self.effects,
            carry: self.carry,
            next_wake_ms: self.wakes.into_iter().min(),
        }
    }
}

/// Whether `asked` was the re-check rather than a pass's observe.
fn rechecking(asked: &Asked) -> bool {
    serde_json::from_str::<ObserveIn>(&asked.input).is_ok_and(|o| o.recheck.is_some())
}

/// The items the claim view marks for publishing again, each with the judgement it marks.
fn stale_readiness(view: &str) -> Vec<(String, u64)> {
    let view: serde_json::Value = serde_json::from_str(view).unwrap_or_default();
    view["beads"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| Some((b["bead_id"].as_str()?.to_string(), b["republish"].as_u64()?)))
        .collect()
}

fn json<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

impl Decide {
    /// A wake: the observe is asked for, with the claim view this turn was handed.
    fn wake(&self, input: &Input<'_, Carry, Config>, turn: &mut Turn, trigger: Trigger) {
        if !turn.step(trigger) {
            return;
        }
        let view = input.facts.ok().and_then(|f| f.read(CLAIMABLE).ok());
        let observe = ObserveIn {
            pinned: input.config.pinned.clone(),
            reading: turn.carry.reading.clone(),
            claimable: view.map(str::to_string),
            recheck: None,
        };
        turn.effects.push(Effect::Probe(Request {
            name: OBSERVE.into(),
            key: OBSERVE.into(),
            input: json(&observe),
            deadline_ms: OBSERVE_DEADLINE_MS,
        }));
        if let Some(view) = view {
            self.republish(input.now_ms, turn, stale_readiness(view));
        }
    }

    /// One call at a time; one unanswered past its deadline is taken as lost. A judgement is
    /// named once: one that judging again left as it was is not asked about on every wake.
    fn republish(&self, now_ms: u64, turn: &mut Turn, marked: Vec<(String, u64)>) {
        let still: BTreeSet<&String> = marked.iter().map(|(id, _)| id).collect();
        turn.carry.asked.retain(|id, _| still.contains(id));
        if let Some(since) = turn.carry.publishing_since_ms {
            if now_ms < since.saturating_add(REPUBLISH_DEADLINE_MS) {
                return;
            }
            turn.carry.asked.clear();
        }
        let new: Vec<(String, u64)> = marked
            .into_iter()
            .filter(|(id, rev)| turn.carry.asked.get(id) != Some(rev))
            .take(MOST_REPUBLISHED)
            .collect();
        if new.is_empty() {
            return;
        }
        let ids: Vec<&str> = new.iter().map(|(id, _)| id.as_str()).collect();
        turn.effects.push(Effect::Request(Request::store_call(
            &format!("{NAME}:republish:{now_ms}"),
            &[REPUBLISH, "--changed", &ids.join(",")],
            REPUBLISH_DEADLINE_MS,
        )));
        turn.carry.publishing_since_ms = Some(now_ms);
        turn.carry.asked.extend(new);
    }

    fn republish_answered(&self, turn: &mut Turn, asked: &Asked, outcome: &Outcome) {
        turn.carry.publishing_since_ms = None;
        // A call that did not succeed is asked again.
        if !matches!(outcome, Outcome::Succeeded(_)) {
            let argv = decider::store_argv(&asked.input).unwrap_or_default();
            for id in argv.last().map_or("", String::as_str).split(',') {
                turn.carry.asked.remove(id);
            }
        }
        let failure = match outcome {
            Outcome::Succeeded(_) => None,
            Outcome::Failed(why) => Some(why.clone()),
            Outcome::TimedOut {
                lost_at_restart: false,
            } => Some("timed out".to_string()),
            Outcome::TimedOut {
                lost_at_restart: true,
            }
            | Outcome::Shadowed => return,
        };
        if let Some(why) = failure.as_ref().filter(|_| failure != turn.carry.publish_failure) {
            turn.effects.push(Effect::Emit {
                stream: STREAM.into(),
                tag: PUBLISH_FAILED.into(),
                body: format!("readiness not published: {why}"),
            });
        }
        turn.carry.publish_failure = failure;
    }

    fn ran(&self, input: &Input<'_, Carry, Config>, turn: &mut Turn, body: &str) {
        let Some(ran) = UnitRan::from_event_kind(&EventKind::new(UNIT_RAN, body)) else {
            return;
        };
        if ran.key_for(NAME).is_none() {
            turn.step(Trigger::UnitRanForeign);
            return;
        }
        turn.step_leg(&ran.handle.name, LegTrigger::UnitRan);
        self.wake(input, turn, Trigger::UnitRan);
    }

    fn answered(
        &self,
        input: &Input<'_, Carry, Config>,
        turn: &mut Turn,
        asked: &Asked,
        outcome: &Outcome,
    ) {
        match asked.name.as_str() {
            OBSERVE if rechecking(asked) => self.rechecked(input.now_ms, turn, outcome),
            OBSERVE => self.observed(input, turn, outcome),
            UNIT_START => self.start_answered(input.now_ms, turn, asked, outcome),
            decider::STORE_CALL => self.republish_answered(turn, asked, outcome),
            _ => {}
        }
    }

    fn observed(&self, input: &Input<'_, Carry, Config>, turn: &mut Turn, outcome: &Outcome) {
        let snap = match outcome {
            Outcome::Succeeded(body) => serde_json::from_str::<Snapshot>(body).ok(),
            _ => None,
        };
        match snap {
            Some(snap) if turn.step(Trigger::ProbeOk) => self.pass(input, turn, &snap),
            Some(_) => {}
            None => {
                turn.step(Trigger::ProbeFailed);
            }
        }
    }

    /// Each start the re-check still allows is asked for; one it refuses is recorded and counted
    /// as a failed start.
    fn rechecked(&self, now_ms: u64, turn: &mut Turn, outcome: &Outcome) {
        let recheck = match outcome {
            Outcome::Succeeded(body) => serde_json::from_str::<Recheck>(body).ok(),
            _ => None,
        };
        let trigger = if recheck.is_some() {
            Trigger::RecheckOk
        } else {
            Trigger::RecheckFailed
        };
        if !turn.step(trigger) {
            return;
        }
        let starts = std::mem::take(&mut turn.carry.starting);
        let Some(recheck) = recheck else {
            return;
        };
        for start in starts {
            let Ok(unit) = unit_model::unit_name(NAME, &start.key) else {
                continue;
            };
            if let Some(why) = start_refusal(&start.rune, &recheck) {
                turn.carry.last_start = Some(LastStart {
                    unit,
                    rune: start.rune.clone(),
                    ok: false,
                    detail: Some(why.clone()),
                    at_ms: now_ms,
                });
                leave_uncalled(&mut turn.carry, &start.rune, why);
                turn.metric(&start.rune, false);
                continue;
            }
            turn.carry
                .in_flight
                .insert(unit.clone(), start.rune.clone());
            turn.carry.legs.insert(unit.clone(), Leg::Started);
            turn.request(UNIT_START, &unit, json(&start));
        }
    }

    /// A start's answer moves its leg and is recorded and counted; one lost at a restart may
    /// have started and one shadowed did not run, so for either the next observe says what runs.
    fn start_answered(&self, now_ms: u64, turn: &mut Turn, asked: &Asked, outcome: &Outcome) {
        let Ok(start) = serde_json::from_str::<Start>(&asked.input) else {
            return;
        };
        let unit = unit_model::unit_name(NAME, &start.key).ok();
        let (trigger, detail) = match outcome {
            Outcome::Succeeded(_) => (LegTrigger::StartOk, None),
            Outcome::Failed(why) => (LegTrigger::StartFailed, Some(why.clone())),
            Outcome::TimedOut {
                lost_at_restart: false,
            } => (LegTrigger::StartFailed, Some("timed out".to_string())),
            Outcome::TimedOut {
                lost_at_restart: true,
            }
            | Outcome::Shadowed => return,
        };
        if let Some(unit) = &unit {
            turn.step_leg(unit, trigger);
        }
        let ok = trigger == LegTrigger::StartOk;
        if let Some(why) = &detail {
            leave_uncalled(
                &mut turn.carry,
                &start.rune,
                format!("{UNIT_START} {} failed: {why}", start.rune),
            );
        }
        turn.carry.last_start = Some(LastStart {
            unit: unit.unwrap_or_default(),
            rune: start.rune.clone(),
            ok,
            detail,
            at_ms: now_ms,
        });
        turn.metric(&start.rune, ok);
    }

    /// One pass over what the observe read: the holds to lift, the dwarf to preempt and the
    /// runes to call, each started once the re-check allows it.
    fn pass(&self, input: &Input<'_, Carry, Config>, turn: &mut Turn, snap: &Snapshot) {
        let now_ms = input.now_ms;
        let p = plan::plan(&call_world(snap));
        let before = turn.carry.clone();
        let next = &mut turn.carry;
        next.in_flight
            .retain(|unit, _| snap.live_units.contains(unit));
        let in_flight = next.in_flight.clone();
        next.legs.retain(|unit, _| in_flight.contains_key(unit));
        next.refusal = p.refusal.clone();
        next.room_since_ms = if p.task_room == Some(0) {
            None
        } else {
            before.room_since_ms.or(Some(now_ms))
        };
        next.room_at_ms = Some(now_ms);
        next.bound = Some(p.bound.clone());
        next.holds = hold_verdict(snap).1;
        next.split = Some(fleet_split(snap, now_ms));
        next.task_limit = p.task_limit.clone();
        next.uncalled = Some(p.uncalled.clone());
        next.open_room = Some(p.open_room);
        next.slot_refusal = p.slot_refusal.clone();
        next.reading = snap.read_at.clone().map(|at| Reading {
            at,
            ready_by_rune: snap.ready_by_rune.clone(),
            waiting_by_rune: snap.waiting_by_rune.clone(),
            urgent: snap.urgent.clone(),
            express_ready: snap.express_ready,
        });
        for (hold, band) in hold_verdict(snap).0 {
            let lift = HoldLift {
                id: hold.id.clone(),
                band,
                at_ms: now_ms,
            };
            turn.request(HOLD_LIFT, &hold.id, json(&lift));
        }
        if let Some(x) = &p.preempt {
            let key = format!("{}:{}", x.bead, x.express);
            let input = json(&Preempt {
                rune: x.rune.clone(),
                bead: x.bead.clone(),
                express: x.express.clone(),
                at_ms: now_ms,
            });
            turn.request(PREEMPT, &key, input.clone());
            turn.request(PREEMPT_LOG, &key, input);
        }
        let starts: Vec<Start> = p
            .calls
            .iter()
            .enumerate()
            .map(|(n, c)| Start {
                rune: c.rune.clone(),
                key: format!("{}-{now_ms}-{n}", c.rune),
                require_express: c.require_express,
            })
            .filter(|s| unit_model::unit_name(NAME, &s.key).is_ok())
            .collect();
        let runes: Vec<String> = starts.iter().map(|s| s.rune.clone()).collect();
        turn.carry.starting = starts;
        if runes.is_empty() {
            turn.step(Trigger::NoCalls);
        } else if turn.step(Trigger::Calls) {
            let recheck = ObserveIn {
                pinned: input.config.pinned.clone(),
                recheck: Some(runes),
                ..ObserveIn::default()
            };
            turn.effects.push(Effect::Probe(Request {
                name: OBSERVE.into(),
                key: OBSERVE.into(),
                input: json(&recheck),
                deadline_ms: OBSERVE_DEADLINE_MS,
            }));
        }
        for r in &snap.start_refusals {
            if !before.start_refusals.contains(r) {
                turn.effects.push(Effect::Emit {
                    stream: STREAM.into(),
                    tag: START_REFUSED.into(),
                    body: r.text.clone(),
                });
            }
        }
        turn.carry.start_refusals = snap.start_refusals.clone();
        if turn.carry.refusal != before.refusal {
            if let Some(why) = &turn.carry.refusal {
                turn.effects.push(Effect::Emit {
                    stream: STREAM.into(),
                    tag: REFUSED.into(),
                    body: why.clone(),
                });
            }
        }
        // With no refusal of the whole pass to carry it, a rune newly out of room is said here.
        if turn.carry.refusal.is_none() {
            for (rune, why) in &p.uncalled {
                let said = before.uncalled.as_ref().and_then(|u| u.get(rune));
                if *why == plan::no_room(rune) && said != Some(why) {
                    turn.effects.push(Effect::Emit {
                        stream: STREAM.into(),
                        tag: REFUSED.into(),
                        body: why.clone(),
                    });
                }
            }
        }
        turn.wakes.extend(due(snap, now_ms));
        // A new reading or a window's reset can make room, and neither wakes the task.
        if snap.sign_in_room.values().any(|n| *n == 0) {
            turn.wakes.push(now_ms.saturating_add(CADENCE_MS));
        }
    }
}

/// The soonest time after `now_ms` the clock alone changes what a pass would read: a snooze or
/// deferral ending, a capacity pause ending, a stack-conflict marker ageing out of its block.
fn due(snap: &Snapshot, now_ms: u64) -> Option<u64> {
    let at = |s: i64| u64::try_from(s.saturating_mul(1000)).ok();
    snap.read_at
        .iter()
        .filter_map(|r| r.until_s)
        .chain(snap.capacity_ends_s)
        .filter_map(at)
        .chain(snap.marker_ends_ms.iter().copied())
        .filter(|t| *t > now_ms)
        .min()
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;
    const HEARS: &'static [&'static str] = &[CALL_WANTED, UNIT_RAN];
    const NOTES: &'static [&'static str] = &[REFUSED, START_REFUSED, PUBLISH_FAILED];
    const TOPICS: &'static [&'static str] = &["world/state", "stop/#", "throttle/queue"];
    const ROWS: &'static [Row] = &[
        Row::Field("state"),
        Row::Field("refusal"),
        Row::Field("room_since_ms"),
        Row::Field("bound"),
        Row::Field("holds"),
        Row::Field("split"),
        Row::Field("task_limit"),
        Row::Field("open_room"),
        Row::Field("slot_refusal"),
        Row::Field("reading"),
        Row::Field("last_start"),
        Row::Field("start_refusals"),
        Row::Field("publishing_since_ms"),
        Row::Map("asked"),
        Row::Field("publish_failure"),
        Row::Field("starting"),
        Row::Map("in_flight"),
        Row::Map("legs"),
        Row::Map("uncalled"),
    ];
    const WATCHES: &'static [Watch] = &[
        Watch::TreeTo(Root::Run, 0),
        Watch::UnderTo(Root::Run, "stack-conflict", 0),
        Watch::ReleaseDirs,
        Watch::RunesDir,
        Watch::PersonaTreeTo("", 0),
        Watch::AgentDirs,
        Watch::RepoMap,
        Watch::ConfigLayers,
        Watch::UnderTo(Root::Run, "worktree", 1),
        Watch::BuildBases(2),
    ];

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let pinned = KEYS
            .iter()
            .map(|k| values.get(k).map(|v| (k.to_string(), v.to_string())))
            .collect::<Result<_, _>>()?;
        Ok(Config { pinned })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let mut turn = Turn::from(input.carried);
        match input.event {
            Event::Woke => self.wake(input, &mut turn, Trigger::Tick),
            Event::Heard { tag, .. } if tag == CALL_WANTED => {
                self.wake(input, &mut turn, Trigger::CallWanted)
            }
            Event::Heard { tag, body } if tag == UNIT_RAN => self.ran(input, &mut turn, body),
            Event::Heard { .. } => {}
            Event::Answered { asked, outcome } => self.answered(input, &mut turn, asked, outcome),
        }
        turn.decision()
    }
}

#[cfg(test)]
mod tests;
