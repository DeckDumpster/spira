//! # gate-worker — contract
//!
//! Task id `gate.worker`, pattern P2, family A of [[scheduler-consolidation-2026-11-03]]. It drains
//! the local gate queue a branch at a time and files one verdict per job. The landing pass
//! (`landing-pass land`, `landing-pass/src/pass.rs:514,523`) enqueues and takes the verdicts; this
//! task only gates. Paths are relative to `spira-releases/current`.
//!
//! ## Tick
//!
//! - Cadence 30 s (`spira-gate-worker-prod.timer`: OnBootSec 60 s, OnUnitActiveSec 30 s).
//! - Also woken by `unit.ran` for its own legs.
//! - Up to N slots run at once, where N = `certify_par` (`gate-worker/src/lib.rs:186`,
//!   `gate-worker/src/main.rs:86`). Today the slots are N processes, each holding a flock
//!   (`lib.rs:203-212`, `main.rs:95-107`). In the scheduler there are N machine instances, each
//!   keyed `gate.worker/<slot>`. Each slot is single-flight.
//!
//! ## Observe
//!
//! The snapshot is `{ inbox: [Job], claimed: {slot: [Job]}, running_by_repo, free_slots }`.
//!
//! - **Gate queue.** Today it is files under `$SPIRA_RUN/gate-worker/{inbox,claimed/<slot>,done}`
//!   (`gateq.rs:86-107`), with `read_dir_jobs`, `running_by_repo` (`gateq.rs:197`) and `queued`
//!   (`gateq.rs:188`). No store verb owns it. The component that decides is the landing machine,
//!   so the snapshot comes from a **`gateq` projection that the landing task publishes**. The
//!   files are not read raw. *Gap: S7 has no such projection yet. The queue either joins the
//!   store or becomes this task's own journaled stream.*
//! - **Host gate admission.** The free slots of `run/gate-admission`
//!   (`landing-pass/src/real.rs:1124-1126`). This is host state with no store verb. It becomes
//!   the scheduler's own `container` class depth (S3) instead of a directory of slots.
//! - **Branch tip**, read when a job is claimed. `git rev-parse refs/heads/<branch>`
//!   (`main.rs:28-33`). This is a `git` class probe.
//! - **Config**, pinned once (S10): `SPIRA_CERTIFY_PAR` (`spira/conf.d/SPIRA_CERTIFY_PAR`, default
//!   2; `landing-pass/src/real.rs:172,210`), `SPIRA_GATE_TIMEOUT` (`main.rs:121`, default 2700),
//!   and `SPIRA_GATE_LOCK_WAIT` (`real.rs:171`, folded by `lib.rs:250-254` to max(explicit,
//!   2×timeout)). `load_context` gets them through the lib.sh seam (`bash`, `real.rs:33,86-93`);
//!   that fork goes away.
//!
//! ## Decide
//!
//! - `pick(snapshot, slot) -> Option<Job>` is `pick_key`, the order `claim` uses: fix branches
//!   first, then express, then priority, then the repo with the fewest running jobs, then age
//!   (`gateq.rs`).
//! - `check_tip(job, tip) -> Proceed | Drop(gone|moved)` (`lib.rs:309-322`).
//! - `classify(rc, out) -> GateRun` (`lib.rs:259-267`). It is already pure and is reused as is.
//!   Only the gate's own status may yield FAIL. Not-found, not-started and killed give NO_VERDICT.
//! - Carried state per slot is `{ state, job, started_ms }`.
//! - Fixtures are `gate-worker/src/tests.rs`, which runs the `Worker` with fake Gate, Branches and
//!   Clock (364 lines).
//!
//! ### States
//!
//! `idle`, `claimed`, `gating`, `filing`, `dropped` (transient, back to `idle`).
//!
//! | state × event | → state | effects |
//! |---|---|---|
//! | idle × tick, `pick` = Some, admission free | claimed | `gate.worker.claim` |
//! | idle × tick, inbox empty or no admission, or a host round open and no express job | idle | none (silent) |
//! | claimed × tip probe: gone or moved | dropped → idle | `gate.worker.discard` |
//! | claimed × tip probe: matches | gating | `unit.start` gate leg |
//! | gating × `unit.ran` rc, out | filing | `gate.worker.retain_output` if not PASS, then `gate.worker.complete` |
//! | gating × `unit.ran` killed or timed out | filing | the same, with `classify` giving NO_VERDICT `gate-killed` |
//! | filing × complete succeeded | idle | re-tick at once, because the drain continues (`lib.rs:292-307`) |
//! | claimed/gating × scheduler restart | idle | `gate.worker.recover`: the slot's claims go back to the inbox (`gateq.rs:223-234`) |
//! | any other pair | refused, naming the state | none |
//!
//! `release_is_current` (`lib.rs:218-228`, `main.rs:138-144`) is dropped. The scheduler is the
//! release, so a superseded release is the whole process exiting.
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `gate.worker.claim` | store (queue) | 5 s | `repo.branch.tip` (`gateq.rs:74-76`) | a job already claimed (it is a rename-once today, `gateq.rs:249`) |
//! | `gate.worker.discard` | store | 5 s | `slot/repo.branch.tip` | a job this slot does not hold |
//! | `unit.start` gate: `gate.sh <branch> <repo>` with `SPIRA_GATE_LOCK_WAIT` and `SPIRA_GATE_BEAD` (`landing-pass/src/real.rs:1106-1117`). It runs `gate`, which runs testenv/podman | unit (container ≤2 inside) | 300 s hard cap (`spira/gate.sh:27`) plus the lock wait (unverified that the wait sits inside gate.sh) | `gate/<repo>/<branch>/<tip>` | no free admission slot. That is `effect.deferred`, never a drop |
//! | `gate.worker.retain_output` | host | 5 s | the job file name with `.out` | none. It keeps the newest 300 (`gateq.rs:263-278`) |
//! | `gate.worker.complete` | store | 5 s | `done/<repo.branch.tip>` (`gateq.rs:280-285`) | a job not claimed by this slot |
//! | `gate.worker.recover` | store | 5 s | `slot` | none |
//!
//! The verdict count is pushed as a metric (`main.rs:146`) in-process; it is not an effect.
//!
//! ## Silence
//!
//! An idle tick reads the projection and finds no job or no free admission. It emits nothing,
//! journals nothing and arms the next tick. "nothing to do" (`main.rs:111`) stops being a log line.
//!
//! ## Replaces
//!
//! - `spira-gate-worker-prod.{service,timer}`. Its `ExecStartPre` was `world guard`. Its
//!   `TimeoutStartSec=infinity` goes away because deadlines now live on the effects.
//! - Children:
//!   - the N−1 helper-process re-execs
//!   - `bash` lib.sh context (`landing-pass/src/real.rs:33`)
//!   - `gate.sh`, `gate`, then testenv and podman (`real.rs:1107`)
//!   - `git rev-parse` (`main.rs:31`)
//! - Pinned keys: `SPIRA_CERTIFY_PAR`, `SPIRA_GATE_TIMEOUT`, `SPIRA_GATE_LOCK_WAIT`, `SPIRA_RUN`,
//!   `SPIRA_HOME`.
//! - The flock files `gate-worker/worker.lock[.N]` (`lib.rs:192-198`) are retired.
//!
//! ## Reverse
//!
//! Release rollback restores the unit and timer. Per task, `Observe` mode journals `claim` and
//! `unit.start` as `effect.shadowed`. While it is shadowed, the old timer must run, or nothing
//! gates. The queue directory format is unchanged, so either side can drain it.
//!

use crate::Host;
use std::collections::BTreeMap;

use runtime::event::*;
use serde::{Deserialize, Serialize};

use task_kernel::shape::{self as kit, Act, Shape};

pub const NAME: &str = "gate.worker";
pub const STREAM: &str = "task.gate.worker";
pub const TICK: EventKindTag = "gate.worker.tick";
pub const STATE: EventKindTag = "gate.worker.state";
pub const OBSERVE: &str = "gate.worker.observe";
/// The `git rev-parse refs/heads/<branch>` probe on claim. The contract names the probe
/// ("claimed × tip probe") but not the effect; this is its name.
pub const TIP: &str = "gate.worker.tip";
pub const CLAIM: &str = "gate.worker.claim";
pub const DISCARD: &str = "gate.worker.discard";
pub const RETAIN_OUTPUT: &str = "gate.worker.retain_output";
pub const COMPLETE: &str = "gate.worker.complete";
pub const RECOVER: &str = "gate.worker.recover";
/// The gate leg: the Units port's start (S6), shared by every unit-starting task.
pub const UNIT_START: &str = runtime::units::UNIT_START;

pub const CADENCE_MS: u64 = 30_000;
pub const OBSERVE_DEADLINE_MS: u64 = 5_000;
/// `SPIRA_GATE_TIMEOUT`'s deadline is pinned per leg once ported; the start itself is quick.
pub const UNIT_START_DEADLINE_MS: u64 = 10_000;
/// `GATE_NOVERDICT`: the verdict of a run the gate itself did not choose.
pub const NO_VERDICT: &str = "NO_VERDICT";
pub const STUCK_MS: u64 = 120_000;

pub const ACTS: &[(&str, u64)] = &[
    (TIP, 5_000),
    (CLAIM, 5_000),
    (DISCARD, 5_000),
    (UNIT_START, UNIT_START_DEADLINE_MS),
    (RETAIN_OUTPUT, 5_000),
    (COMPLETE, 5_000),
    (RECOVER, 5_000),
];
pub const EMITS: &[EventKindTag] = &[];
pub const EFFECTS: &[&str] = &[
    OBSERVE,
    TIP,
    CLAIM,
    DISCARD,
    RETAIN_OUTPUT,
    COMPLETE,
    RECOVER,
    UNIT_START,
];
pub const KEYS: &[&str] = &[
    "SPIRA_CERTIFY_PAR",
    "SPIRA_GATE_TIMEOUT",
    "SPIRA_GATE_LOCK_WAIT",
    "SPIRA_RUN",
    "SPIRA_BUILD_CPU_WEIGHT",
];
/// `SPIRA_HOME` is the process's own home, not a `conf.d` key.
pub const UNREGISTERED: &[&str] = &["SPIRA_HOME"];

pub const SHAPE: Shape = Shape {
    name: NAME,
    stream: STREAM,
    tick: TICK,
    state: STATE,
    observe: OBSERVE,
    observe_deadline_ms: OBSERVE_DEADLINE_MS,
};

/// One gate job (`gateq.rs`): keyed `repo.branch.tip`.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Job {
    pub repo: String,
    pub branch: String,
    pub tip: String,
    pub bead: String,
    /// A fix branch goes first.
    pub fix: bool,
    #[serde(default)]
    pub express: bool,
    pub priority: u8,
    pub enqueued_ms: u64,
}

impl Job {
    pub fn key(&self) -> String {
        format!("{}.{}.{}", self.repo, self.branch, self.tip)
    }
}

/// The `gateq` projection and the host gate admission.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub inbox: Vec<Job>,
    pub claimed: BTreeMap<usize, Vec<Job>>,
    pub running_by_repo: BTreeMap<String, u32>,
    /// Free slots of the host gate admission (the `container` class depth).
    pub free_slots: u32,
    /// Each slot's running leg, for the slots in `gating` whose leg started.
    #[serde(default)]
    pub legs: BTreeMap<usize, Leg>,
    /// `SPIRA_GATE_TIMEOUT` and the folded `SPIRA_GATE_LOCK_WAIT`, as pinned, in seconds.
    #[serde(default)]
    pub gate_timeout: u64,
    #[serde(default)]
    pub lock_wait: u64,
    /// `SPIRA_BUILD_CPU_WEIGHT`, the `CPUWeight` each leg unit starts under.
    #[serde(default)]
    pub cpu_weight: Option<u64>,
    /// `$SPIRA_RUN`, where each leg writes its output and status.
    #[serde(default)]
    pub run_dir: String,
    #[serde(default)]
    pub now_ms: u64,
    /// A round placed on this host holds the host round slot. Only an express job is claimed meanwhile.
    #[serde(default)]
    pub host_round_open: bool,
    /// The base environment a transient unit does not inherit: release, PATH, HOME, config spec.
    #[serde(default)]
    pub base_env: Vec<(String, String)>,
}

/// One leg as the probe found it: still running, or ended with its status (`None`: it ended
/// without writing one — killed, or never started) and, for a gate leg, `classify`'s answer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Leg {
    pub running: bool,
    pub rc: Option<i32>,
    pub verdict: Option<String>,
    pub reason: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    #[default]
    Idle,
    Claimed,
    Gating,
    Filing,
    Dropped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    /// tick, `pick` = Some, admission free.
    Picked,
    /// tick, inbox empty or no admission.
    Nothing,
    TipGoneOrMoved,
    Discarded,
    TipMatches,
    GateRan,
    GateKilledOrTimedOut,
    Completed,
    SchedulerRestart,
}

pub static TABLE: &[(State, Trigger, State)] = &[
    (State::Idle, Trigger::Picked, State::Claimed),
    (State::Idle, Trigger::Nothing, State::Idle),
    (State::Claimed, Trigger::TipGoneOrMoved, State::Dropped),
    (State::Dropped, Trigger::Discarded, State::Idle),
    (State::Claimed, Trigger::TipMatches, State::Gating),
    (State::Gating, Trigger::GateRan, State::Filing),
    (State::Gating, Trigger::GateKilledOrTimedOut, State::Filing),
    (State::Filing, Trigger::Completed, State::Idle),
    (State::Claimed, Trigger::SchedulerRestart, State::Idle),
    (State::Gating, Trigger::SchedulerRestart, State::Idle),
];

/// `check_tip`: proceed, or drop a job whose branch is gone or moved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TipCheck {
    Proceed,
    Gone,
    Moved,
}

/// `classify`'s answer: the verdict and the reason a non-verdict carries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateRun {
    pub verdict: String,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Slot {
    pub state: State,
    pub job: Option<Job>,
    pub started_ms: Option<u64>,
    /// The current leg's `unit.start` has succeeded, so an absent unit with no status is a
    /// leg that died, not one still to start.
    #[serde(default)]
    pub leg_started: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stall: Option<Stall>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stall {
    pub state: State,
    pub leg_started: bool,
    pub since_ms: u64,
}

/// One slot per `certify_par`, each single-flight.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "WrittenCarry", into = "WrittenCarry")]
pub struct Carry {
    pub slots: Vec<Slot>,
}

/// A carry as it is written (its state event, the observe's input, read back on every outcome):
/// the slots up to the last one in use, and how many slots there are. A wide pool of idle slots
/// is then a number, not one record each to write and parse.
#[derive(Serialize, Deserialize)]
struct WrittenCarry {
    slots: Vec<Slot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    width: Option<usize>,
}

/// One row per slot in use (`slot/0003`) and the pool's width.
fn split_slots(body: &str) -> BTreeMap<String, String> {
    let Ok(written) = serde_json::from_str::<WrittenCarry>(body) else {
        return BTreeMap::new();
    };
    let width = written
        .width
        .unwrap_or(written.slots.len())
        .max(written.slots.len());
    let mut rows: BTreeMap<String, String> = written
        .slots
        .iter()
        .enumerate()
        .filter(|(_, s)| **s != Slot::default())
        .map(|(i, s)| {
            (
                format!("slot/{i:04}"),
                serde_json::to_string(s).unwrap_or_default(),
            )
        })
        .collect();
    rows.insert("width".into(), width.to_string());
    rows
}

fn join_slots(rows: &BTreeMap<String, String>) -> String {
    let width: usize = rows.get("width").and_then(|w| w.parse().ok()).unwrap_or(0);
    let mut slots = vec![];
    for (k, v) in rows.iter().filter(|(k, _)| k.starts_with("slot/")) {
        let Some(i) = k["slot/".len()..].parse::<usize>().ok() else {
            continue;
        };
        let Ok(slot) = serde_json::from_str::<Slot>(v) else {
            continue;
        };
        if slots.len() <= i {
            slots.resize(i + 1, Slot::default());
        }
        slots[i] = slot;
    }
    serde_json::to_string(&Carry { slots }.padded(width)).unwrap_or_default()
}

impl Carry {
    fn padded(mut self, width: usize) -> Self {
        if self.slots.len() < width {
            self.slots.resize(width, Slot::default());
        }
        self
    }
}

impl From<Carry> for WrittenCarry {
    fn from(c: Carry) -> Self {
        let width = c.slots.len();
        let mut slots = c.slots;
        slots.truncate(
            slots
                .iter()
                .rposition(|s| *s != Slot::default())
                .map_or(0, |i| i + 1),
        );
        WrittenCarry {
            width: (slots.len() < width).then_some(width),
            slots,
        }
    }
}

impl From<WrittenCarry> for Carry {
    fn from(w: WrittenCarry) -> Self {
        let mut slots = w.slots;
        slots.resize(slots.len().max(w.width.unwrap_or(0)), Slot::default());
        Carry { slots }
    }
}

fn word(state: State) -> String {
    serde_json::to_string(&state)
        .unwrap_or_default()
        .trim_matches('"')
        .to_string()
}

pub fn step(state: State, event: Trigger) -> Result<State, String> {
    TABLE
        .iter()
        .find(|(s, e, _)| *s == state && *e == event)
        .map(|(_, _, to)| *to)
        .ok_or_else(|| format!("{NAME}: {event:?} is not legal in state {}", word(state)))
}

/// `pick_key`'s order (`landing_pass::gateq::order_key`): fix branches first, then express,
/// then priority, then the repo with the fewest running, then age. Every slot drains the one queue in the
/// one order, so `slot` does not change the answer.
pub fn pick(snap: &Snapshot, _slot: usize) -> Option<Job> {
    let running = |repo: &str| snap.running_by_repo.get(repo).copied().unwrap_or(0) as usize;
    snap.inbox
        .iter()
        .min_by_key(|j| {
            landing_pass::gateq::order_key(
                j.fix,
                j.express,
                i64::from(j.priority),
                running(&j.repo),
                u128::from(j.enqueued_ms),
            )
        })
        .cloned()
}

pub fn check_tip(job: &Job, tip: Option<&str>) -> TipCheck {
    match tip {
        None => TipCheck::Gone,
        Some(t) if t != job.tip => TipCheck::Moved,
        Some(_) => TipCheck::Proceed,
    }
}

/// Only the gate's own status may yield FAIL; not-found, not-started and killed are NO_VERDICT.
/// `gate_worker::classify` itself, read back as the verdict word and its reason.
pub fn classify(rc: i32, out: &str) -> GateRun {
    let run = gate_worker::classify(rc, out.to_string());
    GateRun {
        verdict: run.outcome.word().to_string(),
        reason: run.reason,
    }
}

/// A slot's act input: the slot and its job.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotJob {
    pub slot: usize,
    pub job: Job,
}

/// `complete`'s and `retain_output`'s input: the job, where its gate leg wrote, and when it ran.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filing {
    pub slot: usize,
    pub job: Job,
    /// The leg's status: `None` when it ended without one (killed, or never started).
    pub rc: Option<i32>,
    pub out_path: String,
    pub started_ms: u64,
    pub finished_ms: u64,
}

/// The status a leg that ended without writing one is classified under: killed.
const KILLED: i32 = 137;
/// The status of a gate leg whose start was refused: it did not start.
const NOT_STARTED: i32 = -1;

/// Where slot `slot`'s `leg` for `job` writes its output and its status.
pub fn leg_paths(run_dir: &str, slot: usize, leg: &str, job: &Job) -> (String, String) {
    let base = format!(
        "{run_dir}/gate-worker/legs/{slot}/{leg}-{:016x}",
        runtime::event::fnv1a(&job.key())
    );
    (format!("{base}.out"), format!("{base}.rc"))
}

/// The leg's unit key: slot first so its outcome names the slot it belongs to.
fn leg_key(slot: usize, leg: &str, job: &Job) -> String {
    format!("{slot}/{leg}/{}/{}/{}", job.repo, job.branch, job.tip)
}

/// The slot a leg's unit key names.
fn slot_of_leg(key: &str) -> Option<usize> {
    key.split('/').next()?.parse().ok()
}

/// A leg as a transient unit: the command, its output and its status written beside it so the
/// probe can read how it ended after the unit is collected.
fn leg_act(snap: &Snapshot, slot: usize, leg: &str, job: &Job) -> Act {
    let (out, rc) = leg_paths(&snap.run_dir, slot, leg, job);
    let script = r#"out=$1 rc=$2; shift 2; mkdir -p "$(dirname "$out")"; rm -f "$rc"; "$@" > "$out" 2>&1; echo $? > "$rc.tmp" && mv "$rc.tmp" "$rc""#;
    let mut argv: Vec<String> = ["sh", "-c", script, "leg", &out, &rc]
        .map(String::from)
        .to_vec();
    argv.extend(["gate.sh", &job.branch, &job.repo].map(String::from));
    let env = vec![
        (
            "SPIRA_GATE_LOCK_WAIT".to_string(),
            snap.lock_wait.to_string(),
        ),
        ("SPIRA_GATE_BEAD".to_string(), job.bead.clone()),
    ];
    let env = with_defaults(env, &snap.base_env);
    let unit = runtime::units::UnitSpec {
        task: NAME.into(),
        key: leg_key(slot, leg, job),
        argv,
        env,
        cwd: None,
    };
    let key = unit.key.clone();
    let props = runtime::units::UnitProps {
        cpu_weight: snap.cpu_weight,
        ..Default::default()
    };
    Act::new(UNIT_START, key).with_input(
        serde_json::to_string(&runtime::units::StartSpec { unit, props }).unwrap_or_default(),
    )
}

fn slot_input(slot: usize, job: &Job) -> String {
    serde_json::to_string(&SlotJob {
        slot,
        job: job.clone(),
    })
    .unwrap_or_default()
}

/// A slot waiting on an effect outcome or a leg-start answer resolves in seconds; one that has not
/// moved for `STUCK_MS` lost its outcome and would otherwise hold its slot, and the gate, forever.
fn watchdog(slot: &mut Slot, now_ms: u64) -> bool {
    let quick = match slot.state {
        State::Idle => false,
        State::Claimed | State::Dropped | State::Filing => true,
        State::Gating => !slot.leg_started,
    };
    if !quick {
        slot.stall = None;
        return false;
    }
    let since = match slot.stall {
        Some(s) if s.state == slot.state && s.leg_started == slot.leg_started => s.since_ms,
        _ => {
            slot.stall = Some(Stall {
                state: slot.state,
                leg_started: slot.leg_started,
                since_ms: now_ms,
            });
            return false;
        }
    };
    now_ms.saturating_sub(since) > STUCK_MS
}

/// What the probe's snapshot moves each slot to. An idle slot claims the next job while host
/// admission has room and, while a host round is open, only an express one: the number of legs
/// started is the control, never a limit on a leg. Measured: with two legs running, a round's passes
/// went red on timing and per-unit io.pressure put those legs and their compile cache on top. Retired
/// when the tests no longer depend on elapsed time and the overlap is measured again
/// (`law-a-concurrency-ceiling-names-its-measurement`).
/// A slot with a job picked waits; a slot whose leg ended moves on: a gate leg to filing; a slot whose leg is gone with no status, after a restart, gives its claim back.
/// The CLAIM, TIP, DISCARD and COMPLETE outcomes move a slot in `on_outcome`.
pub fn decide(carry: &Carry, snap: &Snapshot) -> (Carry, Vec<Act>) {
    let mut next = carry.clone();
    let mut acts = vec![];
    let held: Vec<String> = carry
        .slots
        .iter()
        .filter_map(|s| s.job.as_ref().map(Job::key))
        .collect();
    let mut free = snap.free_slots;
    let startable =
        |j: &&Job| !held.contains(&j.key()) && startable_now(j.express, snap.host_round_open);
    let mut queue = Snapshot {
        inbox: snap.inbox.iter().filter(startable).cloned().collect(),
        ..snap.clone()
    };
    for (i, slot) in next.slots.iter_mut().enumerate() {
        if watchdog(slot, snap.now_ms) {
            acts.push(Act::new(RECOVER, i.to_string()).with_input(i.to_string()));
            *slot = Slot::default();
        }
        match (slot.state, slot.job.clone()) {
            (State::Idle, _) if free > 0 => {
                let Some(job) = pick(&queue, i) else { continue };
                queue.inbox.retain(|j| j.key() != job.key());
                *queue.running_by_repo.entry(job.repo.clone()).or_default() += 1;
                free -= 1;
                acts.push(Act::new(CLAIM, job.key()).with_input(slot_input(i, &job)));
                *slot = Slot {
                    state: State::Claimed,
                    job: Some(job),
                    started_ms: Some(snap.now_ms),
                    leg_started: false,
                    stall: None,
                };
            }
            (State::Gating, Some(job)) if slot.leg_started => {
                let Some(leg) = snap.legs.get(&i).filter(|l| !l.running) else {
                    continue;
                };
                let (out_path, _) = leg_paths(&snap.run_dir, i, "gate", &job);
                let filing = Filing {
                    slot: i,
                    job: job.clone(),
                    rc: leg.rc,
                    out_path,
                    started_ms: slot.started_ms.unwrap_or(snap.now_ms),
                    finished_ms: snap.now_ms,
                };
                let input = serde_json::to_string(&filing).unwrap_or_default();
                if leg.verdict.as_deref() != Some("PASS") {
                    acts.push(
                        Act::new(RETAIN_OUTPUT, format!("{}.out", job.key()))
                            .with_input(input.clone()),
                    );
                }
                acts.push(Act::new(COMPLETE, format!("done/{}", job.key())).with_input(input));
                *slot = Slot {
                    state: State::Filing,
                    leg_started: false,
                    ..slot.clone()
                };
            }
            _ => {}
        }
    }
    (next, acts)
}

/// A slot's step on one of its own effects' outcomes: CLAIM → TIP; TIP → gate leg, or drop;
/// a leg's start recorded; DISCARD → idle; COMPLETE → idle (the drain goes on at once).
pub fn on_outcome(
    carry: &Carry,
    effect: &str,
    input: &str,
    ok: bool,
    body: &str,
    pins: &Snapshot,
) -> (Carry, Vec<Act>) {
    let mut next = carry.clone();
    let mut acts = vec![];
    // Not a refused start or write: the slot's watchdog recovers it.
    if !ok && body == runtime::engine::LOST_AT_RESTART {
        return (next, acts);
    }
    if effect == UNIT_START {
        let Ok(spec) = serde_json::from_str::<runtime::units::UnitSpec>(input) else {
            return (next, acts);
        };
        let Some(i) = slot_of_leg(&spec.key) else {
            return (next, acts);
        };
        let Some(slot) = next.slots.get_mut(i) else {
            return (next, acts);
        };
        match (slot.state, ok) {
            (State::Gating, true) => slot.leg_started = true,
            (State::Gating, false) => {
                if let Some(job) = slot.job.clone() {
                    let (out_path, _) = leg_paths(&pins.run_dir, i, "gate", &job);
                    let f = Filing {
                        slot: i,
                        job: job.clone(),
                        rc: Some(NOT_STARTED),
                        out_path,
                        started_ms: slot.started_ms.unwrap_or(0),
                        finished_ms: slot.started_ms.unwrap_or(0),
                    };
                    let input = serde_json::to_string(&f).unwrap_or_default();
                    acts.push(
                        Act::new(RETAIN_OUTPUT, format!("{}.out", job.key()))
                            .with_input(input.clone()),
                    );
                    acts.push(Act::new(COMPLETE, format!("done/{}", job.key())).with_input(input));
                    slot.state = State::Filing;
                }
            }
            _ => {}
        }
        return (next, acts);
    }
    let Ok(sj) = serde_json::from_str::<SlotJob>(input) else {
        return (next, acts);
    };
    let Some(slot) = next.slots.get_mut(sj.slot) else {
        return (next, acts);
    };
    if slot.job.as_ref() != Some(&sj.job) {
        return (next, acts);
    }
    match (slot.state, effect, ok) {
        (State::Claimed, CLAIM, true) => {
            acts.push(Act::new(TIP, sj.job.key()).with_input(input.to_string()))
        }
        (State::Claimed, CLAIM, false) => *slot = Slot::default(),
        (State::Claimed, TIP, true) => {
            match check_tip(&sj.job, Some(body.trim()).filter(|t| !t.is_empty())) {
                TipCheck::Proceed => {
                    acts.push(leg_act(pins, sj.slot, "gate", &sj.job));
                    slot.state = State::Gating;
                }
                TipCheck::Gone | TipCheck::Moved => {
                    acts.push(
                        Act::new(DISCARD, format!("{}/{}", sj.slot, sj.job.key()))
                            .with_input(input.to_string()),
                    );
                    slot.state = State::Dropped;
                }
            }
        }
        (State::Dropped, DISCARD, _) => *slot = Slot::default(),
        (State::Filing, COMPLETE, true) => *slot = Slot::default(),
        _ => {}
    }
    (next, acts)
}

/// The pinned values a leg is built from: `$SPIRA_RUN`, `SPIRA_GATE_TIMEOUT`, and
/// `SPIRA_GATE_LOCK_WAIT` folded by `gate_worker::lock_wait` to at least twice the timeout.
pub fn pins(pinned: &BTreeMap<String, String>) -> Snapshot {
    let timeout = pinned.get("SPIRA_GATE_TIMEOUT").map(String::as_str);
    let gate_timeout = timeout
        .and_then(|t| t.trim().parse().ok())
        .filter(|t| *t > 0)
        .unwrap_or(2_700);
    let lock_wait = gate_worker::lock_wait(
        timeout,
        pinned
            .get("SPIRA_GATE_LOCK_WAIT")
            .map(String::as_str)
            .filter(|v| !v.trim().is_empty()),
    );
    let base_env = spira_config::process::spec()
        .map(|toml| base_env(vec![], &toml))
        .unwrap_or_default();
    Snapshot {
        run_dir: pinned.get("SPIRA_RUN").cloned().unwrap_or_default(),
        gate_timeout,
        lock_wait,
        cpu_weight: pinned
            .get("SPIRA_BUILD_CPU_WEIGHT")
            .and_then(|w| w.trim().parse().ok()),
        base_env,
        ..Snapshot::default()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GateWorker {
    /// `SPIRA_CERTIFY_PAR`: how many slots drain at once.
    pub slots: usize,
    pub pinned: BTreeMap<String, String>,
}

impl GateWorker {
    pub fn new(slots: usize, pinned: BTreeMap<String, String>) -> Self {
        GateWorker { slots, pinned }
    }

    pub fn from_settings<S: task_kernel::Settings>(settings: &S) -> Self {
        let pinned = kit::pin(settings, NAME, KEYS);
        let slots = pinned["SPIRA_CERTIFY_PAR"]
            .trim()
            .parse()
            .ok()
            .filter(|n| *n > 0)
            .unwrap_or_else(|| {
                panic!("{NAME} refuses to build: SPIRA_CERTIFY_PAR must be a positive integer")
            });
        Self::new(slots, pinned)
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, kit::Retrying::new(self, &SHAPE, CADENCE_MS)).with_rows(
            runtime::event::RowCodec {
                stream: STREAM,
                also: &[],
                tag: STATE,
                split: split_slots,
                join: join_slots,
            },
        )
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("gate.worker/boot", STREAM, EventKind::new(TICK, ""))
    }
}

impl Handler for GateWorker {
    fn interests(&self) -> &[EventKindTag] {
        &[
            TICK,
            EFFECT_SUCCEEDED,
            EFFECT_FAILED,
            EFFECT_TIMED_OUT,
            runtime::units::UNIT_RAN,
        ]
    }

    fn handle(&self, _ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        // N slots, each single-flight; a carry recorded under a smaller N grows, never shrinks
        // past a slot still holding a job.
        let mut carry: Carry = kit::carry(&SHAPE, view);
        let keep = carry
            .slots
            .iter()
            .rposition(|s| s.job.is_some())
            .map_or(0, |i| i + 1);
        carry.slots.resize(self.slots.max(keep), Slot::default());
        // One of its own legs ended (its `unit.ran`, routed to this stream by unit name): the
        // slot's status is read now, so the slot moves on at once rather than at the next tick.
        let own_leg_ran = runtime::units::UnitRan::from_event_kind(&ev.kind)
            .is_some_and(|r| r.key_for(NAME).is_some());
        if ev.kind.tag == runtime::units::UNIT_RAN && !own_leg_ran {
            return vec![];
        }
        if ev.kind.tag == TICK || own_leg_ran {
            return vec![Command::Probe(EffectSpec::probe(
                OBSERVE,
                serde_json::to_string(&carry).unwrap_or_default(),
                OBSERVE_DEADLINE_MS,
            ))];
        }
        let Some(spec) = task_kernel::answers::answered_spec(view, ev) else {
            return vec![];
        };
        if spec.name == OBSERVE {
            let Some(snap) = kit::observed::<Snapshot>(&SHAPE, view, ev) else {
                return vec![];
            };
            let (next, acts) = decide(&carry, &snap);
            let stuck = next
                .slots
                .iter()
                .filter_map(|s| s.stall.map(|st| st.since_ms + STUCK_MS + 1))
                .min();
            let mut out = kit::commands(&SHAPE, ACTS, EMITS, &carry, &next, acts);
            out.extend(stuck.map(|at| Command::Due { at }));
            return out;
        }
        let ok = ev.kind.tag == EFFECT_SUCCEEDED;
        let (next, acts) = on_outcome(
            &carry,
            &spec.name,
            &spec.input,
            ok,
            &ev.kind.body,
            &pins(&self.pinned),
        );
        let mut out = kit::commands(&SHAPE, ACTS, EMITS, &carry, &next, acts);
        // A filed verdict frees its slot: the drain goes on at once rather than a tick later.
        if spec.name == COMPLETE && ok {
            out.push(Command::Due { at: ev.at });
        }
        out
    }
}

// ---------------------------------------------------------------------------------------------
// Runners: the queue is `landing_pass::gateq` and admission `landing_pass::real::admission_free`,
// in this process; the branch tip is a `git` child; the legs run as transient units.

fn queue<E: Host + Needs>(e: &E) -> landing_pass::gateq::GateQueue {
    landing_pass::gateq::GateQueue::new(e.run_dir()).announcing(e.gate_say())
}

pub fn task_job(j: &landing_pass::gateq::Job) -> Job {
    Job {
        repo: j.repo.clone(),
        branch: j.branch.clone(),
        tip: j.tip.clone(),
        bead: j.bead.clone(),
        fix: j.fix,
        express: j.express,
        priority: j.priority.clamp(0, i64::from(u8::MAX)) as u8,
        enqueued_ms: (j.queued / 1_000_000) as u64,
    }
}

fn slot_job(input: &str, effect: &str) -> Result<SlotJob, String> {
    serde_json::from_str(input).map_err(|e| format!("{effect}: bad input: {e}"))
}

fn read_leg(rc_path: &str, out_path: &str) -> (Option<i32>, String) {
    let rc = std::fs::read_to_string(rc_path)
        .ok()
        .and_then(|t| t.trim().parse().ok());
    (rc, std::fs::read_to_string(out_path).unwrap_or_default())
}

/// Whether a queued job may start now: a host round holds back every job but an express one.
pub fn startable_now(express: bool, host_round_open: bool) -> bool {
    task_kernel::startable_now(express, host_round_open)
}

/// A round placed on this host holds the host round slot; a round on a VM or the forge never takes it.
pub fn host_round_open<E: Needs>(e: &E) -> bool {
    host_round_open_in(e.vm_state_dir())
}

/// `host_round_open` for the slot's state directory; no directory reads as no host round.
pub fn host_round_open_in(state_dir: Option<&std::path::Path>) -> bool {
    state_dir.is_some_and(round_vm::host::HostSlot::is_held)
}

/// The snapshot: the queue's inbox, claims and per-repo running counts; free admission; and for
/// each slot whose leg started, whether it still runs and, once ended, how.
pub fn observe<E: Host + Needs>(e: &E, input: &str) -> Result<String, String> {
    let carry: Carry = serde_json::from_str(input).unwrap_or_default();
    let mut pinned = BTreeMap::new();
    for k in KEYS {
        pinned.insert(k.to_string(), spira_config::process::cfg(k)?);
    }
    let par: usize = pinned["SPIRA_CERTIFY_PAR"]
        .trim()
        .parse()
        .map_err(|_| "SPIRA_CERTIFY_PAR must be a positive integer".to_string())?;
    let q = queue(e);
    spira_config::process::spec()?;
    let mut snap = pins(&pinned);
    snap.run_dir = e.run_dir().display().to_string();
    snap.inbox = q.queued().iter().map(task_job).collect();
    snap.claimed = q
        .claimed_slots()
        .into_iter()
        .map(|s| (s, q.claimed(s).iter().map(task_job).collect()))
        .collect();
    snap.running_by_repo = q
        .running_by_repo()
        .into_iter()
        .map(|(r, n)| (r, n as u32))
        .collect();
    snap.free_slots =
        landing_pass::real::admission_free(&e.run_dir().join("gate-admission"), par) as u32;
    snap.host_round_open = host_round_open(e);
    snap.now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    for (i, slot) in carry.slots.iter().enumerate() {
        let (Some(job), true) = (&slot.job, slot.leg_started) else {
            continue;
        };
        let leg = match slot.state {
            State::Gating => "gate",
            _ => continue,
        };
        let (out_path, rc_path) = leg_paths(&snap.run_dir, i, leg, job);
        // Ask the unit before reading the files, so a leg ending in between is seen with its files.
        let unit_present = e
            .units()
            .ok_or("no unit manager configured")?
            .facts(&runtime::units::UnitHandle::of(NAME, &leg_key(i, leg, job)).map_err(|e| e.0)?)
            .map_err(|e| e.0)?
            .state
            != runtime::units::UnitState::Absent;
        let (rc, out) = read_leg(&rc_path, &out_path);
        let running = rc.is_none() && unit_present;
        let run = (!running && leg == "gate" && has_trace(rc, &out))
            .then(|| classify(rc.unwrap_or(KILLED), &out));
        snap.legs.insert(
            i,
            Leg {
                running,
                rc,
                verdict: run.as_ref().map(|r| r.verdict.clone()),
                reason: run.and_then(|r| r.reason),
            },
        );
    }
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

pub use task_kernel::git::{git, git_out};

/// `git rev-parse refs/heads/<branch>` in the job's repository; empty when it is gone.
pub fn tip(input: &str) -> Result<String, String> {
    let sj = slot_job(input, TIP)?;
    let home = spira_config::resolve::locate_home_for_process()?;
    let Some(root) = spira_config::repos::Registry::from_env(std::env::vars().collect(), &home)
        .root(&sj.job.repo)
    else {
        return Ok(String::new());
    };
    Ok(git(
        std::path::Path::new(&root),
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{}", sj.job.branch),
        ],
        5,
    )
    .unwrap_or_default()
    .trim()
    .to_string())
}

/// Claim the chosen job for the slot: one rename, refused when it is already claimed.
pub fn claim<E: Host + Needs>(e: &E, input: &str) -> Result<String, String> {
    let sj = slot_job(input, CLAIM)?;
    queue(e)
        .claim_job(sj.slot, &sj.job.repo, &sj.job.branch, &sj.job.tip)
        .map(|_| format!("slot {} claimed {}", sj.slot, sj.job.key()))
        .ok_or_else(|| format!("{CLAIM}: {} is no longer queued — refused", sj.job.key()))
}

/// Drop the slot's claim on a job whose branch is gone or moved.
pub fn discard<E: Host + Needs>(e: &E, input: &str) -> Result<String, String> {
    let sj = slot_job(input, DISCARD)?;
    let q = queue(e);
    let job = q
        .claimed_job(sj.slot, &sj.job.repo, &sj.job.branch, &sj.job.tip)
        .ok_or_else(|| {
            format!(
                "{DISCARD}: slot {} does not hold {} — refused",
                sj.slot,
                sj.job.key()
            )
        })?;
    q.discard(sj.slot, &job);
    Ok(format!("slot {} dropped {}", sj.slot, sj.job.key()))
}

fn filing(input: &str, effect: &str) -> Result<Filing, String> {
    serde_json::from_str(input).map_err(|e| format!("{effect}: bad input: {e}"))
}

fn gate_run(f: &Filing) -> Result<landing_pass::model::GateRun, String> {
    let out = std::fs::read_to_string(&f.out_path).unwrap_or_default();
    if !has_trace(f.rc, &out) {
        return Err(format!(
            "{} ended with no status and no output",
            f.job.key()
        ));
    }
    Ok(gate_worker::classify(f.rc.unwrap_or(KILLED), out))
}

fn has_trace(rc: Option<i32>, out: &str) -> bool {
    rc.is_some() || !out.is_empty()
}

/// Keep a non-PASS gate's whole output (the newest 300 are kept).
pub fn retain_output<E: Host + Needs>(e: &E, input: &str) -> Result<String, String> {
    let f = filing(input, RETAIN_OUTPUT)?;
    let run = gate_run(&f).map_err(|why| format!("{RETAIN_OUTPUT}: {why} — refused"))?;
    let q = queue(e);
    let job = q
        .claimed_job(f.slot, &f.job.repo, &f.job.branch, &f.job.tip)
        .unwrap_or_else(|| {
            landing_pass::gateq::Job::new(
                &f.job.repo,
                &f.job.branch,
                &f.job.bead,
                &f.job.tip,
                f.job.fix,
            )
        });
    q.retain_output(&job, &run.out)
        .map(|p| p.display().to_string())
        .map_err(|e| format!("{RETAIN_OUTPUT}: {e}"))
}

/// File the verdict for the pass and free the slot's claim; the leg's files go with it.
pub fn complete<E: Host + Needs>(e: &E, input: &str) -> Result<String, String> {
    let f = filing(input, COMPLETE)?;
    let run = gate_run(&f).map_err(|why| {
        format!("{COMPLETE}: {why} — refused, the claim is recovered and the tip gated again")
    })?;
    let q = queue(e);
    let job = q
        .claimed_job(f.slot, &f.job.repo, &f.job.branch, &f.job.tip)
        .ok_or_else(|| {
            format!(
                "{COMPLETE}: slot {} does not hold {} — refused",
                f.slot,
                f.job.key()
            )
        })?;
    let word = run.outcome.word();
    let settled = q
        .settle(
            f.slot,
            &landing_pass::gateq::Done {
                job,
                run,
                started_ms: f.started_ms,
                finished_ms: f.finished_ms,
                gate: String::new(),
            },
        )
        .map_err(|e| format!("{COMPLETE}: {e}"))?;
    let mut word = match &settled {
        landing_pass::gateq::Settled::Requeued => {
            "ended without a verdict, queued again".to_string()
        }
        _ => word.to_string(),
    };
    if let landing_pass::gateq::Settled::Held(h) = &settled {
        let lc = spira_store::lc_call::LcClient::socket(e.lc_socket())
            .within(std::time::Duration::from_secs(5));
        let hold = |bead: &str, why: &str| {
            lc.call(&["hold", bead, "wait", why, NAME])
                .map_err(|e| e.to_string())
                .and_then(|r| {
                    if r.code == 0 {
                        Ok(())
                    } else {
                        Err(format!("spira-lc hold exited {}: {}", r.code, r.why()))
                    }
                })
        };
        word = hold_verdictless(h, hold);
    }
    let (out, rc) = leg_paths(&e.run_dir().display().to_string(), f.slot, "gate", &f.job);
    let _ = std::fs::remove_file(out);
    let _ = std::fs::remove_file(rc);
    Ok(format!("{} → {word}", f.job.key()))
}

/// Hold the bead. A hold that could not be placed is named in the answer: the filed verdict is
/// already in, so the failure is reported, never retried.
fn hold_verdictless(
    h: &landing_pass::gateq::Hold,
    hold: impl FnOnce(&str, &str) -> Result<(), String>,
) -> String {
    match hold(&h.bead, &h.reason) {
        Ok(()) => "held (hold placed)".to_string(),
        Err(why) => format!("held ({why})"),
    }
}

/// A slot's claims go back to the inbox.
pub fn recover<E: Host + Needs>(e: &E, input: &str) -> Result<String, String> {
    let slot: usize = input
        .trim()
        .parse()
        .map_err(|_| format!("{RECOVER}: bad slot {input:?}"))?;
    queue(e).recover(slot);
    Ok(format!("slot {slot} recovered"))
}

pub use task_kernel::unit_env::{base_env, leg_env, with_defaults};

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    /// The state directory of the VM pool, when the host has one.
    fn vm_state_dir(&self) -> Option<&std::path::Path>;
    fn gate_say(&self) -> landing_pass::gateq::Say;
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host + Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: GateWorker::boot,
        cadence_ms: |_| CADENCE_MS,
        files: gate_worker_files::<S>,
        units: |_| vec![],
        forge: &[],
        topics: &[
            spira_pub::topics::GATE_JOBS,
            task_kernel::topics::ALL_REF_TOPICS,
        ],
        period: None,
        effects: EFFECTS,
        runners: {
            use crate::gate_worker::*;
            &[
                (OBSERVE, |e, _, s| observe(e, &s.input)),
                (TIP, |_, _, s| tip(&s.input)),
                (CLAIM, |e, _, s| claim(e, &s.input)),
                (DISCARD, |e, _, s| discard(e, &s.input)),
                (RETAIN_OUTPUT, |e, _, s| retain_output(e, &s.input)),
                (COMPLETE, |e, _, s| complete(e, &s.input)),
                (RECOVER, |e, _, s| recover(e, &s.input)),
            ]
        },
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| GateWorker::from_settings(s).registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("gate.worker.claim", runtime::pools::EffectClass::Store),
    ("gate.worker.complete", runtime::pools::EffectClass::Store),
    ("gate.worker.discard", runtime::pools::EffectClass::Store),
    ("gate.worker.observe", runtime::pools::EffectClass::Store),
    ("gate.worker.recover", runtime::pools::EffectClass::Store),
    (
        "gate.worker.retain_output",
        runtime::pools::EffectClass::Host,
    ),
    ("gate.worker.tip", runtime::pools::EffectClass::Git),
];

fn gate_worker_files<S: task_kernel::Settings>(s: &S) -> Vec<std::path::PathBuf> {
    let gate = s.run_dir().join("gate-worker");
    let slots: usize = s
        .task_config()
        .get("SPIRA_CERTIFY_PAR")
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(1);
    let mut files = vec![
        gate.join("legs"),
        spira_config::admission::Pool::Gate.dir(s.run_dir()),
    ];
    files.push(s.run_dir().join("rounds"));
    files.push(s.repo_map().to_path_buf());
    for n in 0..slots {
        files.push(gate.join("legs").join(n.to_string()));
    }
    files
}
#[cfg(test)]
mod env_tests {
    use super::*;

    #[test_id(tag71v7)]
    #[test]
    fn a_leg_keeps_the_variable_it_set_and_gains_the_base_it_lacks() {
        let env = leg_env(
            vec![("HOME".into(), "mine".into())],
            "rel",
            "home",
            "cfg",
            "tail",
        );
        let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("HOME"), Some("mine"));
        assert_eq!(get("SPIRA_RELEASE"), Some("rel"));
        assert_eq!(get("SPIRA_TOML"), Some("cfg"));
        assert_eq!(get("PATH"), Some("rel/bin:rel/spira:tail"));
    }

    #[test_id(t1v22r8)]
    #[test]
    fn a_host_round_holds_back_every_job_but_an_express_one() {
        assert!(startable_now(true, true));
        assert!(!startable_now(false, true));
        assert!(startable_now(false, false));
    }
}

#[cfg(test)]
mod decision_tests {
    use super::*;
    use runtime::taskrig::TaskRig;

    fn job(repo: &str, branch: &str, tip: &str) -> Job {
        Job {
            repo: repo.into(),
            branch: branch.into(),
            tip: tip.into(),
            bead: "b".into(),
            ..Job::default()
        }
    }

    fn snap(inbox: Vec<Job>, free: u32) -> Snapshot {
        Snapshot {
            inbox,
            free_slots: free,
            run_dir: "run-pin".into(),
            now_ms: 1_000,
            lock_wait: 5_400,
            ..Snapshot::default()
        }
    }

    fn carry(slots: Vec<Slot>) -> Carry {
        Carry { slots }
    }

    fn slot(state: State, j: &Job) -> Slot {
        Slot {
            state,
            job: Some(j.clone()),
            started_ms: Some(10),
            ..Slot::default()
        }
    }

    fn effects(acts: &[Act]) -> Vec<&str> {
        acts.iter().map(|a| a.effect.as_str()).collect()
    }

    #[test_id(tosg6x2)]
    #[test]
    fn the_step_table_allows_a_claim_from_idle_and_refuses_a_completion_from_idle() {
        assert_eq!(step(State::Idle, Trigger::Picked), Ok(State::Claimed));
        let refused = step(State::Idle, Trigger::Completed).unwrap_err();
        assert!(refused.contains("idle"), "{refused}");
        assert!(refused.starts_with(NAME), "{refused}");
    }

    #[test_id(tfdaqfl)]
    #[test]
    fn a_scheduler_restart_frees_a_claimed_or_gating_slot_and_no_other() {
        assert_eq!(
            step(State::Claimed, Trigger::SchedulerRestart),
            Ok(State::Idle)
        );
        assert_eq!(
            step(State::Gating, Trigger::SchedulerRestart),
            Ok(State::Idle)
        );
        assert!(step(State::Filing, Trigger::SchedulerRestart).is_err());
    }

    #[test_id(tqkassv)]
    #[test]
    fn a_fix_branch_is_picked_before_an_express_job_and_express_before_the_rest() {
        let plain = job("r", "a", "1");
        let express = Job {
            express: true,
            ..job("r", "b", "2")
        };
        let fix = Job {
            fix: true,
            ..job("r", "c", "3")
        };
        let snap = snap(vec![plain.clone(), express.clone(), fix.clone()], 1);
        assert_eq!(pick(&snap, 0), Some(fix));
        let snap = Snapshot {
            inbox: vec![plain, express.clone()],
            ..snap
        };
        assert_eq!(pick(&snap, 0), Some(express));
    }

    #[test_id(t4fujs3)]
    #[test]
    fn the_repo_with_fewer_running_jobs_is_picked_before_an_older_job() {
        let busy = Job {
            enqueued_ms: 1,
            ..job("busy", "a", "1")
        };
        let idle = Job {
            enqueued_ms: 9,
            ..job("idle", "a", "1")
        };
        let mut s = snap(vec![busy, idle.clone()], 1);
        s.running_by_repo.insert("busy".into(), 2);
        assert_eq!(pick(&s, 0), Some(idle));
        assert_eq!(pick(&snap(vec![], 1), 0), None);
    }

    #[test_id(tbcn6sb)]
    #[test]
    fn a_branch_that_is_gone_or_moved_is_not_gated_and_one_at_its_tip_is() {
        let j = job("r", "b", "abc");
        assert_eq!(check_tip(&j, None), TipCheck::Gone);
        assert_eq!(check_tip(&j, Some("def")), TipCheck::Moved);
        assert_eq!(check_tip(&j, Some("abc")), TipCheck::Proceed);
    }

    #[test_id(tgm1mb1)]
    #[test]
    fn a_status_the_gate_did_not_choose_is_no_verdict_with_its_reason() {
        for (rc, why) in [
            (-1, "gate-did-not-start"),
            (127, "gate-not-found"),
            (137, "gate-killed"),
        ] {
            let run = classify(rc, "");
            assert_eq!(run.verdict, NO_VERDICT, "rc {rc}");
            assert_eq!(run.reason.as_deref(), Some(why), "rc {rc}");
        }
        assert_ne!(classify(1, "").verdict, NO_VERDICT);
    }

    #[test_id(t6x979n)]
    #[test]
    fn an_idle_slot_claims_the_picked_job_and_records_the_claim() {
        let j = job("r", "b", "t");
        let (next, acts) = decide(&carry(vec![Slot::default()]), &snap(vec![j.clone()], 1));
        assert_eq!(effects(&acts), [CLAIM]);
        assert_eq!(acts[0].key, j.key());
        assert_eq!(next.slots[0].state, State::Claimed);
        assert_eq!(next.slots[0].job, Some(j));
        assert_eq!(next.slots[0].started_ms, Some(1_000));
    }

    #[test_id(tq6h72q)]
    #[test]
    fn no_slot_claims_without_a_free_admission_or_with_an_empty_inbox() {
        let j = job("r", "b", "t");
        let c = carry(vec![Slot::default()]);
        assert_eq!(decide(&c, &snap(vec![j], 0)), (c.clone(), vec![]));
        assert_eq!(decide(&c, &snap(vec![], 3)), (c.clone(), vec![]));
    }

    #[test_id(t17mcw3)]
    #[test]
    fn two_idle_slots_claim_two_different_jobs_and_a_third_job_waits_for_admission() {
        let jobs = vec![job("r", "a", "1"), job("r", "b", "2"), job("r", "c", "3")];
        let c = carry(vec![Slot::default(), Slot::default(), Slot::default()]);
        let (next, acts) = decide(&c, &snap(jobs, 2));
        assert_eq!(effects(&acts), [CLAIM, CLAIM]);
        assert_ne!(acts[0].key, acts[1].key);
        assert_eq!(next.slots[2].state, State::Idle);
    }

    #[test_id(tf408fv)]
    #[test]
    fn a_job_a_slot_already_holds_is_not_claimed_again() {
        let j = job("r", "b", "t");
        let c = carry(vec![slot(State::Claimed, &j), Slot::default()]);
        let (_, acts) = decide(&c, &snap(vec![j], 2));
        assert!(acts.is_empty(), "{acts:?}");
    }

    #[test_id(tp4ymb5)]
    #[test]
    fn while_a_host_round_is_open_only_an_express_job_is_claimed() {
        let plain = job("r", "a", "1");
        let express = Job {
            express: true,
            ..job("r", "b", "2")
        };
        let mut s = snap(vec![plain.clone()], 1);
        s.host_round_open = true;
        let c = carry(vec![Slot::default()]);
        assert!(decide(&c, &s).1.is_empty());
        s.inbox.push(express.clone());
        let (_, acts) = decide(&c, &s);
        assert_eq!(acts[0].key, express.key());
    }

    fn gating(j: &Job) -> Slot {
        Slot {
            leg_started: true,
            ..slot(State::Gating, j)
        }
    }

    fn with_leg(mut s: Snapshot, leg: Leg) -> Snapshot {
        s.legs.insert(0, leg);
        s
    }

    #[test_id(t07euga)]
    #[test]
    fn a_passing_leg_is_filed_without_keeping_its_output() {
        let j = job("r", "b", "t");
        let leg = Leg {
            running: false,
            rc: Some(0),
            verdict: Some("PASS".into()),
            reason: None,
        };
        let (next, acts) = decide(&carry(vec![gating(&j)]), &with_leg(snap(vec![], 0), leg));
        assert_eq!(effects(&acts), [COMPLETE]);
        assert_eq!(next.slots[0].state, State::Filing);
        let filing: Filing = serde_json::from_str(&acts[0].input).unwrap();
        assert_eq!(
            (filing.rc, filing.started_ms, filing.finished_ms),
            (Some(0), 10, 1_000)
        );
        assert!(filing
            .out_path
            .starts_with("run-pin/gate-worker/legs/0/gate-"));
    }

    #[test_id(thysdh5)]
    #[test]
    fn a_failed_leg_keeps_its_output_before_it_is_filed() {
        let j = job("r", "b", "t");
        let leg = Leg {
            running: false,
            rc: Some(1),
            verdict: Some("FAIL".into()),
            reason: None,
        };
        let (_, acts) = decide(&carry(vec![gating(&j)]), &with_leg(snap(vec![], 0), leg));
        assert_eq!(effects(&acts), [RETAIN_OUTPUT, COMPLETE]);
        assert_eq!(acts[0].key, format!("{}.out", j.key()));
        assert_eq!(acts[1].key, format!("done/{}", j.key()));
    }

    #[test_id(t27myc4)]
    #[test]
    fn a_leg_still_running_or_not_yet_probed_leaves_its_slot_alone() {
        let j = job("r", "b", "t");
        let c = carry(vec![gating(&j)]);
        let running = Leg {
            running: true,
            ..Leg::default()
        };
        assert_eq!(
            decide(&c, &with_leg(snap(vec![], 0), running)),
            (c.clone(), vec![])
        );
        assert_eq!(decide(&c, &snap(vec![], 0)), (c.clone(), vec![]));
    }

    #[test_id(totkbjz)]
    #[test]
    fn a_slot_waiting_on_an_outcome_is_recovered_once_it_has_not_moved_for_the_stuck_limit() {
        let j = job("r", "b", "t");
        let c = carry(vec![slot(State::Claimed, &j)]);
        let mut s = snap(vec![], 0);
        s.now_ms = 5_000;
        let (seen, acts) = decide(&c, &s);
        assert!(acts.is_empty());
        assert_eq!(seen.slots[0].stall.map(|st| st.since_ms), Some(5_000));
        s.now_ms = 5_000 + STUCK_MS;
        assert!(decide(&seen, &s).1.is_empty());
        s.now_ms = 5_000 + STUCK_MS + 1;
        let (freed, acts) = decide(&seen, &s);
        assert_eq!(effects(&acts), [RECOVER]);
        assert_eq!(freed.slots[0].state, State::Idle);
    }

    #[test_id(tag5i57)]
    #[test]
    fn a_gating_slot_with_a_started_leg_never_stalls_however_long_the_leg_runs() {
        let j = job("r", "b", "t");
        let c = carry(vec![gating(&j)]);
        let mut s = snap(vec![], 0);
        s.now_ms = 10 * STUCK_MS;
        let (next, acts) = decide(&c, &s);
        assert!(acts.is_empty());
        assert_eq!(next.slots[0].stall, None);
    }

    fn outcome(c: &Carry, effect: &str, j: &Job, ok: bool, body: &str) -> (Carry, Vec<Act>) {
        let input = slot_input(0, j);
        on_outcome(c, effect, &input, ok, body, &snap(vec![], 0))
    }

    #[test_id(tj3if5f)]
    #[test]
    fn a_claim_that_succeeded_asks_for_the_branch_tip_and_one_that_failed_frees_the_slot() {
        let j = job("r", "b", "t");
        let c = carry(vec![slot(State::Claimed, &j)]);
        let (next, acts) = outcome(&c, CLAIM, &j, true, "");
        assert_eq!(effects(&acts), [TIP]);
        assert_eq!(next, c);
        let (next, acts) = outcome(&c, CLAIM, &j, false, "taken");
        assert!(acts.is_empty());
        assert_eq!(next.slots[0], Slot::default());
    }

    #[test_id(td38yhk)]
    #[test]
    fn a_tip_that_matches_starts_the_gate_leg_as_a_unit_keyed_by_its_slot() {
        let j = job("r", "b", "t");
        let c = carry(vec![slot(State::Claimed, &j)]);
        let (next, acts) = outcome(&c, TIP, &j, true, "t\n");
        assert_eq!(effects(&acts), [UNIT_START]);
        assert_eq!(next.slots[0].state, State::Gating);
        let start: runtime::units::StartSpec = serde_json::from_str(&acts[0].input).unwrap();
        assert_eq!(start.unit.key, "0/gate/r/b/t");
        assert!(start
            .unit
            .argv
            .ends_with(&["gate.sh".into(), "b".into(), "r".into()]));
        assert!(start
            .unit
            .env
            .contains(&("SPIRA_GATE_LOCK_WAIT".into(), "5400".into())));
        assert!(start
            .unit
            .env
            .contains(&("SPIRA_GATE_BEAD".into(), "b".into())));
    }

    #[test_id(tqkmbjy)]
    #[test]
    fn a_tip_that_moved_or_is_gone_discards_the_claim() {
        let j = job("r", "b", "t");
        let c = carry(vec![slot(State::Claimed, &j)]);
        for body in ["other", "", "  \n"] {
            let (next, acts) = outcome(&c, TIP, &j, true, body);
            assert_eq!(effects(&acts), [DISCARD], "{body:?}");
            assert_eq!(next.slots[0].state, State::Dropped);
        }
    }

    #[test_id(tuj4ez5)]
    #[test]
    fn a_discard_frees_the_slot_whether_or_not_it_succeeded() {
        let j = job("r", "b", "t");
        let c = carry(vec![slot(State::Dropped, &j)]);
        for ok in [true, false] {
            assert_eq!(outcome(&c, DISCARD, &j, ok, "").0.slots[0], Slot::default());
        }
    }

    #[test_id(ty50peh)]
    #[test]
    fn a_completed_filing_frees_the_slot_and_a_failed_one_keeps_it_for_the_retry() {
        let j = job("r", "b", "t");
        let c = carry(vec![slot(State::Filing, &j)]);
        assert_eq!(
            outcome(&c, COMPLETE, &j, true, "").0.slots[0],
            Slot::default()
        );
        assert_eq!(outcome(&c, COMPLETE, &j, false, "no").0, c);
    }

    #[test_id(ts6tz0a)]
    #[test]
    fn an_outcome_for_a_job_the_slot_no_longer_holds_changes_nothing() {
        let held = job("r", "b", "t");
        let stale = job("r", "b", "old");
        let c = carry(vec![slot(State::Claimed, &held)]);
        assert_eq!(outcome(&c, CLAIM, &stale, true, ""), (c.clone(), vec![]));
        let input = serde_json::to_string(&SlotJob { slot: 9, job: held }).unwrap();
        let out = on_outcome(&c, CLAIM, &input, true, "", &snap(vec![], 0));
        assert_eq!(out, (c, vec![]));
    }

    #[test_id(tyi1zs0)]
    #[test]
    fn an_outcome_lost_at_restart_is_left_to_the_watchdog() {
        let j = job("r", "b", "t");
        let c = carry(vec![slot(State::Claimed, &j)]);
        let input = slot_input(0, &j);
        let out = on_outcome(
            &c,
            CLAIM,
            &input,
            false,
            runtime::engine::LOST_AT_RESTART,
            &snap(vec![], 0),
        );
        assert_eq!(out, (c, vec![]));
    }

    fn started(j: &Job, ok: bool, c: &Carry) -> (Carry, Vec<Act>) {
        let pins = snap(vec![], 0);
        let Act { input, .. } = leg_act(&pins, 0, "gate", j);
        let start: runtime::units::StartSpec = serde_json::from_str(&input).unwrap();
        let unit = serde_json::to_string(&start.unit).unwrap();
        on_outcome(c, UNIT_START, &unit, ok, "", &pins)
    }

    #[test_id(tuzcvs4)]
    #[test]
    fn a_leg_start_that_succeeded_is_recorded_on_its_slot() {
        let j = job("r", "b", "t");
        let c = carry(vec![slot(State::Gating, &j)]);
        let (next, acts) = started(&j, true, &c);
        assert!(acts.is_empty());
        assert!(next.slots[0].leg_started);
    }

    #[test_id(tx4mle8)]
    #[test]
    fn a_leg_start_that_was_refused_files_a_not_started_verdict_at_once() {
        let j = job("r", "b", "t");
        let c = carry(vec![slot(State::Gating, &j)]);
        let (next, acts) = started(&j, false, &c);
        assert_eq!(effects(&acts), [RETAIN_OUTPUT, COMPLETE]);
        assert_eq!(next.slots[0].state, State::Filing);
        let filing: Filing = serde_json::from_str(&acts[1].input).unwrap();
        assert_eq!(filing.rc, Some(NOT_STARTED));
    }

    #[test_id(tfpw2oq)]
    #[test]
    fn a_leg_writes_under_its_slot_and_a_slot_is_read_back_from_its_unit_key() {
        let j = job("r", "b", "t");
        let (out, rc) = leg_paths("run", 3, "gate", &j);
        assert!(out.starts_with("run/gate-worker/legs/3/gate-") && out.ends_with(".out"));
        assert_eq!(rc.trim_end_matches(".rc"), out.trim_end_matches(".out"));
        assert_eq!(slot_of_leg(&leg_key(3, "gate", &j)), Some(3));
        assert_eq!(slot_of_leg("x/gate"), None);
    }

    #[test_id(t1smwfj)]
    #[test]
    fn an_observe_that_timed_out_leaves_the_task_asking_for_nothing_more() {
        let mut rig = TaskRig::new(1, GateWorker::new(1, BTreeMap::new()).registration())
            .unwrap()
            .timing_out();
        let (_, stream, kind) = GateWorker::boot();
        rig.tick(stream, kind).unwrap();
        let asked: Vec<&str> = rig.requested().iter().map(|q| q.name.as_str()).collect();
        assert_eq!(asked, [OBSERVE]);
    }
}
