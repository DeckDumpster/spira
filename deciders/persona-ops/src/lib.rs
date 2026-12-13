//! What `persona.ops` decides: when the Ops persona's session is wanted, started, stopped at its
//! deadline and recorded. Everything outside the scheduler is a request: the observe, the
//! install, the brief, the ledger and the cleanup run in `worker-host`, the session is a unit the
//! unit manager starts and stops.

use std::path::PathBuf;

use conditions::{resend, Standing, Watching};
use decider::{
    Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Root, Values, Watch,
};
use serde::{Deserialize, Serialize};
use unit_model::{
    EventKind, Exit, UnitFacts, UnitHandle, UnitRan, UnitState, UNIT_FACTS, UNIT_RAN, UNIT_STOP,
};

pub const NAME: &str = "persona.ops";

pub const OBSERVE: &str = "persona.ops.observe";
pub const INTAKE_INSTALL: &str = "persona.ops.intake_install";
pub const BRIEF: &str = "persona.ops.brief";
pub const LEDGER: &str = "persona.ops.ledger";
pub const CLEANUP: &str = "persona.ops.cleanup";
pub const UNIT_START: &str = "unit.start";

/// The tag of a message on a topic the decider declared.
pub const TOPIC_CHANGED: &str = "topic.changed";
pub const OPS_TOPIC: &str = "persona/ops/pass";

/// What a brief answers when a core statute it names is missing: the pass ends without a red.
pub const STATUTE_MISSING: &str = "core statute(s) declared but not found";

/// Cadences of harness-reds with one failing line before it is held on the topic.
pub const RED_ASK_AT: u32 = 3;

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_PERSONA_OPS_SECS";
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

pub const OBSERVE_DEADLINE_MS: u64 = 10_000;
pub const PREPARE_DEADLINE_MS: u64 = 60_000;
pub const BRIEF_DEADLINE_MS: u64 = 30_000;
/// How long a session runs before it is stopped.
pub const RUN_DEADLINE_MS: u64 = 2_000_000;
pub const STOP_DEADLINE_MS: u64 = 30_000;
pub const HOST_DEADLINE_MS: u64 = 5_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Pause {
    Open,
    Paused { left_s: u64 },
    Unknown,
}

/// What `persona.ops.observe` answers.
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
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
#[serde(default)]
pub struct Carry {
    pub state: Phase,
    pub run_id: Option<String>,
    pub name: Option<String>,
    pub started_at: Option<u64>,
    /// Consecutive harness-reds whose failing line is `red_why`.
    pub red: u32,
    pub red_why: Option<String>,
    /// When the first red of the run with this line came.
    pub red_since: Option<u64>,
    /// The head of the snapshot this run is for.
    pub head: Option<String>,
    /// The head of the last snapshot whose session started.
    pub swept_head: Option<String>,
    pub watch: Watching,
    /// The prompt of the sweep last said wanted.
    pub wanted: Option<String>,
    /// The prompt of the run in flight.
    pub sweeping: Option<String>,
    /// Set while `unit.start` went unanswered and `unit.facts` is asked: whether a restart lost it.
    pub start_lost: Option<bool>,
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

/// What `persona.ops.brief` answers, as far as the decision reads it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Brief {
    pub name: String,
    pub sys_file: PathBuf,
    pub argv: Vec<String>,
    #[serde(default)]
    pub env: Vec<(String, String)>,
}

/// What `unit.start` is handed: the session, under the key of its run.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitSpec {
    pub task: String,
    pub key: String,
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: Option<PathBuf>,
}

/// What a request's input carries to the worker: the config pinned at start, and the act.
pub fn pinned(config: &Config, act: serde_json::Value) -> String {
    serde_json::json!({ "cfg": config.pinned, "act": act }).to_string()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub interval_ms: u64,
    pub pinned: std::collections::BTreeMap<String, String>,
}

/// What a `persona/ops/pass` message leaves wanted; `None` for one that says nothing about it.
#[derive(Deserialize)]
struct Said {
    topic: String,
    payload: String,
}

/// The shape a pass message must have, every field required, though only the prompt is read.
#[derive(Deserialize)]
#[allow(dead_code)]
#[serde(tag = "state", rename_all = "lowercase")]
enum Pass {
    Finished { at: u64, session: String },
    Wanted { at: u64, prompt: String },
    Nominal { at: u64 },
}

fn heard_sweep(body: &str) -> Option<Option<String>> {
    let said: Said = serde_json::from_str(body)
        .ok()
        .filter(|s: &Said| s.topic == OPS_TOPIC)?;
    match serde_json::from_str(&said.payload).ok()? {
        Pass::Wanted { prompt, .. } => Some(Some(prompt)),
        Pass::Nominal { .. } => Some(None),
        Pass::Finished { .. } => None,
    }
}

/// What the machine is handed once an event is read: its wake, the observe answer, a request's
/// outcome by name, its unit's end or its deadline.
enum Sig {
    Tick,
    Observed(Snapshot),
    Done {
        effect: String,
        result: Result<String, String>,
    },
    UnitRan(UnitRan),
    Deadline,
    /// `unit.start` ended with no answer, so whether the session runs is unknown.
    StartUnanswered {
        lost_at_restart: bool,
    },
}

fn ours(effect: &str) -> bool {
    effect.starts_with("persona.ops.") || [UNIT_START, UNIT_STOP, UNIT_FACTS].contains(&effect)
}

/// The failing line of a request that ended with no answer.
fn unanswered(name: &str, lost_at_restart: bool) -> String {
    let how = if lost_at_restart {
        "was lost at a restart"
    } else {
        "timed out"
    };
    format!("{name} {how}")
}

fn run_of(carry: &Carry) -> &str {
    carry.run_id.as_deref().unwrap_or_default()
}

fn request(name: &str, key: String, input: String, deadline_ms: u64) -> Request {
    Request {
        name: name.into(),
        key,
        input,
        deadline_ms,
    }
}

fn ledger(carry: &Carry, config: &Config, what: &str, detail: &str, rc: Option<i32>) -> Request {
    ledger_line(
        carry,
        config,
        LedgerLine {
            what: what.into(),
            detail: detail.into(),
            rc,
            run_id: carry.run_id.clone(),
            why: None,
            error: None,
        },
    )
}

fn ledger_line(carry: &Carry, config: &Config, line: LedgerLine) -> Request {
    request(
        LEDGER,
        format!("ops/{}/{}", run_of(carry), line.what),
        pinned(config, serde_json::to_value(&line).unwrap_or_default()),
        HOST_DEADLINE_MS,
    )
}

fn cleanup(carry: &Carry, config: &Config) -> Request {
    request(
        CLEANUP,
        format!("ops/{}/cleanup", run_of(carry)),
        pinned(
            config,
            serde_json::to_value(&carry.run_id).unwrap_or_default(),
        ),
        HOST_DEADLINE_MS,
    )
}

/// The carry of an attempt that ended without a session: the red count outlives it.
fn fresh(carry: &Carry, state: Phase) -> Carry {
    Carry {
        state,
        red: carry.red,
        red_why: carry.red_why.clone(),
        red_since: carry.red_since,
        swept_head: carry.swept_head.clone(),
        wanted: carry.wanted.clone(),
        ..Carry::default()
    }
}

fn with(carry: &Carry, state: Phase) -> Carry {
    Carry {
        state,
        ..carry.clone()
    }
}

/// A sweep that failed before its session started: the ledger line carrying why, and the brief
/// files' removal.
fn harness_red(carry: &Carry, config: &Config, state: Phase, error: &str) -> (Carry, Vec<Request>) {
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
    let line = ledger_line(
        carry,
        config,
        LedgerLine {
            what: "done".into(),
            detail: "harness-red".into(),
            rc: Some(1),
            run_id: carry.run_id.clone(),
            why: Some(why.clone()),
            error: Some(error.to_string()),
        },
    );
    (
        Carry {
            state,
            red,
            red_why: Some(why),
            ..carry.clone()
        },
        vec![line, cleanup(carry, config)],
    )
}

/// What the topic holds: the reds, once the first came `RED_ASK_AT - 1` cadences ago.
fn standing(watch: &Watching, next: &Carry, now: u64, interval_ms: u64) -> Vec<Standing> {
    let long_enough = next
        .red_since
        .is_some_and(|since| now.saturating_sub(since) >= u64::from(RED_ASK_AT - 1) * interval_ms);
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

/// The rc a finished session is recorded with: a stopped session 124, otherwise its exit.
fn rc_of(ran: &UnitRan, stopped: bool) -> i32 {
    if stopped {
        return 124;
    }
    rc(ran.exit)
}

fn rc(exit: Exit) -> i32 {
    match exit {
        Exit::Code(c) => c,
        Exit::Signal(s) => 128 + s,
        Exit::Unknown => 1,
    }
}

fn observed(carry: &Carry, config: &Config, snap: &Snapshot, now: u64) -> (Carry, Vec<Request>) {
    if snap.halted
        || !snap.rune_present
        || snap.prompt_head.trim().is_empty()
        || carry.swept_head.as_deref() == Some(snap.prompt_head.trim())
    {
        return (fresh(carry, Phase::Idle), vec![]);
    }
    if snap.live >= snap.max || snap.draining || snap.pause != Pause::Open {
        let why = if snap.live >= snap.max {
            "capacity"
        } else if snap.draining {
            "draining"
        } else {
            "paused"
        };
        return (
            fresh(carry, Phase::Idle),
            vec![ledger(carry, config, "awake", why, None)],
        );
    }
    let run_id = carry.run_id.clone().unwrap_or_else(|| format!("r{now}"));
    let next = Carry {
        head: Some(snap.prompt_head.trim().to_string()),
        sweeping: Some(snap.prompt.clone()),
        run_id: Some(run_id.clone()),
        ..with(carry, Phase::Preparing)
    };
    let install = request(
        INTAKE_INSTALL,
        format!("ops/{run_id}/intake"),
        pinned(config, serde_json::Value::String(String::new())),
        PREPARE_DEADLINE_MS,
    );
    (next, vec![install])
}

fn briefed(carry: &Carry, config: &Config, body: &str) -> Option<(Carry, Vec<Request>)> {
    let b = serde_json::from_str::<Brief>(body).ok()?;
    if b.argv.is_empty() {
        return Some(harness_red(
            carry,
            config,
            Phase::Recording,
            "the brief returned no argv",
        ));
    }
    let unit = UnitSpec {
        task: NAME.into(),
        key: carry.run_id.clone()?,
        argv: b.argv,
        env: b.env,
        cwd: b.sys_file.parent().map(std::path::Path::to_path_buf),
    };
    let start = request(
        UNIT_START,
        format!("ops/{}", run_of(carry)),
        serde_json::to_string(&unit).unwrap_or_default(),
        RUN_DEADLINE_MS,
    );
    let next = Carry {
        name: Some(b.name),
        ..with(carry, Phase::Starting)
    };
    Some((next, vec![start]))
}

fn unbriefed(carry: &Carry, config: &Config, error: &str) -> (Carry, Vec<Request>) {
    if error.contains(STATUTE_MISSING) {
        return (
            fresh(carry, Phase::Idle),
            vec![ledger(carry, config, "awake", "statute-core-missing", None)],
        );
    }
    harness_red(carry, config, Phase::Recording, error)
}

fn installed(carry: &Carry, config: &Config) -> (Carry, Vec<Request>) {
    let ask = BriefAsk {
        prompt: carry.sweeping.clone().unwrap_or_default(),
        run_id: carry.run_id.clone().unwrap_or_default(),
    };
    let brief = request(
        BRIEF,
        format!("ops/{}/brief", run_of(carry)),
        pinned(config, serde_json::to_value(&ask).unwrap_or_default()),
        BRIEF_DEADLINE_MS,
    );
    (with(carry, Phase::Briefing), vec![brief])
}

fn started(carry: &Carry, config: &Config, now: u64) -> (Carry, Vec<Request>) {
    let next = Carry {
        red: 0,
        red_why: None,
        swept_head: carry.head.clone(),
        started_at: Some(now),
        ..with(carry, Phase::Running)
    };
    (next, vec![ledger(carry, config, "awake", "sweep", None)])
}

/// What the end of the request `effect` does in the carried phase.
fn finished(
    carry: &Carry,
    config: &Config,
    effect: &str,
    result: Result<&str, &str>,
    now: u64,
) -> Option<(Carry, Vec<Request>)> {
    let s = carry.state;
    match (effect, s, result) {
        (LEDGER | UNIT_STOP, _, _) => Some((carry.clone(), vec![])),
        (INTAKE_INSTALL, Phase::Preparing, _) => Some(installed(carry, config)),
        (INTAKE_INSTALL, _, _) => Some((carry.clone(), vec![])),
        (BRIEF, Phase::Briefing, Ok(body)) => briefed(carry, config, body),
        (BRIEF, Phase::Briefing, Err(error)) => Some(unbriefed(carry, config, error)),
        (UNIT_START, Phase::Starting, Ok(_)) => Some(started(carry, config, now)),
        (UNIT_START, Phase::Starting, Err(error)) => {
            Some(harness_red(carry, config, Phase::Recording, error))
        }
        (CLEANUP, Phase::Recording, _) => Some((fresh(carry, Phase::Idle), vec![])),
        (UNIT_FACTS, Phase::Starting, _) => settled(carry, config, result.ok(), now),
        _ => None,
    }
}

/// The unit of the carried run, as a request's input.
fn unit_of(carry: &Carry) -> Option<String> {
    let handle = UnitHandle::of(NAME, carry.run_id.as_deref()?).ok()?;
    serde_json::to_string(&handle).ok()
}

fn stop(carry: &Carry) -> Option<Request> {
    Some(request(
        UNIT_STOP,
        format!("ops/{}/stop", run_of(carry)),
        unit_of(carry)?,
        STOP_DEADLINE_MS,
    ))
}

/// Asks what the unit of a `unit.start` that never answered is doing. A second start could run two
/// sessions; a probe would be forgotten by a restart, and the phase with it.
fn ask_facts(carry: &Carry, lost_at_restart: bool) -> Option<(Carry, Vec<Request>)> {
    let facts = request(
        UNIT_FACTS,
        format!("ops/{}/facts", run_of(carry)),
        unit_of(carry)?,
        HOST_DEADLINE_MS,
    );
    let next = Carry {
        start_lost: Some(lost_at_restart),
        ..carry.clone()
    };
    Some((next, vec![facts]))
}

/// The session's end: recorded and cleaned up once.
fn ran(carry: &Carry, config: &Config, rc: i32) -> (Carry, Vec<Request>) {
    let acts = vec![
        ledger(carry, config, "done", "sweep", Some(rc)),
        cleanup(carry, config),
    ];
    (with(carry, Phase::Recording), acts)
}

/// A session that started and ended with its `unit.start` still unanswered.
fn ended_unanswered(carry: &Carry, config: &Config, exit: Exit, now: u64) -> (Carry, Vec<Request>) {
    let carry = Carry {
        start_lost: None,
        ..carry.clone()
    };
    let (session, _) = started(&carry, config, now);
    ran(&session, config, rc(exit))
}

/// What the `unit.facts` answer says became of the start; `None` is an answer that never came.
fn settled(
    carry: &Carry,
    config: &Config,
    body: Option<&str>,
    now: u64,
) -> Option<(Carry, Vec<Request>)> {
    let lost = carry.start_lost?;
    let carry = Carry {
        start_lost: None,
        ..carry.clone()
    };
    let Some(facts) = body.and_then(|b| serde_json::from_str::<UnitFacts>(b).ok()) else {
        let stop = stop(&carry)?;
        let (next, mut acts) = harness_red(
            &carry,
            config,
            Phase::Recording,
            "unit.start's outcome could not be read",
        );
        acts.insert(0, stop);
        return Some((next, acts));
    };
    Some(match facts.state {
        UnitState::Activating | UnitState::Active | UnitState::Deactivating => {
            started(&carry, config, now)
        }
        UnitState::Inactive | UnitState::Failed => {
            ended_unanswered(&carry, config, facts.exit.unwrap_or(Exit::Unknown), now)
        }
        UnitState::Absent => harness_red(
            &carry,
            config,
            Phase::Recording,
            &format!("{} and no unit runs", unanswered(UNIT_START, lost)),
        ),
    })
}

/// The next carry and the requests it asks for, or `None` where the state expects no such input.
fn step(carry: &Carry, config: &Config, sig: &Sig, now: u64) -> Option<(Carry, Vec<Request>)> {
    let s = carry.state;
    match sig {
        Sig::Tick if s == Phase::Idle => Some((carry.clone(), vec![])),
        Sig::Observed(snap) if s == Phase::Observing => Some(observed(carry, config, snap, now)),
        Sig::Done { effect, result } => finished(
            carry,
            config,
            effect,
            result.as_deref().map_err(String::as_str),
            now,
        ),
        Sig::UnitRan(end) if matches!(s, Phase::Running | Phase::Stopping) => {
            Some(ran(carry, config, rc_of(end, s == Phase::Stopping)))
        }
        // The end can beat the start's answer, and an ended unit then reads as absent.
        Sig::UnitRan(end) if s == Phase::Starting => {
            (end.key_for(NAME).as_deref() == carry.run_id.as_deref())
                .then(|| ended_unanswered(carry, config, end.exit, now))
        }
        Sig::Deadline if s == Phase::Running => {
            stop(carry).map(|stop| (with(carry, Phase::Stopping), vec![stop]))
        }
        Sig::StartUnanswered { lost_at_restart } if s == Phase::Starting => {
            ask_facts(carry, *lost_at_restart)
        }
        _ => None,
    }
}

/// When the pass that just ended wants another: the pause's end after a refusal for it, a turn's gap
/// after a failed attempt, and at once after a session ended, whose count of live sessions moved.
fn due(
    before: Phase,
    carry: &Carry,
    next: &Carry,
    sig: &Sig,
    now: u64,
    interval_ms: u64,
) -> Option<u64> {
    match (before, next.state, sig) {
        (Phase::Observing, Phase::Idle, Sig::Observed(snap))
            if snap.live < snap.max
                && !snap.draining
                && !snap.halted
                && snap.rune_present
                && !snap.prompt_head.trim().is_empty()
                && carry.swept_head.as_deref() != Some(snap.prompt_head.trim()) =>
        {
            match snap.pause {
                Pause::Paused { left_s } => Some(now + left_s * 1000),
                Pause::Unknown | Pause::Open => None,
            }
        }
        (Phase::Recording, Phase::Idle, _) => (next.red < RED_ASK_AT)
            .then(|| now + if next.red > 0 { interval_ms } else { 0 }),
        _ => None,
    }
}

type In<'a> = Input<'a, Carry, Config>;

fn unchanged(input: &In) -> Decision<Carry> {
    Decision {
        effects: vec![],
        carry: input.carried.clone(),
        next_wake_ms: None,
    }
}

fn deadline_of(carry: &Carry, now: u64) -> u64 {
    carry.started_at.unwrap_or(now) + RUN_DEADLINE_MS
}

/// The decision for `sig` in the carried state: what the machine asks for, the conditions it
/// holds, and when it next wakes. `None` where the state expects no such input.
fn turn(input: &In, sig: &Sig) -> Option<Decision<Carry>> {
    let (config, now) = (input.config, input.now_ms);
    let carried = input.carried;
    let before = match (sig, carried.state) {
        (Sig::Observed(_), Phase::Idle) => Phase::Observing,
        (_, s) => s,
    };
    let carry = with(carried, before);
    let (mut next, acts) = step(&carry, config, sig, now)?;
    let mut effects: Vec<Effect> = vec![];
    if matches!(sig, Sig::Tick) {
        let asked = conditions::asked_with(
            serde_json::json!({ "cfg": config.pinned, "sweep": carry.wanted }),
            NAME,
            &carry.watch.published,
        );
        effects.extend(
            acts.into_iter()
                .map(Effect::Request)
                .chain([Effect::Probe(request(
                    OBSERVE,
                    String::new(),
                    asked,
                    OBSERVE_DEADLINE_MS,
                ))]),
        );
        return Some(Decision {
            effects,
            carry: carried.clone(),
            next_wake_ms: None,
        });
    }
    next.watch = carry.watch.clone();
    next.red_since = if next.red == 0 {
        None
    } else if next.red_why != carry.red_why {
        Some(now)
    } else {
        next.red_since.or(Some(now))
    };
    let held = if (next.red, &next.red_why) == (carry.red, &carry.red_why) {
        carry.watch.held.clone()
    } else {
        standing(&carry.watch, &next, now, config.interval_ms)
    };
    let published = next.watch.pass(NAME, held, now);
    effects.extend(acts.into_iter().map(Effect::Request));
    effects.extend(published.map(Effect::Publish));
    let wake = due(before, &carry, &next, sig, now, config.interval_ms).or_else(|| {
        (before != Phase::Running && next.state == Phase::Running).then(|| deadline_of(&next, now))
    });
    Some(Decision {
        effects,
        carry: next,
        next_wake_ms: wake,
    })
}

fn heard_topic(input: &In, body: &str) -> Decision<Carry> {
    let Some(wanted) = heard_sweep(body) else {
        return unchanged(input);
    };
    Decision {
        effects: vec![],
        carry: Carry {
            wanted,
            ..input.carried.clone()
        },
        next_wake_ms: None,
    }
}

fn woke(input: &In) -> Decision<Carry> {
    let carried = input.carried;
    if carried.state != Phase::Running {
        return turn(input, &Sig::Tick).unwrap_or_else(|| unchanged(input));
    }
    let at = deadline_of(carried, input.now_ms);
    if input.now_ms >= at {
        return turn(input, &Sig::Deadline).unwrap_or_else(|| unchanged(input));
    }
    Decision {
        next_wake_ms: Some(at),
        ..unchanged(input)
    }
}

fn answered(input: &In, asked: &Asked, outcome: &Outcome) -> Decision<Carry> {
    let sig = match (asked.name.as_str(), outcome) {
        (OBSERVE, Outcome::Succeeded(body)) => serde_json::from_str(body).ok().map(Sig::Observed),
        (
            decider::PUBLISH,
            Outcome::TimedOut {
                lost_at_restart: true,
            },
        ) => {
            return Decision {
                effects: serde_json::from_str(&asked.input)
                    .ok()
                    .and_then(|lost| resend(&lost, &input.carried.watch.published))
                    .map(Effect::Publish)
                    .into_iter()
                    .collect(),
                ..unchanged(input)
            };
        }
        (name, Outcome::Succeeded(body)) if name != OBSERVE && ours(name) => Some(Sig::Done {
            effect: name.into(),
            result: Ok(body.clone()),
        }),
        (name, Outcome::Failed(error)) if name != OBSERVE && ours(name) => Some(Sig::Done {
            effect: name.into(),
            result: Err(error.clone()),
        }),
        (UNIT_START, Outcome::TimedOut { lost_at_restart }) => Some(Sig::StartUnanswered {
            lost_at_restart: *lost_at_restart,
        }),
        (name, Outcome::TimedOut { lost_at_restart }) if name != OBSERVE && ours(name) => {
            Some(Sig::Done {
                effect: name.into(),
                result: Err(unanswered(name, *lost_at_restart)),
            })
        }
        _ => None,
    };
    sig.and_then(|sig| turn(input, &sig))
        .unwrap_or_else(|| unchanged(input))
}

#[derive(Default)]
pub struct Decide;

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const ROWS: &'static [decider::Row] = &[
        decider::Row::Field("state"),
        decider::Row::Field("run_id"),
        decider::Row::Field("name"),
        decider::Row::Field("started_at"),
        decider::Row::Field("red"),
        decider::Row::Field("red_why"),
        decider::Row::Field("red_since"),
        decider::Row::Field("head"),
        decider::Row::Field("swept_head"),
        decider::Row::Field("watch"),
        decider::Row::Field("wanted"),
        decider::Row::Field("sweeping"),
        decider::Row::Field("start_lost"),
    ];
    const WATCHES: &'static [Watch] = &[Watch::File(Root::Home, "runes/ops.rune")];
    const TOPICS: &'static [&'static str] = &["world/state", "stop/#", OPS_TOPIC];
    const HEARS: &'static [&'static str] = &[UNIT_RAN, TOPIC_CHANGED];

    fn min_gap_ms(config: &Config) -> u64 {
        config.interval_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let mut pinned = std::collections::BTreeMap::new();
        for key in KEYS {
            pinned.insert(key.to_string(), values.get(key)?.to_string());
        }
        Ok(Config {
            interval_ms: values.positive::<u64>(CADENCE_KEY)? * 1000,
            pinned,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        match input.event {
            Event::Woke => woke(input),
            Event::Answered { asked, outcome } => answered(input, asked, outcome),
            Event::Heard { tag, body } if tag == TOPIC_CHANGED => heard_topic(input, body),
            Event::Heard { tag, body } if tag == UNIT_RAN => {
                let ran = UnitRan::from_event_kind(&EventKind::new(UNIT_RAN, body))
                    .filter(|r| r.key_for(NAME).is_some());
                ran.and_then(|ran| turn(input, &Sig::UnitRan(ran)))
                    .unwrap_or_else(|| unchanged(input))
            }
            Event::Heard { .. } => unchanged(input),
        }
    }
}

#[cfg(test)]
mod tests;
