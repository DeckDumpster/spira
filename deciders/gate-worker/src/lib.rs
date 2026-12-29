use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use decider::{Ask, Codec, Decider, Decision, Effect, Event, Input, Outcome, Request, Values};
use serde::{Deserialize, Serialize};
use unit_model::{UnitRan, UNIT_RAN};

pub const NAME: &str = "gate.worker";
pub const OBSERVE: &str = "gate.worker.observe";
pub const TIP: &str = "gate.worker.tip";
pub const CLAIM: &str = "gate.worker.claim";
pub const DISCARD: &str = "gate.worker.discard";
pub const RETAIN_OUTPUT: &str = "gate.worker.retain_output";
pub const COMPLETE: &str = "gate.worker.complete";
pub const RECOVER: &str = "gate.worker.recover";
pub const RETURN: &str = "gate.worker.return";
pub const WITHDRAW: &str = "gate.worker.withdraw";
pub const CANCEL: &str = "gate.worker.cancel";
pub const UNIT_START: &str = "unit.start";
/// The caller a leg names itself by: a gate it admitted by headroom takes no pool slot of its own.
pub const CALLER: &str = "gate-worker";
/// The file under the round VM state directory a round writes as it takes the host.
pub const HOST_SLOT_FILE: &str = "host-round.lock";

/// The least time between two passes.
pub const CADENCE_MS: u64 = 30_000;
pub const OBSERVE_DEADLINE_MS: u64 = 5_000;
const UNIT_START_DEADLINE_MS: u64 = 10_000;
/// A slot that has waited this long on an answer it will not get is recovered.
pub const STUCK_MS: u64 = 120_000;
/// How many claims may go ahead of a waiting job before it is overdue: see [`pick`].
pub const MAX_CLAIMS_AHEAD: u32 = 4;

pub const KEYS: &[&str] = &[
    "SPIRA_GATE_TIMEOUT",
    "SPIRA_GATE_LOCK_WAIT",
    "SPIRA_RUN",
    "SPIRA_BUILD_CPU_WEIGHT",
    "SPIRA_GATE_IO_SOME_AVG10_MAX",
    "SPIRA_GATE_CPU_SOME_AVG10_MAX",
    "SPIRA_GATE_MEM_AVAILABLE_MIN_MIB",
    "SPIRA_ROUND_VM_STATE_DIR",
];

/// The status a leg that ended without writing one is classified under: killed.
pub const KILLED: i32 = 137;
/// The status of a gate leg whose start was refused: it did not start.
pub const NOT_STARTED: i32 = -1;

/// One gate job, keyed `repo.branch.tip`.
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
    /// The tip changes the gate's own files, so no round takes it until this gate passes it.
    #[serde(default)]
    pub gate_owned: bool,
    /// The repository's rounds never take the host round slot.
    #[serde(default)]
    pub rounds_off_host: bool,
    pub priority: u8,
    pub enqueued_ms: u64,
}

impl Job {
    pub fn key(&self) -> String {
        format!("{}.{}.{}", self.repo, self.branch, self.tip)
    }

    /// Whether the job is claimed, and left running, while a host round is open.
    pub fn keeps_host(&self) -> bool {
        self.express || self.gate_owned || self.rounds_off_host
    }
}

/// What the observe read: the queue, the host's gate admission and each started leg's end.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub inbox: Vec<Job>,
    pub claimed: BTreeMap<usize, Vec<Job>>,
    pub running_by_repo: BTreeMap<String, u32>,
    /// Each slot's running leg, for the slots in `gating` whose leg started.
    #[serde(default)]
    pub legs: BTreeMap<usize, Leg>,
    #[serde(default)]
    pub gate_timeout: u64,
    #[serde(default)]
    pub lock_wait: u64,
    /// The `CPUWeight` each leg unit starts under.
    #[serde(default)]
    pub cpu_weight: Option<u64>,
    /// Where each leg writes its output and status.
    #[serde(default)]
    pub run_dir: String,
    #[serde(default)]
    pub now_ms: u64,
    /// A round placed on this host holds the host round slot; only a job that [`Job::keeps_host`]
    /// is claimed meanwhile.
    #[serde(default)]
    pub host_round_open: bool,
    /// The repository the open round is for; `None` with a round open is a round that named none,
    /// which holds back every repository.
    #[serde(default)]
    pub host_round_repo: Option<String>,
    /// The host's io pressure `some avg10`; `None` when it could not be read.
    #[serde(default)]
    pub io_some_avg10: Option<f64>,
    /// The host's cpu pressure `some avg10`; `None` when it could not be read.
    #[serde(default)]
    pub cpu_some_avg10: Option<f64>,
    /// `MemAvailable` in MiB; `None` when it could not be read.
    #[serde(default)]
    pub mem_available_mib: Option<u64>,
    /// What a transient unit does not inherit: release, PATH, HOME and the config spec.
    #[serde(default)]
    pub base_env: Vec<(String, String)>,
    /// The carry's [`Carry::passed`], which the pass hands to [`pick`]; the observe reads none.
    #[serde(skip)]
    pub passed: BTreeMap<String, u32>,
}

/// One leg as the observe found it: still running, or ended with its status (`None`: it ended
/// without writing one) and, for a gate leg, how that status reads as a verdict.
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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Slot {
    pub state: State,
    pub job: Option<Job>,
    pub started_ms: Option<u64>,
    /// The current leg's `unit.start` has succeeded, so an absent unit with no status is a leg
    /// that died, not one still to start.
    #[serde(default)]
    pub leg_started: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stall: Option<Stall>,
    /// The base environment the snapshot that claimed the job gave, for the leg it starts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<(String, String)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stall {
    pub state: State,
    pub leg_started: bool,
    pub since_ms: u64,
}

/// One slot per gate in flight, each single-flight, and one spare idle slot.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "WrittenCarry", into = "WrittenCarry")]
pub struct Carry {
    pub slots: Vec<Slot>,
    /// Beads sent back whose gate is not yet withdrawn, until a withdrawal succeeds.
    pub owed: BTreeSet<String>,
    /// For each waiting job, by key, the claims that have gone ahead of it.
    pub passed: BTreeMap<String, u32>,
}

/// A carry as it is written: the slots up to the last one in use, and how many slots there are,
/// so a wide pool of idle slots is a number and not one record each.
#[derive(Serialize, Deserialize)]
struct WrittenCarry {
    slots: Vec<Slot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    width: Option<usize>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    owed: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    passed: BTreeMap<String, u32>,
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
            owed: c.owed,
            passed: c.passed,
        }
    }
}

impl From<WrittenCarry> for Carry {
    fn from(w: WrittenCarry) -> Self {
        let mut slots = w.slots;
        slots.resize(slots.len().max(w.width.unwrap_or(0)), Slot::default());
        Carry {
            slots,
            owed: w.owed,
            passed: w.passed,
        }
    }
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
    if !written.owed.is_empty() {
        rows.insert("owed".into(), serde_json::to_string(&written.owed).unwrap_or_default());
    }
    if !written.passed.is_empty() {
        rows.insert("passed".into(), json(&written.passed));
    }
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
    slots.resize(slots.len().max(width), Slot::default());
    let owed = rows
        .get("owed")
        .and_then(|o| serde_json::from_str(o).ok())
        .unwrap_or_default();
    let passed = rows
        .get("passed")
        .and_then(|p| serde_json::from_str(p).ok())
        .unwrap_or_default();
    json(&Carry {
        slots,
        owed,
        passed,
    })
}

/// A slot's request input: the slot and its job.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotJob {
    pub slot: usize,
    pub job: Job,
}

/// What `complete` and `retain_output` are asked: the job, where its gate leg wrote, and when it ran.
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

/// Whether an open host round holds back the gates of `job_repo`: only those of the repository
/// it is for, or all of them when it named none.
pub fn round_holds(open: bool, round_repo: Option<&str>, job_repo: &str) -> bool {
    open && round_repo.is_none_or(|r| r == job_repo)
}

/// The host round slot as read: whether a round holds it, and the repository it is for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostRound {
    pub open: bool,
    pub repo: Option<String>,
}

impl HostRound {
    pub fn holds(&self, job_repo: &str) -> bool {
        round_holds(self.open, self.repo.as_deref(), job_repo)
    }
}

impl Snapshot {
    pub fn round_holds(&self, job_repo: &str) -> bool {
        round_holds(
            self.host_round_open,
            self.host_round_repo.as_deref(),
            job_repo,
        )
    }
}

/// Whether a queued job may start now: a round that holds back its repository holds back every
/// job but one that keeps the host.
pub fn startable_now(keeps_host: bool, host_round_open: bool) -> bool {
    keeps_host || !host_round_open
}

/// Whether the host has headroom for another gate: cpu and io pressure at or under their lines
/// and `MemAvailable` at or over its floor. A reading that could not be taken admits. Nothing
/// here names a repository, and with no host round open a gate with none running is always admitted.
pub fn admits_gate(running: usize, snap: &Snapshot, config: &Config) -> bool {
    (running == 0 && !snap.host_round_open)
        || (snap.io_some_avg10.is_none_or(|v| v <= config.io_some_avg10_max)
            && snap.cpu_some_avg10.is_none_or(|v| v <= config.cpu_some_avg10_max)
            && snap
                .mem_available_mib
                .is_none_or(|v| v >= config.mem_available_min_mib))
}

/// The order jobs are taken in, smallest first: base fixes, then express, then the lowest
/// priority number; among those, the repository running the fewest, then the oldest.
pub fn order_key(
    fix: bool,
    express: bool,
    priority: i64,
    running_in_repo: usize,
    queued: u128,
) -> (bool, bool, i64, usize, u128) {
    (!fix, !express, priority, running_in_repo, queued)
}

/// The job a slot takes next from the one queue, among those that may start now: [`order_key`],
/// with a gate-owned job ahead of every priority number. A job [`MAX_CLAIMS_AHEAD`] claims have
/// gone ahead of is overdue: it goes before every job but a fix or express one, the most passed
/// over first. While a host round holds an overdue job back, no host job that is less overdue
/// starts either (fix and express apart), so the slot is free for it in the gap.
pub fn pick(snap: &Snapshot) -> Option<Job> {
    let running = |repo: &str| snap.running_by_repo.get(repo).copied().unwrap_or(0) as usize;
    let startable = |j: &Job| startable_now(j.keeps_host(), snap.round_holds(&j.repo));
    let passed = |j: &Job| snap.passed.get(&j.key()).copied().unwrap_or(0);
    let overdue = |j: &Job| passed(j) >= MAX_CLAIMS_AHEAD;
    let turn = |j: &Job| (Reverse(passed(j)), j.enqueued_ms);
    let held_back = snap
        .inbox
        .iter()
        .filter(|j| overdue(j) && !startable(j))
        .map(turn)
        .min();
    snap.inbox
        .iter()
        .filter(|j| startable(j))
        .filter(|j| {
            j.fix || j.express || j.rounds_off_host || held_back.is_none_or(|held| turn(j) < held)
        })
        .min_by_key(|j| {
            let (fix, express, priority, running, queued) = order_key(
                j.fix,
                j.express,
                i64::from(j.priority),
                running(&j.repo),
                u128::from(j.enqueued_ms),
            );
            let due = overdue(j).then(|| turn(j));
            (
                fix,
                express,
                due.is_none(),
                due,
                !j.gate_owned,
                priority,
                running,
                queued,
            )
        })
        .cloned()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TipCheck {
    Proceed,
    Gone,
    Moved,
}

/// Proceed, or drop a job whose branch is gone or moved.
pub fn check_tip(job: &Job, tip: Option<&str>) -> TipCheck {
    match tip {
        None => TipCheck::Gone,
        Some(t) if t != job.tip => TipCheck::Moved,
        Some(_) => TipCheck::Proceed,
    }
}

/// A gate lock holder may legitimately run two full trials, so a waiter waits for both.
pub fn lock_wait(timeout: Option<&str>, explicit: Option<&str>) -> u64 {
    let t = gate_timeout(timeout);
    let floor = 2 * t;
    explicit
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map_or(floor, |e| e.max(floor))
}

/// `SPIRA_GATE_TIMEOUT` in seconds; a value that is not a positive number is the default.
pub fn gate_timeout(timeout: Option<&str>) -> u64 {
    timeout
        .and_then(|v| v.trim().parse().ok())
        .filter(|n| *n > 0)
        .unwrap_or(2700)
}

/// Where slot `slot`'s `leg` for `job` writes its output and its status.
pub fn leg_paths(run_dir: &str, slot: usize, leg: &str, job: &Job) -> (String, String) {
    let base = format!(
        "{run_dir}/gate-worker/legs/{slot}/{leg}-{:016x}",
        conditions::fnv1a(&job.key())
    );
    (format!("{base}.out"), format!("{base}.rc"))
}

/// The leg's unit key: slot first so its end names the slot it belongs to.
pub fn leg_key(slot: usize, leg: &str, job: &Job) -> String {
    format!("{slot}/{leg}/{}/{}/{}", job.repo, job.branch, job.tip)
}

fn slot_of_leg(key: &str) -> Option<usize> {
    key.split('/').next()?.parse().ok()
}

/// The `unit.start` input: the unit and the properties it starts under, as the unit manager reads it.
#[derive(Serialize)]
struct Start {
    task: &'static str,
    key: String,
    argv: Vec<String>,
    env: Vec<(String, String)>,
    cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    props: Option<Props>,
}

#[derive(Serialize)]
struct Props {
    cpu_weight: u64,
}

fn with_defaults(
    mut vars: Vec<(String, String)>,
    base: &[(String, String)],
) -> Vec<(String, String)> {
    for (k, v) in base {
        if !vars.iter().any(|(have, _)| have == k) {
            vars.push((k.clone(), v.clone()));
        }
    }
    vars
}

#[derive(Debug)]
pub struct Config {
    pub run_dir: String,
    pub lock_wait: u64,
    pub cpu_weight: Option<u64>,
    /// `SPIRA_GATE_IO_SOME_AVG10_MAX`.
    pub io_some_avg10_max: f64,
    /// `SPIRA_GATE_CPU_SOME_AVG10_MAX`.
    pub cpu_some_avg10_max: f64,
    /// `SPIRA_GATE_MEM_AVAILABLE_MIN_MIB`.
    pub mem_available_min_mib: u64,
}

fn act(name: &str, key: impl Into<String>, input: impl Into<String>) -> Effect {
    let deadline_ms = match name {
        UNIT_START => UNIT_START_DEADLINE_MS,
        _ => 5_000,
    };
    Effect::Request(Request {
        name: name.to_string(),
        key: key.into(),
        input: input.into(),
        deadline_ms,
    })
}

fn slot_input(slot: usize, job: &Job) -> String {
    serde_json::to_string(&SlotJob {
        slot,
        job: job.clone(),
    })
    .unwrap_or_default()
}

fn json<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

/// A leg as a transient unit: the command, its output and its status written beside it so the
/// observe can read how it ended after the unit is collected.
fn leg_start(config: &Config, env: &[(String, String)], slot: usize, leg: &str, job: &Job) -> Effect {
    let (out, rc) = leg_paths(&config.run_dir, slot, leg, job);
    let script = r#"out=$1 rc=$2; shift 2; mkdir -p "$(dirname "$out")"; rm -f "$rc"; "$@" > "$out" 2>&1; echo $? > "$rc.tmp" && mv "$rc.tmp" "$rc""#;
    let mut argv: Vec<String> = ["sh", "-c", script, "leg", &out, &rc]
        .map(String::from)
        .to_vec();
    argv.extend(["gate.sh", &job.branch, &job.repo].map(String::from));
    let vars = vec![
        (
            "SPIRA_GATE_LOCK_WAIT".to_string(),
            config.lock_wait.to_string(),
        ),
        ("SPIRA_GATE_BEAD".to_string(), job.bead.clone()),
        ("SPIRA_GATE_CALLER".to_string(), CALLER.to_string()),
    ];
    let key = leg_key(slot, leg, job);
    let start = Start {
        task: NAME,
        key: key.clone(),
        argv,
        env: with_defaults(vars, env),
        cwd: None,
        props: config.cpu_weight.map(|cpu_weight| Props { cpu_weight }),
    };
    act(UNIT_START, key, json(&start))
}

/// A slot waiting on an answer resolves in seconds; one that has not moved for `STUCK_MS` lost it
/// and would otherwise hold its slot, and the gate, forever.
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

/// A gate that does not keep the host gives it to a round: an unasked leg's claim goes back to the queue, a
/// running or starting one is asked to cancel, again on each pass until it ends.
fn yield_to_round(slot: &mut Slot, i: usize, job: &Job, snap: &Snapshot) -> Option<Effect> {
    if !snap.round_holds(&job.repo) || job.keeps_host() {
        return None;
    }
    let running_or_starting = !slot.leg_started || snap.legs.get(&i).is_some_and(|l| l.running);
    let key = format!("{i}/{}", job.key());
    match slot.state {
        State::Claimed => {
            *slot = Slot::default();
            Some(act(RETURN, key, slot_input(i, job)))
        }
        State::Gating if running_or_starting => Some(act(CANCEL, key, slot_input(i, job))),
        _ => None,
    }
}

/// What the observe's snapshot moves each slot to. A claimed file the slot's carry does not hold
/// goes back to the inbox. An idle slot claims the job [`pick`] names while host admission has
/// room, and every job left waiting counts that claim as one ahead of it; a slot whose leg ended
/// moves on to filing; a slot stuck on an answer is recovered.
fn pass(config: &Config, carry: &Carry, snap: &Snapshot, now_ms: u64) -> (Carry, Vec<Effect>) {
    let mut next = carry.clone();
    let mut acts = vec![];
    let held: Vec<String> = carry
        .slots
        .iter()
        .filter_map(|s| s.job.as_ref().map(Job::key))
        .collect();
    for (slot, jobs) in &snap.claimed {
        let own = carry
            .slots
            .get(*slot)
            .and_then(|s| s.job.as_ref())
            .map(Job::key);
        for stray in jobs.iter().filter(|j| Some(j.key()) != own) {
            acts.push(act(
                RETURN,
                format!("{slot}/{}", stray.key()),
                slot_input(*slot, stray),
            ));
        }
    }
    let mut running = held.len();
    let waiting = |j: &&Job| !held.contains(&j.key());
    let mut queue = Snapshot {
        inbox: snap.inbox.iter().filter(waiting).cloned().collect(),
        passed: carry.passed.clone(),
        ..snap.clone()
    };
    queue
        .passed
        .retain(|key, _| snap.inbox.iter().any(|j| j.key() == *key));
    for (i, slot) in next.slots.iter_mut().enumerate() {
        if watchdog(slot, now_ms) {
            acts.push(act(RECOVER, i.to_string(), i.to_string()));
            *slot = Slot::default();
        }
        if let Some(effect) = slot
            .job
            .clone()
            .and_then(|job| yield_to_round(slot, i, &job, snap))
        {
            acts.push(effect);
            continue;
        }
        match (slot.state, slot.job.clone()) {
            (State::Idle, _)
                if admits_gate(running, snap, config) =>
            {
                let Some(job) = pick(&queue) else { continue };
                running += 1;
                queue.inbox.retain(|j| j.key() != job.key());
                queue.passed.remove(&job.key());
                for waiting in &queue.inbox {
                    let ahead = queue.passed.entry(waiting.key()).or_default();
                    *ahead = ahead.saturating_add(1);
                }
                *queue.running_by_repo.entry(job.repo.clone()).or_default() += 1;
                acts.push(act(CLAIM, job.key(), slot_input(i, &job)));
                *slot = Slot {
                    state: State::Claimed,
                    job: Some(job),
                    started_ms: Some(now_ms),
                    env: snap.base_env.clone(),
                    ..Slot::default()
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
                    started_ms: slot.started_ms.unwrap_or(now_ms),
                    finished_ms: now_ms,
                };
                let input = json(&filing);
                if leg.verdict.as_deref() != Some("PASS") {
                    acts.push(act(RETAIN_OUTPUT, format!("{}.out", job.key()), input.clone()));
                }
                acts.push(act(COMPLETE, format!("done/{}", job.key()), input));
                *slot = Slot {
                    state: State::Filing,
                    leg_started: false,
                    ..slot.clone()
                };
            }
            _ => {}
        }
    }
    next.passed = queue.passed;
    (next, acts)
}

/// A slot's step on the answer to one of its own requests: a claim asks the branch tip, the tip
/// starts the gate leg or drops the claim, a leg's start is recorded, a discard frees the slot and
/// a filed verdict frees it too (the drain goes on at once).
fn answered(
    config: &Config,
    carry: &Carry,
    name: &str,
    input: &str,
    ok: bool,
    body: &str,
) -> (Carry, Vec<Effect>) {
    let mut next = carry.clone();
    let mut acts = vec![];
    if name == UNIT_START {
        let Some(i) = serde_json::from_str::<UnitKey>(input)
            .ok()
            .and_then(|u| slot_of_leg(&u.key))
        else {
            return (next, acts);
        };
        let Some(slot) = next.slots.get_mut(i) else {
            return (next, acts);
        };
        match (slot.state, ok) {
            (State::Gating, true) => slot.leg_started = true,
            (State::Gating, false) => {
                if let Some(job) = slot.job.clone() {
                    let (out_path, _) = leg_paths(&config.run_dir, i, "gate", &job);
                    let started = slot.started_ms.unwrap_or(0);
                    let filing = json(&Filing {
                        slot: i,
                        job: job.clone(),
                        rc: Some(NOT_STARTED),
                        out_path,
                        started_ms: started,
                        finished_ms: started,
                    });
                    acts.push(act(
                        RETAIN_OUTPUT,
                        format!("{}.out", job.key()),
                        filing.clone(),
                    ));
                    acts.push(act(COMPLETE, format!("done/{}", job.key()), filing));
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
    match (slot.state, name, ok) {
        (State::Claimed, CLAIM, true) => acts.push(act(TIP, sj.job.key(), input)),
        (State::Claimed, CLAIM, false) => *slot = Slot::default(),
        (State::Claimed, TIP, true) => {
            match check_tip(&sj.job, Some(body.trim()).filter(|t| !t.is_empty())) {
                TipCheck::Proceed => {
                    acts.push(leg_start(config, &slot.env, sj.slot, "gate", &sj.job));
                    slot.env.clear();
                    slot.state = State::Gating;
                }
                TipCheck::Gone | TipCheck::Moved => {
                    acts.push(act(DISCARD, format!("{}/{}", sj.slot, sj.job.key()), input));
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

/// The beads a delivered `bead/<id>/state` message says left `SUBMITTED` for `REWORK`.
pub fn sent_back(delivered: &[String]) -> BTreeSet<String> {
    #[derive(Deserialize)]
    struct Told {
        topic: String,
        payload: String,
    }
    #[derive(Deserialize)]
    struct Moved {
        state: String,
        from: Option<String>,
    }
    delivered
        .iter()
        .filter_map(|d| serde_json::from_str::<Told>(d.strip_prefix("topic:")?).ok())
        .filter_map(|t| {
            let moved = serde_json::from_str::<Moved>(&t.payload).ok()?;
            let sent_back = moved.state == "REWORK" && moved.from.as_deref() == Some("SUBMITTED");
            let bead = t.topic.strip_prefix("bead/")?.strip_suffix("/state")?;
            (sent_back && !bead.is_empty() && !bead.contains('/')).then(|| bead.to_string())
        })
        .collect()
}

#[derive(Deserialize)]
struct UnitKey {
    key: String,
}

#[derive(Default)]
pub struct Decide {
    asks: Vec<Ask>,
}

/// Whether `body` is the end of a leg this task started.
fn own_leg_ran(body: &str) -> bool {
    serde_json::from_str::<UnitRan>(body)
        .ok()
        .is_some_and(|r| r.key_for(NAME).is_some())
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const CODEC: Option<Codec> = Some(Codec {
        split: split_slots,
        join: join_slots,
    });
    const TOPICS: &'static [&'static str] = &["gate/+/+", "ref/#", "bead/+/state"];
    const HEARS: &'static [&'static str] = &[UNIT_RAN];
    const WATCHES: &'static [decider::Watch] = &[
        decider::Watch::File(decider::Root::Run, "gate-worker/legs"),
        decider::Watch::File(decider::Root::Run, "rounds"),
        decider::Watch::PathOrBelow {
            key: "SPIRA_ROUND_VM_STATE_DIR",
            root: decider::Root::Run,
            under: "round-vm",
            below: &[HOST_SLOT_FILE],
        },
        decider::Watch::RepoMap,
    ];

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let timeout = Some(values.get("SPIRA_GATE_TIMEOUT")?);
        let explicit = Some(values.get("SPIRA_GATE_LOCK_WAIT")?).filter(|v| !v.trim().is_empty());
        Ok(Config {
            run_dir: values.get("SPIRA_RUN")?.to_string(),
            lock_wait: lock_wait(timeout, explicit),
            cpu_weight: values
                .get("SPIRA_BUILD_CPU_WEIGHT")?
                .trim()
                .parse()
                .ok(),
            io_some_avg10_max: values
                .get("SPIRA_GATE_IO_SOME_AVG10_MAX")?
                .trim()
                .parse()
                .map_err(|_| "SPIRA_GATE_IO_SOME_AVG10_MAX must be a number".to_string())?,
            cpu_some_avg10_max: values
                .get("SPIRA_GATE_CPU_SOME_AVG10_MAX")?
                .trim()
                .parse()
                .map_err(|_| "SPIRA_GATE_CPU_SOME_AVG10_MAX must be a number".to_string())?,
            mem_available_min_mib: values
                .get("SPIRA_GATE_MEM_AVAILABLE_MIN_MIB")?
                .trim()
                .parse()
                .map_err(|_| "SPIRA_GATE_MEM_AVAILABLE_MIN_MIB must be a whole number".to_string())?,
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let config = input.config;
        // One slot per job held, and a spare to claim into; the pool's width is headroom's to set.
        let mut carry = input.carried.clone();
        let keep = carry
            .slots
            .iter()
            .rposition(|s| s.job.is_some())
            .map_or(0, |i| i + 1);
        carry.slots.resize(keep + 1, Slot::default());
        let probe = || {
            Effect::Probe(Request {
                name: OBSERVE.to_string(),
                key: OBSERVE.to_string(),
                input: json(&carry),
                deadline_ms: OBSERVE_DEADLINE_MS,
            })
        };
        let now = input.now_ms;
        let mut next = carry.clone();
        let mut effects = vec![];
        let mut wakes = vec![];
        match input.event {
            Event::Woke => {
                next.owed.extend(sent_back(input.delivered));
                effects.push(probe());
                effects.extend(
                    next.owed
                        .iter()
                        .map(|bead| act(WITHDRAW, bead.clone(), bead.clone())),
                );
            }
            Event::Heard { tag, body } if tag == UNIT_RAN && own_leg_ran(body) => {
                effects.push(probe())
            }
            Event::Heard { .. } => {}
            Event::Answered { asked, outcome } => {
                match (asked.name.as_str(), outcome) {
                    (WITHDRAW, Outcome::Succeeded(_)) => {
                        next.owed.remove(&asked.input);
                    }
                    (WITHDRAW, _) => {}
                    (OBSERVE, Outcome::Succeeded(body)) => {
                        if let Ok(snap) = serde_json::from_str::<Snapshot>(body) {
                            let (n, acts) = pass(config, &carry, &snap, now);
                            next = n;
                            effects = acts;
                            if effects
                                .iter()
                                .any(|e| matches!(e, Effect::Request(r) if r.name == CANCEL))
                            {
                                wakes.push(now + CADENCE_MS);
                            }
                            if effects
                                .iter()
                                .any(|e| matches!(e, Effect::Request(r) if r.name == CLAIM))
                                && snap.inbox.len() > 1
                            {
                                wakes.push(now + CADENCE_MS);
                            }
                            wakes.extend(
                                next.slots
                                    .iter()
                                    .filter_map(|s| s.stall.map(|st| st.since_ms + STUCK_MS + 1)),
                            );
                        }
                    }
                    (OBSERVE, _) | (_, Outcome::Shadowed) => {}
                    (_, Outcome::TimedOut { lost_at_restart: true }) => {}
                    (name, outcome) => {
                        let (ok, body) = match outcome {
                            Outcome::Succeeded(b) => (true, b.as_str()),
                            Outcome::Failed(b) => (false, b.as_str()),
                            _ => (false, ""),
                        };
                        let (n, acts) = answered(config, &carry, name, &asked.input, ok, body);
                        next = n;
                        effects = acts;
                        if name == COMPLETE && ok {
                            wakes.push(now);
                        }
                    }
                }
            }
        }
        Decision {
            carry: if next == carry { input.carried.clone() } else { next },
            effects,
            next_wake_ms: wakes.into_iter().min(),
        }
    }
}

#[cfg(test)]
mod tests;
