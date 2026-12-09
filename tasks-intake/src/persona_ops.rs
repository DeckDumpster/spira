//! `persona.ops`: the Ops persona's sweep. Replaces `spira-ops-prod.service`
//! (`dwarf --home <prod> ops --sweep --prompt -`), timer
//! 5 min. Pattern P2: a multi-state machine whose long leg, the Ops claude session, is a transient
//! unit started by `unit.start` and finished by the `unit.ran` the units source submits.
//! Contract: `wiki/projects/spira/designs/tasks/persona-ops.md`. The sweep's steps are
//! `dwarf::ops_sweep`'s, called as a library; the session is a transient unit.
//!
//! Two shapes the runtime forces, both visible in [`PersonaOps::handle`]: `Observing` is never
//! journaled (an idle tick must journal nothing, so the observe's answer is decided from a
//! persisted `Idle`); and a `unit.ran` arrives on the `units` stream, where every command it
//! yields is journaled, so the carry is read as the latest `persona.ops.state` on either
//! stream ([`carry_of`]). A unit that never reports its end leaves the machine in `Running`
//! (then `Stopping` at the deadline) until it does.
//!
//! # Tick
//!
//! Runs on `persona/ops/pass` and what [`files`] names, at a pause's end, when a session ends, and a cadence after a red
//! start (`SPIRA_RUNTIME_PERSONA_OPS_SECS`). Single-flight: a tick in any state but
//! [`State::Idle`] is refused naming the state. Incident claims come through `sentinel.call`.
//!
//! # Observe
//!
//! `persona.ops.observe` returns a [`Snapshot`]: `halted` (the world's halt), `rune_present`
//! (`runes/ops.rune`), `prompt_head` and `prompt` (the sweep `watch.tower` last said it wants on
//! `persona/ops/pass`, carried; empty when it said nominal or nothing), `live` and `max` (`live` from the scheduler's own unit table, S6
//! `unit.facts`; `RUNE_SINGLE_FLIGHT`), `draining` (`world.draining`) and `pause` (the capacity
//! pause: open, paused, or unknown, which fails closed).
//!
//! # Decide
//!
//! `decide(carry, input) -> Result<(carry', acts), refusal>` is pure over the table
//! [`TRANSITIONS`]. Carry is `{ state, run_id, name, started_at }`. Outcome rule kept from
//! `sweep.rs`: a trace segment whose outcome is `unlanded` or `killed` counts as rc 0; every other
//! result keeps its rc. Fixtures (T5) come from `dwarf/src/sweep.rs` over its `Seam`: capacity,
//! draining, paused, statute-missing, normal, unlanded→0.
//!
//! # Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `persona.ops.observe` | host | 10 s | (probe) | nothing; an unreadable pause reads `Unknown` |
//! | `persona.ops.intake_install` | host | 60 s (unverified) | `ops/<run_id>/intake` | `SPIRA_ALERT_GLOB` unset: a no-op |
//! | `persona.ops.brief` | host | 30 s | `ops/<run_id>/brief` | a missing core statute; an unresolvable persona model |
//! | `unit.start` (shared) | unit | 2000 s; the session's wall is `RUNE_TIMEOUT_SECONDS` | `ops/<run_id>` as the unit key | a unit of that name already active |
//! | `unit.stop` (shared) | unit | 30 s | `ops/<run_id>/stop` | a unit not running (done) |
//! | `persona.ops.ledger` | host | 5 s | `ops/<run_id>/<awake or done>` | nothing |
//! | `persona.ops.cleanup` | host | 5 s | `ops/<run_id>/cleanup` | a missing `SPIRA_OPS_SWEEP_KEEP_DAYS` or `SPIRA_RESULTS_PRUNE_MAX` (after the brief files are removed); also prunes `sweep-ops-*` older than the keep window |
//!
//! The `unit.start` input carries the claude argv, stdin from the task file, the log
//! `sweep-ops-<id>.log`, and `SPIRA_DWARF`, `BEADS_ACTOR` and `GIT_*`. The lease side thread goes;
//! liveness comes from the unit. `unit.ran` arrives on the `units` stream and is recognised by
//! `UnitRan::key_for(NAME)`; carrying the state back on [`STREAM`] is part of the port.
//!
//! # Topics
//!
//! `persona/ops/pass` is heard message by message, not as the tick's coalesced delivery: a
//! session's `finished` must not replace a `wanted` that came just before it. The prompt the unit
//! reads is the brief's task file, written from the carried payload.
//!
//! The harness-red line is a condition, retained on
//! `watch/persona.ops/all` until a session starts or the failing line changes.
//!
//! # Silence
//!
//! The idle tick is Observing → Idle on no wanted sweep, halted, rune absent, or a snapshot head
//! already swept (its session started): the probe only,
//! no ledger line, no Emit. Today's nominal `ops.log` line is dropped.
//!
//! # Replaces
//!
//! `spira-ops-prod.service` and `.timer` and their manifest rows; children `world guard`,
//! `release intake install`, `bash lib.sh _dwarf_snapshot`,
//! `strand dwarf-count`, `bdq memories`, the capacity probe; only `claude` survives, inside the
//! unit. Pinned config: [`KEYS`]; `persona.ops.model` and the `RUNE_*` keys come from the toml
//! persona table and the rune file (unverified that `cfg` reads them).
//!
//! # Reverse
//!
//! Release rollback restores the unit and timer; Observe mode shadows every effect and no session
//! starts.

use crate::Host;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use task_kernel::Settings;

use runtime::event::*;
use runtime::sources::UNITS_STREAM;
use runtime::units::{
    Exit, UnitHandle, UnitRan, UnitSpec, UnitState, UNIT_RAN, UNIT_START, UNIT_STOP,
};
use runtime::{TopicChanged, TOPIC_CHANGED, TOPIC_STREAM};
use serde::{Deserialize, Serialize};
use spira_pub::persona::{self, Pass};

use super::{commands, Transition};
use task_kernel::answers::{answered_effect, WATCH_PUBLISH};
use task_kernel::watch_topics::{self, Standing, Watched};

pub const NAME: &str = "persona.ops";
pub const STREAM: &str = "task.persona.ops";
pub const TICK: EventKindTag = "ops.tick";
pub const DEADLINE: EventKindTag = "ops.deadline";
pub const STATE: EventKindTag = "persona.ops.state";

pub const OBSERVE: &str = "persona.ops.observe";
pub const INTAKE_INSTALL: &str = "persona.ops.intake_install";
pub const BRIEF: &str = "persona.ops.brief";
pub const LEDGER: &str = "persona.ops.ledger";
pub const CLEANUP: &str = "persona.ops.cleanup";
pub const EFFECTS: &[&str] = &[
    OBSERVE,
    INTAKE_INSTALL,
    BRIEF,
    UNIT_START,
    UNIT_STOP,
    LEDGER,
    CLEANUP,
    WATCH_PUBLISH,
];

/// Cadences of harness-reds with one failing line before it is held on the topic.
pub const RED_ASK_AT: u32 = 3;

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_PERSONA_OPS_SECS";
/// `BD_TIMEOUT` is dropped: no step of the sweep calls bd with a deadline any more (statutes
/// come over the store's socket).
pub const KEYS: &[&str] = &[
    CADENCE_KEY,
    "SPIRA_AGENT",
    "SPIRA_MEMORIES_CACHE",
    "SPIRA_MEMORIES_CACHE_AGE",
    "SPIRA_STATUTE_CORE",
    "SPIRA_STATUTE_CORE_LOCAL",
    "SPIRA_BDQ_CONN_RETRIES",
    "SPIRA_ALERT_GLOB",
    "SPIRA_RUN",
    "SPIRA_OPS_SWEEP_KEEP_DAYS",
    "SPIRA_RESULTS_PRUNE_MAX",
];

/// The persona's rune.
pub const RUNE: &str = "ops";

const OBSERVE_DEADLINE_MS: u64 = 10_000;
const PREPARE_DEADLINE_MS: u64 = 60_000;
const BRIEF_DEADLINE_MS: u64 = 30_000;
/// The unit's `TimeoutStartSec`: the session is stopped if it has not ended by then.
const RUN_DEADLINE_MS: u64 = 2_000_000;
const STOP_DEADLINE_MS: u64 = 30_000;
const HOST_DEADLINE_MS: u64 = 5_000;
const TRACE_MARK: &str = "=== spira attempt";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Pause {
    Open,
    Paused { left_s: u64 },
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub halted: bool,
    pub rune_present: bool,
    pub prompt_head: String,
    pub prompt: String,
    pub live: u32,
    pub max: u32,
    pub draining: bool,
    pub pause: Pause,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum State {
    #[default]
    Idle,
    Observing,
    Preparing,
    Briefing,
    Starting,
    Running,
    Stopping,
    Recording,
}

/// `persona.ops.state`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    pub state: State,
    pub run_id: Option<String>,
    pub name: Option<String>,
    pub started_at: Option<u64>,
    /// Consecutive harness-reds whose failing line is `red_why`.
    pub red: u32,
    pub red_why: Option<String>,
    /// When the first red of the run with this line came.
    #[serde(default)]
    pub red_since: Option<u64>,
    /// The head of the snapshot this run is for.
    #[serde(default)]
    pub head: Option<String>,
    /// The head of the last snapshot whose session started.
    #[serde(default)]
    pub swept_head: Option<String>,
    #[serde(default)]
    pub watch: Watched,
    /// The prompt of the sweep last said wanted.
    #[serde(default)]
    pub wanted: Option<String>,
    /// The prompt of the run in flight.
    #[serde(default)]
    pub sweeping: Option<String>,
    /// Counts recorded changes: the carry is written on whichever stream the event came from, and the newest is the highest.
    #[serde(default)]
    pub rev: u64,
}

/// What the machine is handed: its tick, the observe answer, an effect's outcome by name, its
/// unit's end (with the trace segment's outcome, for the unlanded/killed→0 rule), or its deadline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    Tick,
    Observed(Snapshot),
    Succeeded {
        effect: String,
        body: String,
    },
    Failed {
        effect: String,
        error: String,
    },
    UnitRan {
        ran: UnitRan,
        outcome: Option<String>,
    },
    Deadline,
}

/// The Decide table of the contract, one row per legal (state, on) pair.
pub const TRANSITIONS: &[Transition<State>] = &[
    Transition {
        from: State::Idle,
        on: "tick",
        to: State::Observing,
        effects: &[OBSERVE],
    },
    Transition {
        from: State::Observing,
        on: "skip",
        to: State::Idle,
        effects: &[],
    },
    Transition {
        from: State::Observing,
        on: "busy",
        to: State::Idle,
        effects: &[LEDGER],
    },
    Transition {
        from: State::Observing,
        on: "go",
        to: State::Preparing,
        effects: &[INTAKE_INSTALL],
    },
    Transition {
        from: State::Preparing,
        on: "prepared",
        to: State::Briefing,
        effects: &[BRIEF],
    },
    Transition {
        from: State::Briefing,
        on: "statute-missing",
        to: State::Idle,
        effects: &[LEDGER],
    },
    Transition {
        from: State::Briefing,
        on: "no-argv",
        to: State::Recording,
        effects: &[LEDGER, CLEANUP],
    },
    Transition {
        from: State::Briefing,
        on: "briefed",
        to: State::Starting,
        effects: &[UNIT_START],
    },
    Transition {
        from: State::Starting,
        on: "started",
        to: State::Running,
        effects: &[LEDGER],
    },
    Transition {
        from: State::Starting,
        on: "start-failed",
        to: State::Recording,
        effects: &[LEDGER, CLEANUP],
    },
    Transition {
        from: State::Running,
        on: "unit.ran",
        to: State::Recording,
        effects: &[LEDGER, CLEANUP],
    },
    Transition {
        from: State::Running,
        on: "deadline",
        to: State::Stopping,
        effects: &[UNIT_STOP],
    },
    Transition {
        from: State::Stopping,
        on: "unit.ran",
        to: State::Recording,
        effects: &[LEDGER, CLEANUP],
    },
    Transition {
        from: State::Recording,
        on: "recorded",
        to: State::Idle,
        effects: &[],
    },
];

/// The machine's next state on `on`, or a refusal naming the state it is in.
pub fn step(from: State, on: &str) -> Result<State, String> {
    TRANSITIONS
        .iter()
        .find(|t| t.from == from && t.on == on)
        .map(|t| t.to)
        .ok_or_else(|| format!("{NAME}: no transition from {from:?} on {on}"))
}

/// One `dwarf-ledger.log` line: `awake ops <detail>`, or `done ops sweep rc=<rc> status=<detail>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerLine {
    pub what: String,
    pub detail: String,
    pub rc: Option<i32>,
    pub run_id: Option<String>,
    #[serde(default)]
    pub why: Option<String>,
    /// The whole error `why` is the first line of; written to `ops.log` only.
    #[serde(default)]
    pub error: Option<String>,
}

/// `persona.ops.brief`'s input: the run it is for, and the prompt it sweeps.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefAsk {
    #[serde(default)]
    pub prompt: String,
    pub run_id: String,
}

fn spec<T: Serialize>(name: &str, key: String, body: &T, deadline_ms: u64) -> EffectSpec {
    EffectSpec::keyed(
        name,
        key,
        serde_json::to_string(body).unwrap_or_default(),
        deadline_ms,
    )
}

fn run_of(carry: &Carry) -> &str {
    carry.run_id.as_deref().unwrap_or_default()
}

fn ledger(carry: &Carry, what: &str, detail: &str, rc: Option<i32>) -> EffectSpec {
    spec(
        LEDGER,
        format!("ops/{}/{what}", run_of(carry)),
        &LedgerLine {
            what: what.into(),
            detail: detail.into(),
            rc,
            run_id: carry.run_id.clone(),
            why: None,
            error: None,
        },
        HOST_DEADLINE_MS,
    )
}

/// The carry of an attempt that ended without a session: the red count outlives it.
fn fresh(carry: &Carry, state: State) -> Carry {
    Carry {
        state,
        red: carry.red,
        red_why: carry.red_why.clone(),
        red_since: carry.red_since,
        swept_head: carry.swept_head.clone(),
        wanted: carry.wanted.clone(),
        rev: carry.rev,
        ..Carry::default()
    }
}

/// A sweep that failed before its session started: the ledger line carrying why, the brief
/// files' removal.
fn harness_red(carry: &Carry, state: State, error: &str) -> (Carry, Vec<EffectSpec>) {
    let why = error
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or(error)
        .to_string();
    let red = if carry.red_why.as_deref() == Some(why.as_str()) {
        carry.red + 1
    } else {
        1
    };
    let mut line = ledger(carry, "done", "harness-red", Some(1));
    line.input = serde_json::to_string(&LedgerLine {
        what: "done".into(),
        detail: "harness-red".into(),
        rc: Some(1),
        run_id: carry.run_id.clone(),
        why: Some(why.clone()),
        error: Some(error.to_string()),
    })
    .unwrap_or_default();
    let acts = vec![
        line,
        spec(
            CLEANUP,
            format!("ops/{}/cleanup", run_of(carry)),
            &carry.run_id,
            HOST_DEADLINE_MS,
        ),
    ];
    (
        Carry {
            state,
            red,
            red_why: Some(why),
            ..carry.clone()
        },
        acts,
    )
}

/// What the topic holds: the reds, once the first came `RED_ASK_AT - 1` cadences ago. A carry from before `red_since` counts its reds.
fn standing(watch: &Watched, next: &Carry, now: u64, interval_ms: u64) -> Vec<Standing> {
    let long_enough = next.red_since.map_or(next.red >= RED_ASK_AT, |since| {
        now.saturating_sub(since) >= u64::from(RED_ASK_AT - 1) * interval_ms
    });
    let why = next
        .red_why
        .as_deref()
        .filter(|_| next.red > 0 && long_enough);
    why.map(|why| watch.kept(why, "all", || red_line(why)))
        .into_iter()
        .collect()
}

fn red_line(why: &str) -> String {
    format!("the ops sweep has failed to start {RED_ASK_AT} times running: {why} (run/ops.log, run/dwarf-ledger.log)")
}

fn with(carry: &Carry, state: State) -> Carry {
    Carry {
        state,
        ..carry.clone()
    }
}

/// The rc a finished session is recorded with: an unlanded or killed segment is 0
/// (`dwarf/src/sweep.rs`), a stopped session 124, otherwise its exit.
fn rc_of(ran: &UnitRan, outcome: Option<&str>, stopped: bool) -> i32 {
    if matches!(outcome, Some("unlanded" | "killed")) {
        return 0;
    }
    if stopped {
        return 124;
    }
    match ran.exit {
        Exit::Code(c) => c,
        Exit::Signal(s) => 128 + s,
        Exit::Unknown => 1,
    }
}

/// The pure decision: the next carry and the acts, or a refusal naming the state.
pub fn decide(carry: &Carry, input: &Input) -> Result<(Carry, Vec<EffectSpec>), String> {
    let s = carry.state;
    let go = |on: &str| step(s, on);
    let out = match input {
        Input::Tick => (
            with(carry, go("tick")?),
            vec![EffectSpec::probe(
                OBSERVE,
                String::new(),
                OBSERVE_DEADLINE_MS,
            )],
        ),
        Input::Observed(snap) => {
            if snap.halted
                || !snap.rune_present
                || snap.prompt_head.trim().is_empty()
                || carry.swept_head.as_deref() == Some(snap.prompt_head.trim())
            {
                (fresh(carry, go("skip")?), vec![])
            } else if snap.live >= snap.max || snap.draining || snap.pause != Pause::Open {
                let why = if snap.live >= snap.max {
                    "capacity"
                } else if snap.draining {
                    "draining"
                } else {
                    "paused"
                };
                (
                    fresh(carry, go("busy")?),
                    vec![ledger(carry, "awake", why, None)],
                )
            } else {
                let next = Carry {
                    head: Some(snap.prompt_head.trim().to_string()),
                    sweeping: Some(snap.prompt.clone()),
                    ..with(carry, go("go")?)
                };
                (
                    next,
                    vec![EffectSpec::keyed(
                        INTAKE_INSTALL,
                        format!("ops/{}/intake", run_of(carry)),
                        String::new(),
                        PREPARE_DEADLINE_MS,
                    )],
                )
            }
        }
        Input::Succeeded { effect, .. } | Input::Failed { effect, .. }
            if effect == LEDGER
                || effect == UNIT_STOP
                || (effect == INTAKE_INSTALL && s != State::Preparing) =>
        {
            (carry.clone(), vec![])
        }
        Input::Succeeded { effect, .. } | Input::Failed { effect, .. }
            if effect == INTAKE_INSTALL =>
        {
            let ask = BriefAsk {
                prompt: carry.sweeping.clone().unwrap_or_default(),
                run_id: carry.run_id.clone().unwrap_or_default(),
            };
            (
                with(carry, go("prepared")?),
                vec![spec(
                    BRIEF,
                    format!("ops/{}/brief", run_of(carry)),
                    &ask,
                    BRIEF_DEADLINE_MS,
                )],
            )
        }
        Input::Succeeded { effect, body } if effect == BRIEF => {
            let next = go("briefed")?;
            let b: dwarf::ops_sweep::SweepBrief = serde_json::from_str(body)
                .map_err(|e| format!("{NAME}: the brief's answer is unreadable: {e}"))?;
            if b.argv.is_empty() {
                return Ok(harness_red(
                    carry,
                    go("no-argv")?,
                    "the brief returned no argv",
                ));
            }
            let key = carry
                .run_id
                .clone()
                .ok_or_else(|| format!("{NAME}: {s:?} has no run id"))?;
            let unit = UnitSpec {
                task: NAME.into(),
                key,
                argv: b.argv,
                env: b.env,
                cwd: b.sys_file.parent().map(Path::to_path_buf),
            };
            (
                Carry {
                    state: next,
                    name: Some(b.name),
                    ..carry.clone()
                },
                vec![spec(
                    UNIT_START,
                    format!("ops/{}", run_of(carry)),
                    &unit,
                    RUN_DEADLINE_MS,
                )],
            )
        }
        Input::Failed { effect, error } if effect == BRIEF => {
            if error.contains(dwarf::ops_sweep::STATUTE_MISSING) {
                (
                    fresh(carry, go("statute-missing")?),
                    vec![ledger(carry, "awake", "statute-core-missing", None)],
                )
            } else {
                harness_red(carry, go("no-argv")?, error)
            }
        }
        Input::Succeeded { effect, .. } if effect == UNIT_START => (
            Carry {
                red: 0,
                red_why: None,
                swept_head: carry.head.clone(),
                ..with(carry, go("started")?)
            },
            vec![ledger(carry, "awake", "sweep", None)],
        ),
        Input::Failed { effect, error } if effect == UNIT_START => {
            harness_red(carry, go("start-failed")?, error)
        }
        Input::Succeeded { effect, .. } | Input::Failed { effect, .. } if effect == CLEANUP => {
            (fresh(carry, go("recorded")?), vec![])
        }
        Input::Succeeded { effect, .. } | Input::Failed { effect, .. } => {
            return Err(format!("{NAME}: {s:?} expects no outcome of {effect}"))
        }
        Input::UnitRan { ran, outcome } => {
            let stopped = s == State::Stopping;
            let next = go("unit.ran")?;
            let rc = rc_of(ran, outcome.as_deref(), stopped);
            (
                with(carry, next),
                vec![
                    ledger(carry, "done", "sweep", Some(rc)),
                    spec(
                        CLEANUP,
                        format!("ops/{}/cleanup", run_of(carry)),
                        &carry.run_id,
                        HOST_DEADLINE_MS,
                    ),
                ],
            )
        }
        Input::Deadline => {
            let next = go("deadline")?;
            let key = carry
                .run_id
                .clone()
                .ok_or_else(|| format!("{NAME}: {s:?} has no run id"))?;
            let h = UnitHandle::of(NAME, &key).map_err(|e| e.to_string())?;
            (
                with(carry, next),
                vec![spec(
                    UNIT_STOP,
                    format!("ops/{}/stop", run_of(carry)),
                    &h,
                    STOP_DEADLINE_MS,
                )],
            )
        }
    };
    Ok(out)
}

/// The latest `persona.ops.state` on the task's own stream, on `units`, where the commands a
/// `unit.ran` yields are journaled, or on the topic stream, where a heard sweep is recorded.
pub fn carry_of(view: &Projection) -> Carry {
    [STREAM, UNITS_STREAM, TOPIC_STREAM]
        .iter()
        .filter_map(|stream| {
            let e = view
                .events(&StreamKey((*stream).into()))
                .iter()
                .rev()
                .find(|e| e.kind.tag == STATE)?;
            let carry: Carry = serde_json::from_str(&e.kind.body).ok()?;
            Some((carry.rev, e.at, carry))
        })
        .max_by_key(|(rev, at, _)| (*rev, *at))
        .map(|(_, _, carry)| carry)
        .unwrap_or_default()
}

/// What a message on `persona/ops/pass` leaves wanted; `None` for one that says nothing about it.
fn heard_sweep(body: &str) -> Option<Option<String>> {
    let change = TopicChanged::parse(body).filter(|c| c.topic == persona::OPS_TOPIC)?;
    match persona::parse(&change.payload)? {
        Pass::Wanted { prompt, .. } => Some(Some(prompt)),
        Pass::Nominal { .. } => Some(None),
        Pass::Finished { .. } => None,
    }
}

/// `next` as it is recorded after `before`.
fn recorded_after(before: &Carry, next: Carry) -> Carry {
    let rev = before.rev + u64::from(next != *before);
    Carry { rev, ..next }
}

/// What a sweep reads off the disk and is woken by: the rune.
pub fn files(_: &impl Settings) -> Vec<PathBuf> {
    spira_config::resolve::locate_home_for_process()
        .ok()
        .map(|home| home.join("runes").join(format!("{RUNE}.rune")))
        .into_iter()
        .collect()
}

/// When the pass that just ended wants another: the pause's end after a refusal for it, a cadence
/// after a failed attempt, and at once after a session ended, whose count of live sessions moved.
pub fn due(
    carry: &Carry,
    next: &Carry,
    input: &Input,
    now_ms: u64,
    interval_ms: u64,
) -> Option<u64> {
    match (carry.state, next.state, input) {
        (State::Observing, State::Idle, Input::Observed(snap))
            if snap.live < snap.max
                && !snap.draining
                && !snap.halted
                && snap.rune_present
                && !snap.prompt_head.trim().is_empty()
                && carry.swept_head.as_deref() != Some(snap.prompt_head.trim()) =>
        {
            match snap.pause {
                Pause::Paused { left_s } => Some(now_ms + left_s * 1000),
                Pause::Unknown => Some(now_ms + interval_ms),
                Pause::Open => None,
            }
        }
        (State::Briefing, State::Idle, _) => Some(now_ms + interval_ms),
        (State::Recording, State::Idle, _) => {
            Some(now_ms + if next.red > 0 { interval_ms } else { 0 })
        }
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersonaOps {
    pub interval_ms: u64,
    pub config: BTreeMap<String, String>,
}

impl PersonaOps {
    pub fn from_settings(settings: &impl Settings) -> Result<Self, String> {
        Ok(PersonaOps {
            interval_ms: super::cadence_ms(settings, CADENCE_KEY)?,
            config: super::pinned(settings, KEYS)?,
        })
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("persona.ops/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::event::RowCodec {
            also: &[UNITS_STREAM, TOPIC_STREAM],
            ..runtime::row_codec!(STREAM, STATE, ROW_PARTS)
        })
    }

    fn ours(effect: &str) -> bool {
        effect.starts_with("persona.ops.") || effect == UNIT_START || effect == UNIT_STOP
    }

    fn input(view: &Projection, ev: &Event) -> Option<Input> {
        let here = ev.stream.0 == STREAM || ev.stream.0 == UNITS_STREAM;
        match ev.kind.tag.as_str() {
            TICK if ev.stream.0 == STREAM => Some(Input::Tick),
            DEADLINE if ev.stream.0 == STREAM => Some(Input::Deadline),
            UNIT_RAN => UnitRan::from_event_kind(&ev.kind)
                .filter(|r| r.key_for(NAME).is_some())
                .map(|ran| Input::UnitRan { ran, outcome: None }),
            EFFECT_SUCCEEDED if here => {
                match answered_effect(view, ev).filter(|n| Self::ours(n))? {
                    n if n == OBSERVE => serde_json::from_str(&ev.kind.body)
                        .ok()
                        .map(Input::Observed),
                    effect => Some(Input::Succeeded {
                        effect,
                        body: ev.kind.body.clone(),
                    }),
                }
            }
            EFFECT_FAILED if here => {
                answered_effect(view, ev)
                    .filter(|n| Self::ours(n))
                    .map(|effect| Input::Failed {
                        effect,
                        error: ev.kind.body.clone(),
                    })
            }
            _ => None,
        }
    }

    /// A write's input with the pinned config beside the act, so its runner reads no config.
    fn pinned(&self, a: EffectSpec) -> EffectSpec {
        if a.name == UNIT_START || a.name == UNIT_STOP || a.name == WATCH_PUBLISH {
            return a;
        }
        let act: serde_json::Value =
            serde_json::from_str(&a.input).unwrap_or(serde_json::Value::String(a.input.clone()));
        EffectSpec {
            input: serde_json::json!({ "cfg": self.config, "act": act }).to_string(),
            ..a
        }
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Field("state"),
    runtime::rows::Part::Field("run_id"),
    runtime::rows::Part::Field("name"),
    runtime::rows::Part::Field("started_at"),
    runtime::rows::Part::Field("red"),
    runtime::rows::Part::Field("red_why"),
    runtime::rows::Part::Field("red_since"),
    runtime::rows::Part::Field("head"),
    runtime::rows::Part::Field("swept_head"),
    runtime::rows::Part::Field("watch"),
    runtime::rows::Part::Field("wanted"),
    runtime::rows::Part::Field("sweeping"),
    runtime::rows::Part::Field("rev"),
];

impl Handler for PersonaOps {
    fn interests(&self) -> &[EventKindTag] {
        &[
            TICK,
            DEADLINE,
            UNIT_RAN,
            EFFECT_SUCCEEDED,
            EFFECT_FAILED,
            EFFECT_TIMED_OUT,
            TOPIC_CHANGED,
        ]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 == STREAM {
            if let Some(again) = watch_topics::again(view, ev, &carry_of(view).watch.published) {
                return vec![Command::Effect(again)];
            }
        }
        if ev.kind.tag == TOPIC_CHANGED {
            let Some(wanted) = heard_sweep(&ev.kind.body) else {
                return vec![];
            };
            let persisted = carry_of(view);
            let heard = Carry {
                wanted,
                ..persisted.clone()
            };
            return commands(
                &persisted,
                &recorded_after(&persisted, heard),
                STATE,
                vec![],
            );
        }
        let Some(input) = Self::input(view, ev) else {
            return vec![];
        };
        let persisted = carry_of(view);
        // `Observing` is never journaled: the observe's answer is decided as if it were.
        let carry = match (&input, persisted.state) {
            (Input::Observed(_), State::Idle) => with(&persisted, State::Observing),
            _ => persisted.clone(),
        };
        let out = match decide(&carry, &input) {
            Ok((mut next, mut acts)) => {
                // `decide` builds some carries from nothing; the topics outlive them.
                next.watch = carry.watch.clone();
                next.red_since = if next.red == 0 {
                    None
                } else if next.red_why != carry.red_why {
                    Some(ev.at)
                } else {
                    next.red_since.or(Some(ev.at))
                };
                let held = if (next.red, &next.red_why) == (carry.red, &carry.red_why) {
                    carry.watch.held.clone()
                } else {
                    standing(&carry.watch, &next, ev.at, self.interval_ms)
                };
                acts.extend(next.watch.pass(NAME, held, ev.at));
                if next.state == State::Preparing && next.run_id.is_none() {
                    next.run_id = Some(format!("r{}", ev.at));
                }
                if next.state == State::Running && carry.state == State::Starting {
                    next.started_at = Some(ev.at);
                }
                let acts: Vec<EffectSpec> =
                    acts.into_iter().map(|a| self.with_run(a, &next)).collect();
                let (probes, writes): (Vec<EffectSpec>, Vec<EffectSpec>) =
                    acts.into_iter().partition(|a| a.name == OBSERVE);
                let recorded = if next.state == State::Observing {
                    persisted.clone()
                } else {
                    next.clone()
                };
                let recorded = recorded_after(&persisted, recorded);
                let mut out = commands(
                    &persisted,
                    &recorded,
                    STATE,
                    writes.into_iter().map(|a| self.pinned(a)).collect(),
                );
                let asked = watch_topics::asked_with(
                    serde_json::json!({ "cfg": self.config, "sweep": recorded.wanted }),
                    NAME,
                    &recorded.watch.published,
                );
                out.extend(probes.into_iter().map(|p| {
                    Command::Probe(EffectSpec {
                        input: asked.clone(),
                        ..p
                    })
                }));
                if next.state == State::Running && carry.state == State::Starting {
                    out.push(Command::Timer {
                        at: ev.at + RUN_DEADLINE_MS,
                        kind: EventKind::new(DEADLINE, ""),
                    });
                }
                out.extend(
                    due(&carry, &next, &input, ev.at, self.interval_ms)
                        .map(|at| Command::Due { at }),
                );
                out
            }
            Err(refusal) => {
                ctx.event().set("ops.refused", refusal.as_str());
                vec![]
            }
        };
        out
    }
}

impl PersonaOps {
    /// The run id the handler assigned on entering `Preparing`, written into the acts that name it.
    fn with_run(&self, a: EffectSpec, next: &Carry) -> EffectSpec {
        let Some(id) = &next.run_id else { return a };
        let a = match a.name.as_str() {
            BRIEF => match serde_json::from_str::<BriefAsk>(&a.input) {
                Ok(ask) if ask.run_id.is_empty() => spec(
                    BRIEF,
                    a.key.clone(),
                    &BriefAsk {
                        run_id: id.clone(),
                        ..ask
                    },
                    a.deadline_ms,
                ),
                _ => a,
            },
            LEDGER => match serde_json::from_str::<LedgerLine>(&a.input) {
                Ok(l) if l.run_id.is_none() => spec(
                    LEDGER,
                    a.key.clone(),
                    &LedgerLine {
                        run_id: Some(id.clone()),
                        ..l
                    },
                    a.deadline_ms,
                ),
                _ => a,
            },
            _ => a,
        };
        EffectSpec {
            key: a.key.replacen("ops//", &format!("ops/{id}/"), 1),
            ..a
        }
    }
}

// ── runners ─────────────────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct Pinned<T> {
    cfg: BTreeMap<String, String>,
    act: T,
}

fn parse<T: serde::de::DeserializeOwned>(input: &str) -> Result<Pinned<T>, String> {
    serde_json::from_str(input).map_err(|e| format!("{NAME}: unreadable input: {e}"))
}

fn get<'a>(cfg: &'a BTreeMap<String, String>, k: &str) -> &'a str {
    cfg.get(k).map(String::as_str).unwrap_or("")
}

fn run_dir<E: Host>(e: &E, cfg: &BTreeMap<String, String>) -> PathBuf {
    Some(get(cfg, "SPIRA_RUN"))
        .filter(|r| !r.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| e.run_dir().to_path_buf())
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0) // clock-safe: a ledger stamp and a pause comparison, read once per effect
}

fn lookup(cfg: &BTreeMap<String, String>) -> impl Fn(&str) -> Option<String> + '_ {
    move |k: &str| {
        cfg.get(k)
            .cloned()
            .filter(|v| !v.is_empty())
            .or_else(|| spira_config::process::cfg(k).ok().filter(|v| !v.is_empty()))
    }
}

/// Every unit this task starts: its unit name with the key a glob.
fn unit_glob() -> String {
    let one = runtime::units::unit_name(NAME, "k").unwrap_or_default();
    format!("{}*", one.trim_end_matches("k.service"))
}

/// `persona.ops.observe`: the halt, the rune, the wanted sweep it is handed, the live sessions
/// (this task's own units), the drain and the account's pause.
pub fn run_observe<E: Host + Needs>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    e.watch_track(&s.input);
    #[derive(Default, Deserialize)]
    struct In {
        cfg: BTreeMap<String, String>,
        sweep: Option<String>,
    }
    let In { cfg, sweep } = serde_json::from_str::<In>(&s.input).unwrap_or_default();
    let run = run_dir(e, &cfg);
    let home = spira_config::resolve::locate_home_for_process()?;
    let rune_file = home.join("runes").join(format!("{RUNE}.rune"));
    let prompt = sweep.unwrap_or_default();
    let max = u32::from(rune_file.is_file());
    let live = e
        .units()
        .and_then(|u| u.list(&unit_glob()).ok())
        .map(|l| {
            l.iter()
                .filter(|d| matches!(d.state, UnitState::Active | UnitState::Activating))
                .count() as u32
        })
        .unwrap_or(0);
    let pause_file = Some(get(&cfg, "SPIRA_CAPACITY_PAUSE"))
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| run.join("capacity-pause"));
    let own = spira_config::process::spec()
        .ok()
        .and_then(|spec| dwarf::conf::persona_claude_config_dirs(RUNE, &spec).ok())
        .unwrap_or_default();
    let pause = match dwarf::capacity::rune_pause_state(&pause_file, RUNE, &own, now_secs()) {
        dwarf::capacity::PauseState::Open => Pause::Open,
        dwarf::capacity::PauseState::Paused { until, .. } => Pause::Paused {
            left_s: (until - now_secs()) as u64,
        },
        dwarf::capacity::PauseState::Unknown => Pause::Unknown,
    };
    let snap = Snapshot {
        halted: run.join("world.halted").exists(),
        rune_present: rune_file.is_file(),
        prompt_head: prompt.lines().next().unwrap_or("").to_string(),
        prompt: prompt.trim_end_matches('\n').to_string(),
        live,
        max,
        draining: run.join("world.draining").is_file(),
        pause,
    };
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

/// `persona.ops.intake_install`: wires the alert templates' incident drop-ins (`release`'s
/// intake as a library); an unset `SPIRA_ALERT_GLOB` is a no-op.
pub fn run_intake_install<E: Host>(_: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    let p: Pinned<serde_json::Value> = parse(&s.input)?;
    let pattern = Some(get(&p.cfg, "SPIRA_ALERT_GLOB").to_string()).filter(|g| !g.is_empty());
    if pattern.is_none() {
        return Ok(release::intake::NO_GLOB.to_string());
    }
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let unit_dir = env("SPIRA_UNIT_DIR")
        .map(PathBuf::from)
        .or_else(|| env("XDG_CONFIG_HOME").map(|x| PathBuf::from(x).join("systemd/user")))
        .or_else(|| env("HOME").map(|h| PathBuf::from(h).join(".config/systemd/user")))
        .ok_or("no systemd unit directory: set SPIRA_UNIT_DIR, XDG_CONFIG_HOME or HOME")?;
    let home = spira_config::resolve::locate_home_for_process()?;
    let o = release::intake::Opts {
        unit_dir,
        pattern,
        incident: home.join("incident.sh"),
        reload: true,
    };
    match release::intake::install(
        &release::intake::RealTemplates,
        &release::systemctl::RealSystemctl::from_env(),
        &o,
    )? {
        None => Ok(release::intake::NO_GLOB.to_string()),
        Some(r) if r.unverified.is_empty() => {
            Ok(format!("{} template(s), {} wired", r.total, r.wired.len()))
        }
        Some(r) => Err(format!(
            "{} template(s), {} wired, {} unverified: {}",
            r.total,
            r.wired.len(),
            r.unverified.len(),
            r.unverified.join(" ")
        )),
    }
}

/// `persona.ops.brief`: the name, the statutes (memories over the store's socket), the two
/// brief files and the session's argv (`dwarf::ops_sweep::brief`).
pub fn run_brief<E: Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    let p: Pinned<BriefAsk> = parse(&s.input)?;
    let cfg = &p.cfg;
    let home = spira_config::resolve::locate_home_for_process()?;
    let run = run_dir(e, cfg);
    let rune = dwarf::ops_sweep::rune(&home, RUNE, &lookup(cfg))?;
    let bc = dwarf::ops_sweep::BriefCfg {
        agent: get(cfg, "SPIRA_AGENT").to_string(),
        memories_cache: get(cfg, "SPIRA_MEMORIES_CACHE").to_string(),
        memories_cache_age: get(cfg, "SPIRA_MEMORIES_CACHE_AGE").parse().unwrap_or(0),
        statute_core: get(cfg, "SPIRA_STATUTE_CORE").to_string(),
        statute_core_local: get(cfg, "SPIRA_STATUTE_CORE_LOCAL").to_string(),
        prod: get(cfg, "SPIRA_PROD").to_string(),
        toml: spira_config::process::spec()?,
        capacity_pause: get(cfg, "SPIRA_CAPACITY_PAUSE").to_string(),
    };
    let lc = spira_store::lc_call::LcClient::socket(e.lc_socket());
    let memories = || {
        lc.answer(&["content", "memories", "--json"])
            .map_err(String::from)
    };
    let mut base: std::collections::BTreeMap<String, String> = std::env::vars().collect();
    base.insert(
        "SPIRA_LC_SOCKET".to_string(),
        e.lc_socket().display().to_string(),
    );
    for k in &rune.env {
        base.insert(k.clone(), get(cfg, k).to_string());
    }
    let b = dwarf::ops_sweep::brief(
        &home,
        &run,
        &rune,
        p.act.prompt.trim_end_matches('\n'),
        &p.act.run_id,
        &bc,
        now_secs(),
        &base,
        &dwarf::escape::is_executable,
        &memories,
    )?;
    if let Some(line) = &b.pick {
        use std::io::Write;
        let line = format!(
            "{} spira: ops sweep {} {line}\n",
            dwarf::util::iso_utc(now_secs()),
            p.act.run_id
        );
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(run.join("ops.log"))
            .and_then(|mut f| f.write_all(line.as_bytes()));
    }
    serde_json::to_string(&b).map_err(|e| e.to_string())
}

/// `persona.ops.ledger`: one line on `dwarf-ledger.log`; a done line carries the session's
/// spend from its log.
pub fn run_ledger<E: Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    let p: Pinned<LedgerLine> = parse(&s.input)?;
    let run = run_dir(e, &p.cfg);
    let log = p
        .act
        .run_id
        .as_ref()
        .map(|id| run.join(format!("sweep-{RUNE}-{id}.log")));
    let done = (p.act.what == "done")
        .then(|| (p.act.rc.unwrap_or(1), p.act.detail.as_str(), log.as_deref()));
    dwarf::ops_sweep::ledger_line(
        &run,
        now_secs(),
        RUNE,
        done,
        &p.act.detail,
        p.act.why.as_deref(),
        TRACE_MARK,
    );
    if let (Some(why), Some(id)) = (&p.act.why, &p.act.run_id) {
        use std::io::Write;
        let full = p.act.error.as_deref().unwrap_or(why);
        let line = format!(
            "{} spira: ops sweep {id} harness-red: {full}\n",
            dwarf::util::iso_utc(now_secs())
        );
        return std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(run.join("ops.log"))
            .and_then(|mut f| f.write_all(line.as_bytes()))
            .map(|_| format!("{} {RUNE} {}", p.act.what, p.act.detail))
            .map_err(|e| format!("{NAME}: ops.log: {e}"));
    }
    Ok(format!("{} {RUNE} {}", p.act.what, p.act.detail))
}

/// `persona.ops.cleanup`: removes the run's brief and name files, then prunes older sweep files.
pub fn run_cleanup<E: Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    let p: Pinned<Option<String>> = parse(&s.input)?;
    let run = run_dir(e, &p.cfg);
    let id = p.act.as_deref().unwrap_or("");
    if !id.is_empty() {
        dwarf::ops_sweep::cleanup(&run, RUNE, id);
    }
    let num = |k: &str| {
        get(&p.cfg, k)
            .parse::<u32>()
            .map_err(|_| format!("{NAME}: {k} missing or not a number"))
    };
    let (days, max) = (
        num("SPIRA_OPS_SWEEP_KEEP_DAYS")?,
        num("SPIRA_RESULTS_PRUNE_MAX")?,
    );
    let gone = dwarf::ops_sweep::prune(&run, RUNE, id, days, max as usize, now_secs() as u64);
    Ok(format!(
        "cleaned; pruned {} ({} over-age left)",
        gone.removed, gone.left
    ))
}

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    fn units(&self) -> Option<&dyn runtime::units::Units>;
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host + Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: PersonaOps::boot,
        cadence_ms: |s| crate::cadence(s, CADENCE_KEY),
        files: files,
        units: |_| vec![],
        forge: &[],
        topics: &[
            spira_pub::topics::WORLD_STATE,
            spira_pub::topics::STOPS,
            spira_pub::persona::OPS_TOPIC,
        ],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, run_observe),
            (INTAKE_INSTALL, run_intake_install),
            (BRIEF, run_brief),
            (LEDGER, run_ledger),
            (CLEANUP, run_cleanup),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| crate::refuse(NAME, PersonaOps::from_settings(s)).registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("persona.ops.brief", runtime::pools::EffectClass::Host),
    ("persona.ops.cleanup", runtime::pools::EffectClass::Host),
    (
        "persona.ops.intake_install",
        runtime::pools::EffectClass::Host,
    ),
    ("persona.ops.ledger", runtime::pools::EffectClass::Host),
    ("persona.ops.observe", runtime::pools::EffectClass::Host),
];

#[cfg(test)]
impl Needs for crate::tests::Nowhere {
    fn units(&self) -> Option<&dyn runtime::units::Units> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUN: &str = "r1";

    fn at(state: State) -> Carry {
        Carry {
            state,
            run_id: Some(RUN.into()),
            ..Carry::default()
        }
    }

    fn snap() -> Snapshot {
        Snapshot {
            halted: false,
            rune_present: true,
            prompt_head: "head-a".into(),
            prompt: "do the sweep".into(),
            live: 0,
            max: 2,
            draining: false,
            pause: Pause::Open,
        }
    }

    fn observed(s: Snapshot) -> Input {
        Input::Observed(s)
    }

    fn ok(effect: &str, body: &str) -> Input {
        Input::Succeeded {
            effect: effect.into(),
            body: body.into(),
        }
    }

    fn failed(effect: &str, error: &str) -> Input {
        Input::Failed {
            effect: effect.into(),
            error: error.into(),
        }
    }

    fn ran(exit: Exit, outcome: Option<&str>) -> Input {
        Input::UnitRan {
            ran: UnitRan {
                handle: UnitHandle::of(NAME, RUN).unwrap(),
                exit,
                duration_ms: 5,
            },
            outcome: outcome.map(String::from),
        }
    }

    fn names(acts: &[EffectSpec]) -> Vec<&str> {
        acts.iter().map(|a| a.name.as_str()).collect()
    }

    fn line(act: &EffectSpec) -> LedgerLine {
        serde_json::from_str(&act.input).unwrap()
    }

    fn brief_body(argv: &[&str]) -> String {
        serde_json::json!({
            "name": "ops-unit",
            "sys_file": "sys/dir/sys.md",
            "task_file": "sys/dir/task.md",
            "argv": argv,
            "env": [["K", "V"]],
        })
        .to_string()
    }

    #[test_id(t41xi2w)]
    #[test]
    fn the_table_moves_each_state_on_the_events_the_contract_names() {
        assert_eq!(step(State::Idle, "tick"), Ok(State::Observing));
        assert_eq!(step(State::Observing, "go"), Ok(State::Preparing));
        let on = TRANSITIONS
            .iter()
            .find(|t| t.from == State::Preparing)
            .unwrap()
            .on;
        assert_eq!(step(State::Preparing, on), Ok(State::Briefing));
        assert_eq!(step(State::Briefing, "briefed"), Ok(State::Starting));
        assert_eq!(step(State::Starting, "started"), Ok(State::Running));
        assert_eq!(step(State::Running, "deadline"), Ok(State::Stopping));
        assert_eq!(step(State::Stopping, "unit.ran"), Ok(State::Recording));
        assert_eq!(step(State::Recording, "recorded"), Ok(State::Idle));
    }

    #[test_id(t230keb)]
    #[test]
    fn a_step_the_table_lacks_is_refused_naming_the_state() {
        let err = step(State::Running, "tick").unwrap_err();
        assert!(err.contains("Running") && err.contains("tick"), "{err}");
        assert!(step(State::Stopping, "deadline").is_err());
    }

    #[test_id(t73ykd7)]
    #[test]
    fn a_tick_in_idle_asks_for_the_observe_probe() {
        let (next, acts) = decide(&at(State::Idle), &Input::Tick).unwrap();
        assert_eq!(next.state, State::Observing);
        assert_eq!(names(&acts), [OBSERVE]);
    }

    #[test_id(tmctzi3)]
    #[test]
    fn a_tick_in_any_other_state_is_refused_so_one_session_runs_at_a_time() {
        for s in [
            State::Observing,
            State::Preparing,
            State::Running,
            State::Stopping,
        ] {
            let err = decide(&at(s), &Input::Tick).unwrap_err();
            assert!(err.contains(&format!("{s:?}")), "{err}");
        }
    }

    #[test_id(tr6xce8)]
    #[test]
    fn an_observe_that_finds_nothing_to_sweep_returns_to_idle_and_asks_nothing() {
        let mut halted = snap();
        halted.halted = true;
        let mut no_rune = snap();
        no_rune.rune_present = false;
        let mut blank = snap();
        blank.prompt_head = "  ".into();
        for s in [halted, no_rune, blank] {
            let (next, acts) = decide(&at(State::Observing), &observed(s)).unwrap();
            assert_eq!(next.state, State::Idle);
            assert!(acts.is_empty());
        }
    }

    #[test_id(tmymypf)]
    #[test]
    fn an_observe_of_the_head_already_swept_skips_it() {
        let mut c = at(State::Observing);
        c.swept_head = Some("head-a".into());
        let (next, acts) = decide(&c, &observed(snap())).unwrap();
        assert_eq!(next.state, State::Idle);
        assert!(acts.is_empty());
        assert_eq!(next.swept_head.as_deref(), Some("head-a"));
    }

    #[test_id(tll9quz)]
    #[test]
    fn an_observe_with_no_room_is_recorded_awake_naming_why_it_waits() {
        let mut full = snap();
        full.live = 2;
        let mut draining = snap();
        draining.draining = true;
        let mut paused = snap();
        paused.pause = Pause::Paused { left_s: 30 };
        for (s, why) in [
            (full, "capacity"),
            (draining, "draining"),
            (paused, "paused"),
        ] {
            let (next, acts) = decide(&at(State::Observing), &observed(s)).unwrap();
            assert_eq!(next.state, State::Idle);
            assert_eq!(names(&acts), [LEDGER]);
            assert_eq!(acts[0].key, "ops/r1/awake");
            assert_eq!(line(&acts[0]).detail, why);
        }
    }

    #[test_id(t2t9jns)]
    #[test]
    fn an_observe_with_room_remembers_the_head_and_prompt_and_installs_the_intake() {
        let (next, acts) = decide(&at(State::Observing), &observed(snap())).unwrap();
        assert_eq!(next.state, State::Preparing);
        assert_eq!(next.head.as_deref(), Some("head-a"));
        assert_eq!(next.sweeping.as_deref(), Some("do the sweep"));
        assert_eq!(names(&acts), [INTAKE_INSTALL]);
        assert_eq!(acts[0].key, "ops/r1/intake");
    }

    #[test_id(t95uko8)]
    #[test]
    fn the_intake_install_outcome_asks_for_the_brief_whether_it_succeeded_or_failed() {
        let mut c = at(State::Preparing);
        c.sweeping = Some("p".into());
        for input in [ok(INTAKE_INSTALL, ""), failed(INTAKE_INSTALL, "no glob")] {
            let (next, acts) = decide(&c, &input).unwrap();
            assert_eq!(next.state, State::Briefing);
            assert_eq!(names(&acts), [BRIEF]);
            let ask: BriefAsk = serde_json::from_str(&acts[0].input).unwrap();
            assert_eq!((ask.prompt.as_str(), ask.run_id.as_str()), ("p", RUN));
        }
    }

    #[test_id(tkx2qkf)]
    #[test]
    fn a_late_intake_outcome_outside_preparing_changes_nothing() {
        let c = at(State::Running);
        let (next, acts) = decide(&c, &ok(INTAKE_INSTALL, "")).unwrap();
        assert_eq!(next, c);
        assert!(acts.is_empty());
    }

    #[test_id(t241xis)]
    #[test]
    fn a_ledger_or_stop_outcome_leaves_the_machine_where_it_is() {
        let c = at(State::Stopping);
        for input in [
            ok(LEDGER, ""),
            failed(LEDGER, "x"),
            ok(UNIT_STOP, ""),
            failed(UNIT_STOP, "x"),
        ] {
            let (next, acts) = decide(&c, &input).unwrap();
            assert_eq!(next, c);
            assert!(acts.is_empty());
        }
    }

    #[test_id(tlhidtq)]
    #[test]
    fn a_brief_with_an_argv_starts_the_session_as_a_unit_keyed_by_the_run() {
        let (next, acts) = decide(
            &at(State::Briefing),
            &ok(BRIEF, &brief_body(&["claude", "-p"])),
        )
        .unwrap();
        assert_eq!(next.state, State::Starting);
        assert_eq!(next.name.as_deref(), Some("ops-unit"));
        assert_eq!(names(&acts), [UNIT_START]);
        assert_eq!(acts[0].key, "ops/r1");
        let unit: UnitSpec = serde_json::from_str(&acts[0].input).unwrap();
        assert_eq!((unit.task.as_str(), unit.key.as_str()), (NAME, RUN));
        assert_eq!(unit.argv, ["claude", "-p"]);
        assert_eq!(unit.env, [("K".to_string(), "V".to_string())]);
        assert_eq!(unit.cwd, Some(PathBuf::from("sys/dir")));
    }

    #[test_id(tp1e3m1)]
    #[test]
    fn a_brief_with_no_argv_is_a_harness_red_that_records_and_cleans_up() {
        let (next, acts) = decide(&at(State::Briefing), &ok(BRIEF, &brief_body(&[]))).unwrap();
        assert_eq!(next.state, State::Recording);
        assert_eq!(names(&acts), [LEDGER, CLEANUP]);
        assert_eq!(next.red, 1);
        assert_eq!(next.red_why.as_deref(), Some("the brief returned no argv"));
    }

    #[test_id(txerbft)]
    #[test]
    fn a_brief_answer_that_is_not_a_brief_is_refused() {
        let err = decide(&at(State::Briefing), &ok(BRIEF, "not json")).unwrap_err();
        assert!(err.contains("unreadable"), "{err}");
    }

    #[test_id(tshl4ck)]
    #[test]
    fn a_brief_refused_for_a_missing_statute_ends_the_attempt_without_a_red() {
        let error = format!("x: {}: y", dwarf::ops_sweep::STATUTE_MISSING);
        let (next, acts) = decide(&at(State::Briefing), &failed(BRIEF, &error)).unwrap();
        assert_eq!(next.state, State::Idle);
        assert_eq!(next.red, 0);
        assert_eq!(line(&acts[0]).detail, "statute-core-missing");
    }

    #[test_id(t56wdz0)]
    #[test]
    fn any_other_brief_failure_is_a_harness_red_naming_the_first_nonblank_line() {
        let (next, acts) =
            decide(&at(State::Briefing), &failed(BRIEF, "\n  no model\nmore")).unwrap();
        assert_eq!(next.state, State::Recording);
        assert_eq!(next.red_why.as_deref(), Some("no model"));
        let ledger = line(&acts[0]);
        assert_eq!(ledger.why.as_deref(), Some("no model"));
        assert_eq!(ledger.error.as_deref(), Some("\n  no model\nmore"));
        assert_eq!(ledger.rc, Some(1));
    }

    #[test_id(tlseqlj)]
    #[test]
    fn a_repeated_red_line_counts_up_and_a_new_one_starts_the_count_again() {
        let mut c = at(State::Briefing);
        c.red = 2;
        c.red_why = Some("same".into());
        assert_eq!(decide(&c, &failed(BRIEF, "same")).unwrap().0.red, 3);
        assert_eq!(decide(&c, &failed(BRIEF, "other")).unwrap().0.red, 1);
    }

    #[test_id(tz2ha10)]
    #[test]
    fn a_started_session_clears_the_reds_and_remembers_the_head_it_swept() {
        let mut c = at(State::Starting);
        c.red = 4;
        c.red_why = Some("w".into());
        c.head = Some("head-a".into());
        let (next, acts) = decide(&c, &ok(UNIT_START, "")).unwrap();
        assert_eq!(next.state, State::Running);
        assert_eq!((next.red, next.red_why), (0, None));
        assert_eq!(next.swept_head.as_deref(), Some("head-a"));
        assert_eq!(line(&acts[0]).detail, "sweep");
        assert_eq!(acts[0].key, "ops/r1/awake");
    }

    #[test_id(t95npsi)]
    #[test]
    fn a_session_that_would_not_start_is_a_harness_red() {
        let (next, acts) = decide(&at(State::Starting), &failed(UNIT_START, "no slot")).unwrap();
        assert_eq!(next.state, State::Recording);
        assert_eq!(next.red_why.as_deref(), Some("no slot"));
        assert_eq!(names(&acts), [LEDGER, CLEANUP]);
    }

    #[test_id(tkji9vn)]
    #[test]
    fn a_finished_cleanup_returns_to_idle_keeping_only_what_outlives_a_run() {
        let mut c = at(State::Recording);
        c.red = 2;
        c.red_why = Some("w".into());
        c.name = Some("n".into());
        c.swept_head = Some("h".into());
        c.rev = 7;
        for input in [ok(CLEANUP, ""), failed(CLEANUP, "x")] {
            let (next, acts) = decide(&c, &input).unwrap();
            assert!(acts.is_empty());
            assert_eq!(next.state, State::Idle);
            assert_eq!((next.run_id, next.name), (None, None));
            assert_eq!(
                (next.red, next.swept_head, next.rev),
                (2, Some("h".into()), 7)
            );
        }
    }

    #[test_id(tfpuruo)]
    #[test]
    fn an_outcome_no_state_expects_is_refused_naming_the_effect() {
        let err = decide(&at(State::Idle), &ok(BRIEF, "{}")).unwrap_err();
        assert_eq!(err, format!("{NAME}: no transition from Idle on briefed"));
        let err = decide(&at(State::Idle), &ok("persona.ops.other", "")).unwrap_err();
        assert!(err.contains("persona.ops.other"), "{err}");
        assert!(decide(&at(State::Idle), &ok(UNIT_START, "")).is_err());
    }

    #[test_id(tltpinp)]
    #[test]
    fn a_session_that_ended_is_recorded_with_its_exit_code_and_cleaned_up() {
        let (next, acts) = decide(&at(State::Running), &ran(Exit::Code(3), None)).unwrap();
        assert_eq!(next.state, State::Recording);
        assert_eq!(names(&acts), [LEDGER, CLEANUP]);
        let l = line(&acts[0]);
        assert_eq!((l.what.as_str(), l.rc), ("done", Some(3)));
        assert_eq!(acts[1].key, "ops/r1/cleanup");
    }

    #[test_id(tb2357d)]
    #[test]
    fn an_unlanded_or_killed_session_counts_as_a_clean_exit_whatever_its_code() {
        for outcome in ["unlanded", "killed"] {
            let (_, acts) =
                decide(&at(State::Running), &ran(Exit::Code(9), Some(outcome))).unwrap();
            assert_eq!(line(&acts[0]).rc, Some(0));
        }
        let (_, acts) = decide(&at(State::Running), &ran(Exit::Code(9), Some("landed"))).unwrap();
        assert_eq!(line(&acts[0]).rc, Some(9));
    }

    #[test_id(tobxp6s)]
    #[test]
    fn a_session_ended_by_a_signal_or_unknown_exit_has_the_rc_the_sweep_gave_it() {
        assert_eq!(
            rc_of(
                &match ran(Exit::Signal(9), None) {
                    Input::UnitRan { ran, .. } => ran,
                    _ => unreachable!(),
                },
                None,
                false
            ),
            137
        );
        let unknown = match ran(Exit::Unknown, None) {
            Input::UnitRan { ran, .. } => ran,
            _ => unreachable!(),
        };
        assert_eq!(rc_of(&unknown, None, false), 1);
        assert_eq!(rc_of(&unknown, None, true), 124);
        assert_eq!(rc_of(&unknown, Some("killed"), true), 0);
    }

    #[test_id(tvo0tc9)]
    #[test]
    fn a_session_that_ends_after_the_stop_was_asked_is_recorded_as_timed_out() {
        let (_, acts) = decide(&at(State::Stopping), &ran(Exit::Code(0), None)).unwrap();
        assert_eq!(line(&acts[0]).rc, Some(124));
    }

    #[test_id(t16ypqt)]
    #[test]
    fn a_unit_end_outside_running_or_stopping_is_refused() {
        let err = decide(&at(State::Idle), &ran(Exit::Code(0), None)).unwrap_err();
        assert!(err.contains("Idle") && err.contains("unit.ran"), "{err}");
    }

    #[test_id(tmt6e2b)]
    #[test]
    fn the_deadline_of_a_running_session_asks_to_stop_its_unit() {
        let (next, acts) = decide(&at(State::Running), &Input::Deadline).unwrap();
        assert_eq!(next.state, State::Stopping);
        assert_eq!(names(&acts), [UNIT_STOP]);
        assert_eq!(acts[0].key, "ops/r1/stop");
        let h: UnitHandle = serde_json::from_str(&acts[0].input).unwrap();
        assert_eq!(h, UnitHandle::of(NAME, RUN).unwrap());
    }

    #[test_id(tti719i)]
    #[test]
    fn a_deadline_with_no_session_or_no_run_id_is_refused() {
        assert!(decide(&at(State::Idle), &Input::Deadline).is_err());
        let mut c = at(State::Running);
        c.run_id = None;
        let err = decide(&c, &Input::Deadline).unwrap_err();
        assert!(err.contains("no run id"), "{err}");
    }

    #[test_id(t9vnutk)]
    #[test]
    fn the_red_condition_stands_only_once_the_reds_have_run_long_enough() {
        let watch = Watched::default();
        let mut c = at(State::Idle);
        c.red = 1;
        c.red_why = Some("why".into());
        c.red_since = Some(1_000);
        assert!(standing(&watch, &c, 1_000 + 2 * 300_000 - 1, 300_000).is_empty());
        let held = standing(&watch, &c, 1_000 + 2 * 300_000, 300_000);
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].id, "why");
        assert!(held[0].line.contains("why"), "{}", held[0].line);
        c.red = 0;
        assert!(standing(&watch, &c, 9_999_999, 300_000).is_empty());
    }

    #[test_id(tds8l31)]
    #[test]
    fn a_carry_without_a_first_red_time_stands_on_its_count_of_reds() {
        let watch = Watched::default();
        let mut c = at(State::Idle);
        c.red_why = Some("why".into());
        c.red = RED_ASK_AT - 1;
        assert!(standing(&watch, &c, 0, 1).is_empty());
        c.red = RED_ASK_AT;
        assert_eq!(standing(&watch, &c, 0, 1).len(), 1);
    }

    #[test_id(tnidhfw)]
    #[test]
    fn a_pass_that_waits_on_a_pause_is_due_when_the_pause_ends() {
        let mut s = snap();
        s.pause = Pause::Paused { left_s: 90 };
        let before = at(State::Observing);
        let after = at(State::Idle);
        assert_eq!(
            due(&before, &after, &observed(s.clone()), 5_000, 300_000),
            Some(95_000)
        );
        s.pause = Pause::Unknown;
        assert_eq!(
            due(&before, &after, &observed(s.clone()), 5_000, 300_000),
            Some(305_000)
        );
        s.pause = Pause::Open;
        assert_eq!(due(&before, &after, &observed(s), 5_000, 300_000), None);
    }

    #[test_id(tacbruc)]
    #[test]
    fn a_refusal_for_capacity_or_no_prompt_is_due_nowhere_because_a_session_end_wakes_it() {
        let before = at(State::Observing);
        let after = at(State::Idle);
        let mut full = snap();
        full.live = 2;
        full.pause = Pause::Paused { left_s: 90 };
        assert_eq!(due(&before, &after, &observed(full), 0, 1), None);
        let mut blank = snap();
        blank.prompt_head = String::new();
        blank.pause = Pause::Paused { left_s: 90 };
        assert_eq!(due(&before, &after, &observed(blank), 0, 1), None);
    }

    #[test_id(t4pd4z6)]
    #[test]
    fn a_failed_brief_is_due_a_cadence_later_and_a_recorded_run_at_once_unless_red() {
        let idle = at(State::Idle);
        assert_eq!(
            due(&at(State::Briefing), &idle, &Input::Tick, 1_000, 300),
            Some(1_300)
        );
        assert_eq!(
            due(&at(State::Recording), &idle, &Input::Tick, 1_000, 300),
            Some(1_000)
        );
        let mut red = idle.clone();
        red.red = 1;
        assert_eq!(
            due(&at(State::Recording), &red, &Input::Tick, 1_000, 300),
            Some(1_300)
        );
        assert_eq!(
            due(&at(State::Running), &idle, &Input::Tick, 1_000, 300),
            None
        );
    }

    #[test_id(t9lpzvt)]
    #[test]
    fn a_change_is_recorded_with_the_next_revision_and_no_change_keeps_it() {
        let before = Carry {
            rev: 4,
            ..at(State::Idle)
        };
        assert_eq!(recorded_after(&before, before.clone()).rev, 4);
        let moved = with(&before, State::Observing);
        assert_eq!(recorded_after(&before, moved).rev, 5);
    }

    #[test_id(tufhwlp)]
    #[test]
    fn a_heard_pass_names_the_prompt_wanted_and_nominal_clears_it() {
        let say = |payload: serde_json::Value| {
            TopicChanged {
                topic: persona::OPS_TOPIC.into(),
                payload: payload.to_string(),
            }
            .kind()
            .body
        };
        let wanted = say(serde_json::json!({"state": "wanted", "at": 1, "prompt": "p"}));
        assert_eq!(heard_sweep(&wanted), Some(Some("p".to_string())));
        let nominal = say(serde_json::json!({"state": "nominal", "at": 1}));
        assert_eq!(heard_sweep(&nominal), Some(None));
        let finished = say(serde_json::json!({"state": "finished", "at": 1, "session": "s"}));
        assert_eq!(heard_sweep(&finished), None);
    }

    #[test_id(tavwspg)]
    #[test]
    fn a_message_on_another_topic_or_in_no_known_shape_says_nothing_about_the_sweep() {
        let other = TopicChanged {
            topic: "persona/other/pass".into(),
            payload: r#"{"state":"nominal","at":1}"#.into(),
        };
        assert_eq!(heard_sweep(&other.kind().body), None);
        assert_eq!(heard_sweep("not json"), None);
        let junk = TopicChanged {
            topic: persona::OPS_TOPIC.into(),
            payload: "junk".into(),
        };
        assert_eq!(heard_sweep(&junk.kind().body), None);
    }
}
