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

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use runtime::event::*;
use runtime::sources::UNITS_STREAM;
use runtime::units::{
    Exit, UnitHandle, UnitRan, UnitSpec, UnitState, UNIT_RAN, UNIT_START, UNIT_STOP,
};
use runtime::{TopicChanged, TOPIC_CHANGED, TOPIC_STREAM};
use serde::{Deserialize, Serialize};
use spira_pub::persona::{self, Pass};

use super::{commands, Transition};
use crate::watch_topics::{self, Standing, Watched};
use crate::watchers::{answered_effect, WATCH_PUBLISH};
use crate::Effects;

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

/// What a sweep decides from besides its topic: the rune, the halt and drain markers, and the
/// capacity pause.
pub fn files(s: &crate::Settings) -> Vec<PathBuf> {
    let run = &s.world.run_dir;
    let mut files = vec![
        run.join("world.halted"),
        run.join("world.draining"),
        run.join("capacity-pause"),
    ];
    files.extend(
        spira_config::resolve::locate_home_for_process()
            .ok()
            .map(|home| home.join("runes").join(format!("{RUNE}.rune"))),
    );
    files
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
    pub fn from_settings(settings: &crate::Settings) -> Result<Self, String> {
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

fn run_dir(e: &Effects, cfg: &BTreeMap<String, String>) -> PathBuf {
    Some(get(cfg, "SPIRA_RUN"))
        .filter(|r| !r.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| e.world.run_dir.clone())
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
pub fn run_observe(e: &Effects, _key: &str, s: &EffectSpec) -> Result<String, String> {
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
        .units
        .as_deref()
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
pub fn run_intake_install(_: &Effects, _key: &str, s: &EffectSpec) -> Result<String, String> {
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
pub fn run_brief(e: &Effects, _key: &str, s: &EffectSpec) -> Result<String, String> {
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
    let lc = spira_store::lc_call::LcClient::socket(&e.world.lc_socket);
    let memories = || {
        lc.answer(&["content", "memories", "--json"])
            .map_err(String::from)
    };
    let mut base: std::collections::BTreeMap<String, String> = std::env::vars().collect();
    base.insert(
        "SPIRA_LC_SOCKET".to_string(),
        e.world.lc_socket.display().to_string(),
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
pub fn run_ledger(e: &Effects, _key: &str, s: &EffectSpec) -> Result<String, String> {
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
pub fn run_cleanup(e: &Effects, _key: &str, s: &EffectSpec) -> Result<String, String> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watch_topics;

    #[test_id(txtyrmx)]
    #[test]
    fn enough_reds_running_publish_the_condition_on_its_topic() {
        let world = Snapshot {
            halted: false,
            rune_present: true,
            prompt_head: "SWEEP:x".into(),
            prompt: String::new(),
            live: 0,
            max: 1,
            draining: false,
            pause: Pause::Open,
        };
        let world = serde_json::to_string(&world).unwrap();
        let task = PersonaOps {
            interval_ms: 1000,
            config: BTreeMap::new(),
        };
        let row = crate::tasks::f::TASKS
            .iter()
            .find(|t| t.name == NAME)
            .unwrap();
        let mut rig = runtime::taskrig::TaskRig::new(
            1,
            crate::waking(row, &crate::settings::fixture(), task.registration()),
        )
        .unwrap()
        .with_sweep()
        .double(OBSERVE, move |_| Ok(world.clone()))
        .double(INTAKE_INSTALL, |_| Ok(String::new()))
        .double(BRIEF, |_| Err("no rune".into()))
        .double(LEDGER, |_| Ok(String::new()))
        .double(CLEANUP, |_| Ok(String::new()));
        let (_, stream, kind) = PersonaOps::boot();
        rig.tick(stream, kind).unwrap();
        assert_eq!(watch_topics::asked(&rig), vec![], "one red is not yet said");
        rig.advance(1000).unwrap();
        assert_eq!(
            watch_topics::asked(&rig),
            vec![],
            "two reds a cadence apart are not yet said"
        );
        rig.advance(1000).unwrap();
        let [change] = &watch_topics::asked(&rig)[..] else {
            panic!("one publish: {:?}", watch_topics::asked(&rig))
        };
        assert_eq!(
            (
                change.prefix.as_str(),
                change.set.keys().map(String::as_str).collect::<Vec<_>>()
            ),
            (&*format!("watch/{NAME}"), vec!["all"])
        );
        assert!(
            change.set["all"]
                .text
                .contains("failed to start 3 times running: no rune"),
            "{change:?}"
        );
        watch_topics::assert_next_observe_carries(&mut rig, OBSERVE, change);
    }

    #[test_id(tlxaxc2)]
    #[test]
    fn reds_counted_before_the_topics_are_still_published() {
        let old = Carry {
            red: RED_ASK_AT + 4,
            red_why: Some("no rune".into()),
            ..Carry::default()
        };
        assert!(standing(&old.watch, &old, 0, 1000)[0]
            .line
            .contains("no rune"));
    }

    fn world(pause: Pause) -> String {
        serde_json::to_string(&Snapshot {
            halted: false,
            rune_present: true,
            prompt_head: "SWEEP:x".into(),
            prompt: String::new(),
            live: 0,
            max: 1,
            draining: false,
            pause,
        })
        .unwrap()
    }

    fn rig_over(
        s: &crate::Settings,
        observe: String,
        brief: Result<String, String>,
    ) -> runtime::taskrig::TaskRig {
        let row = crate::tasks::f::TASKS
            .iter()
            .find(|t| t.name == NAME)
            .unwrap();
        let rig = crate::tasks::f::swept(NAME, s)
            .double(OBSERVE, move |_| Ok(observe.clone()))
            .double(INTAKE_INSTALL, |_| Ok(String::new()))
            .double(BRIEF, move |_| brief.clone())
            .double(LEDGER, |_| Ok(String::new()))
            .double(CLEANUP, |_| Ok(String::new()))
            .double(UNIT_START, |_| Ok(String::new()));
        crate::tasks::f::boot(row, rig)
    }

    #[test_id(ticrt16)]
    #[test]
    fn a_paused_account_arms_a_due_at_the_pauses_end_and_no_sooner() {
        let s = crate::settings::fixture();
        let mut rig = rig_over(
            &s,
            world(Pause::Paused { left_s: 90 }),
            Err("unused".into()),
        );
        assert_eq!(crate::tasks::f::asked(&rig, OBSERVE), 1);
        rig.advance(89_999).unwrap();
        assert_eq!(crate::tasks::f::asked(&rig, OBSERVE), 1);
        rig.advance(1).unwrap();
        assert_eq!(
            crate::tasks::f::asked(&rig, OBSERVE),
            2,
            "the sweep looks again when the pause ends"
        );
    }

    #[test_id(tlensiv)]
    #[test]
    fn a_harness_red_is_tried_again_a_cadence_after_it_and_no_sooner() {
        let s = crate::settings::fixture();
        let cadence = (crate::tasks::f::TASKS
            .iter()
            .find(|t| t.name == NAME)
            .unwrap()
            .cadence_ms)(&s);
        let mut rig = rig_over(&s, world(Pause::Open), Err("no rune".into()));
        assert_eq!(crate::tasks::f::asked(&rig, BRIEF), 1);
        rig.advance(cadence - 1).unwrap();
        assert_eq!(crate::tasks::f::asked(&rig, BRIEF), 1);
        rig.advance(1).unwrap();
        assert_eq!(
            crate::tasks::f::asked(&rig, BRIEF),
            2,
            "a red start is retried at the red plus the cadence"
        );
    }

    #[test_id(tphumck)]
    #[test]
    fn a_session_that_ended_is_looked_past_at_once_and_a_red_one_a_cadence_on() {
        let carry = |state, red| Carry {
            state,
            red,
            ..Carry::default()
        };
        let input = Input::Deadline;
        assert_eq!(
            due(
                &carry(State::Recording, 0),
                &carry(State::Idle, 0),
                &input,
                1_000,
                300
            ),
            Some(1_000)
        );
        assert_eq!(
            due(
                &carry(State::Recording, 2),
                &carry(State::Idle, 2),
                &input,
                1_000,
                300
            ),
            Some(1_300)
        );
        assert_eq!(
            due(
                &carry(State::Running, 0),
                &carry(State::Recording, 0),
                &input,
                1_000,
                300
            ),
            None
        );
    }

    #[test_id(tbq4zop)]
    #[test]
    fn the_red_is_held_once_the_first_came_two_cadences_ago_whatever_the_number_of_attempts() {
        let red = |n, since| Carry {
            red: n,
            red_why: Some("no rune".into()),
            red_since: Some(since),
            ..Carry::default()
        };
        let held = |c: &Carry, now| standing(&c.watch, c, now, 1000).len();
        assert_eq!(
            held(&red(9, 0), 1_999),
            0,
            "many attempts inside two cadences are not yet a condition"
        );
        assert_eq!(held(&red(3, 0), 2_000), 1);
        assert_eq!(
            held(
                &Carry {
                    red_since: Some(0),
                    red: 0,
                    red_why: None,
                    ..Carry::default()
                },
                9_000
            ),
            0,
            "no red, no line"
        );
    }

    #[test_id(to1u2xe)]
    #[test]
    fn a_session_that_ends_is_looked_past_at_once_through_the_handler() {
        let s = crate::settings::fixture();
        let mut rig = rig_over(
            &s,
            world(Pause::Open),
            Ok(r#"{"name":"ops-1","sys_file":"s.md","task_file":"t.md","argv":["claude"]}"#.into()),
        );
        rig.advance(1).unwrap();
        assert_eq!(crate::tasks::f::asked(&rig, OBSERVE), 1);
        let run_id = carry_of(rig.engine().projection())
            .run_id
            .expect("a session in flight");
        let ended = UnitRan {
            handle: UnitHandle::of(NAME, &run_id).unwrap(),
            exit: Exit::Code(0),
            duration_ms: 1,
        }
        .event_kind();
        rig.deliver(UNITS_STREAM, ended).unwrap();
        rig.advance(1).unwrap();
        assert_eq!(
            crate::tasks::f::asked(&rig, OBSERVE),
            2,
            "the end of the session arms the next look, with no cadence waited"
        );
    }
}
