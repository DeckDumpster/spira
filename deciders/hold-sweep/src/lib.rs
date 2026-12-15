//! HOLD SWEEP: every held bead is visited and moved one step for its kind. A woken turn asks the
//! row's observe for what lies in files: whether the world is halted, the diagnosis cases and
//! their answers, the mailboxes, and the state an earlier release kept in a file. The turns after
//! it are given the holds of each kind and the open asks, then one bead's history and row each,
//! and judge each hold once all are read. Each step a hold calls for is asked for and its answer
//! heard before the next, so a step that fails stops the act it belongs to and nothing after it.

mod acts;
pub mod delivered;
mod history;
mod rule;

use std::collections::{BTreeMap, BTreeSet};

use decider::{
    Arg, Ask, Decider, Decision, Effect, Event, Input, Outcome, Request, Root, Values, Watch,
};
use serde::{Deserialize, Serialize};

use delivered::{Delivery, Known, Looked};

pub use acts::{case_of, stem, CaseCall, CaseOp, CaseRef, Diag, Mail, Start, Step, ACTOR};
pub use history::{bead_ids, ends_terminal, exits_from_history, live_hold_from_history, open_asks};
pub use rule::{
    decide, key_of, match_due, next_act_at, Action, Answer, AskMail, Breaker, Exit, Hold, Kind, NoVerdict,
    Subject, VerdictKind,
};

pub const NAME: &str = "hold-sweep";
pub const STREAM: &str = "watch.hold_sweep";
pub const TICK: &str = "hold-sweep.tick";
pub const STATE: &str = "hold-sweep.state";
pub const OBSERVE: &str = "hold-sweep.observe";
pub const RECORD: &str = "hold-sweep.record";
pub const START: &str = "hold-sweep.start";
pub const CASE: &str = "hold-sweep.case";
pub const MAIL: &str = "reconciler.mail";

pub const SHADOW_KEY: &str = "SPIRA_RECONCILER_SHADOW_KINDS";
pub const CLAIMS_KEY: &str = "SPIRA_NO_PROGRESS_BREAKER_CLAIMS";
pub const WINDOW_KEY: &str = "SPIRA_NO_PROGRESS_BREAKER_WINDOW_MINUTES";
pub const DEADLINE_KEY: &str = "SPIRA_HOLD_DIAGNOSIS_DEADLINE_SECS";
pub const FALLBACK_KEY: &str = "SPIRA_HOLD_DIAGNOSIS_FALLBACK";
pub const HOME_REPO_KEY: &str = "SPIRA_HOME_REPO";
pub const MATCH_DEADLINE_KEY: &str = "SPIRA_ISSUE_MATCH_DEADLINE_SECS";
/// The diagnosis cases' directory under the run directory, and every `spira/` branch of any repository.
pub const DIAGNOSIS_DIR: &str = "hold-diagnosis";
pub const SPIRA_BRANCH_TOPICS: &str = "ref/+/refs/heads/spira/#";

const ASKS: &str = "asks";
const HISTORY: &str = "history";
const ROW: &str = "row";
const ISSUE: &str = "issue";
/// Stands for no bead in the reads of a history and a row while no sweep is reading one.
const NO_BEAD: &str = "none";
const SHADOW_KIND: &str = "holds";
const LOOK_DEADLINE_MS: u64 = 10_000;
const MAIL_DEADLINE_MS: u64 = 10_000;
const STEP_DEADLINE_MS: u64 = 30_000;
const HOLD_FACTS: [(Kind, &str); 5] = [
    (Kind::Wait, "holds-wait"),
    (Kind::Ask, "holds-ask"),
    (Kind::Poison, "holds-poison"),
    (Kind::Operator, "holds-operator"),
    (Kind::Match, "holds-issue-match"),
];

/// What the sweep decides by: the kill switch, the breaker, and how long a diagnosing session has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// The `holds` kind is shadowed: each step is recorded and none is taken.
    pub shadow: bool,
    pub breaker: Result<Breaker, String>,
    pub deadline_secs: u64,
    /// Whether today's message may stand in for a verdict that did not come.
    pub fallback: bool,
    /// Where a harness defect is filed.
    pub home_repo: String,
    /// How long a submitted tip waits for its issue-match verdict before that is reported.
    pub match_deadline_secs: u64,
}

/// The remedy events and log lines of a sweep, as the record effect writes them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventRow {
    pub event: String,
    pub key: String,
    pub action: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub at: u64,
    pub events: Vec<EventRow>,
    pub log: Vec<String>,
}

/// What the observe read of files and of the host.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observed {
    pub halted: bool,
    /// What an earlier release kept in a file, adopted once.
    pub seed: Option<Sweep>,
    /// The mailboxes that exist.
    pub mailboxes: Vec<String>,
    /// The diagnosis cases there are, by [`stem`].
    pub cases: BTreeMap<String, CaseView>,
    /// The Concierge's mail about the beads held on an ask. Required: an answer without it is
    /// not one that read no questions.
    pub concierge: Looked,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseView {
    pub case: Result<CaseState, String>,
    /// `Ok(None)` while no answer exists; `Err` for one that cannot be read.
    pub answer: Result<Option<Answer>, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseState {
    /// The bead that calls the diagnosing session.
    pub session: String,
    pub deadline: u64,
    /// The steps of the verdict's act already taken.
    pub done: Vec<String>,
}

/// What the sweep remembers between passes: when it last ran, when it last acted on each hold, and
/// the time it last knew it would next have to act.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sweep {
    pub last_pass: u64,
    pub acted: BTreeMap<String, u64>,
    pub next_due: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Fate {
    Done,
    /// The kill switch held the action back.
    Shadowed,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Taken {
    pub key: String,
    pub desc: String,
    pub outcome: Fate,
}

/// What a sweep did, or why it could not.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub breaker_unconfigured: Option<String>,
    pub cannot_tell: Option<String>,
    pub visited: usize,
    pub skipped: Vec<String>,
    pub taken: Vec<Taken>,
    /// The key and session of each diagnosing session the pass started.
    pub started: Vec<(String, String)>,
    /// The key and why, for each use of the earlier message in place of a verdict.
    pub fallbacks: Vec<(String, NoVerdict)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    pub hold: Hold,
    /// The no-progress exits of the bead, for a wait.
    pub exits: Vec<Exit>,
    pub diag: Option<Diag>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    /// Waiting for the observe.
    Looking,
    /// Reading each held bead's history and row, one a turn.
    Reading,
    /// Judging the holds, one act in flight at a time.
    Judging,
}

/// What one hold's judgement is waiting on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Job {
    /// The diagnosing session is being started.
    Start { candidate: Action, deadline: u64 },
    /// `at` is the step in flight and `ahead` the steps after it.
    Act {
        action: Action,
        fallback: Option<NoVerdict>,
        case: Option<CaseRef>,
        at: Box<Step>,
        ahead: Vec<Step>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pass {
    pub started_ms: u64,
    pub now_secs: u64,
    pub phase: Phase,
    /// The beads each kind of hold is listed for, in the order they are judged.
    pub listed: Vec<(Kind, String)>,
    pub pending: Vec<String>,
    pub asks: Known,
    pub observed: Observed,
    pub built: BTreeMap<String, Built>,
    pub held: Vec<Held>,
    pub idx: usize,
    pub seq: u64,
    pub job: Option<Job>,
    pub report: Report,
    /// The epoch seconds the sweep asked to be woken at.
    pub armed: Vec<u64>,
}

/// What one bead's history made of its holds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Built {
    pub terminal: bool,
    pub holds: BTreeMap<Kind, Hold>,
    pub exits: Vec<Exit>,
    pub diag: Option<Diag>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub sweep: Sweep,
    pub seeded: bool,
    /// The bead whose history and row the next turn is given, or [`NO_BEAD`].
    pub cursor: String,
    pub pass: Option<Pass>,
}

impl Default for Carry {
    fn default() -> Self {
        Carry {
            sweep: Sweep::default(),
            seeded: false,
            cursor: NO_BEAD.to_string(),
            pass: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        let mut asks: Vec<Ask> = HOLD_FACTS
            .iter()
            .map(|(kind, fact)| {
                Ask::read(
                    fact,
                    ["list", "--hold", kind.as_str(), "--live"]
                        .map(Arg::text)
                        .to_vec(),
                )
            })
            .collect();
        asks.push(Ask::read(
            ASKS,
            ["list-asks", "--state", "OPEN"].map(Arg::text).to_vec(),
        ));
        asks.push(Ask::read(
            HISTORY,
            vec![
                Arg::text("history"),
                Arg::carried("/cursor", NO_BEAD), // not a path: a JSON pointer into the carry
                Arg::text("--machine"),
                Arg::text("bead"),
            ],
        ));
        asks.push(Ask::read(
            ROW,
            vec![
                Arg::text("list"),
                Arg::text("--ids"),
                Arg::carried("/cursor", NO_BEAD), // not a path: a JSON pointer into the carry
            ],
        ));
        asks.push(Ask::read(
            ISSUE,
            vec![
                Arg::text("content"),
                Arg::text("list"),
                Arg::text("--all"),
                Arg::text("--limit"),
                Arg::text("0"),
                Arg::text("--id"),
                Arg::carried("/cursor", NO_BEAD), // not a path: a JSON pointer into the carry
                Arg::text("--json"),
            ],
        ));
        Decide { asks }
    }
}

fn json<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

fn request(name: &str, key: String, input: String, deadline_ms: u64) -> Effect {
    Effect::Request(Request {
        name: name.to_string(),
        key,
        input,
        deadline_ms,
    })
}

fn unchanged(carried: &Carry) -> Decision<Carry> {
    Decision {
        effects: vec![],
        carry: carried.clone(),
        next_wake_ms: None,
    }
}

/// The log lines and remedy events one sweep's report amounts to.
pub fn record(report: &Report) -> (Vec<String>, Vec<EventRow>) {
    let (mut log, mut events) = (Vec::new(), Vec::new());
    let mut event = |event: &str, key: &str, action: &str| {
        events.push(EventRow {
            event: event.into(),
            key: key.into(),
            action: action.into(),
        })
    };
    if let Some(e) = &report.breaker_unconfigured {
        log.push(format!(
            "reconciler: holds: no-progress breaker unconfigured, waits not lifted: {e}"
        ));
    }
    if let Some(e) = &report.cannot_tell {
        log.push(format!(
            "reconciler: holds: cannot tell, nothing acted on: {e}"
        ));
        return (log, events);
    }
    log.extend(
        report
            .skipped
            .iter()
            .map(|note| format!("reconciler: holds: skipped {note}")),
    );
    for (key, session) in &report.started {
        log.push(format!(
            "reconciler: {key} → diagnosing session started: {session}"
        ));
        event("diagnose", key, session);
    }
    for (key, no_verdict) in &report.fallbacks {
        let why = no_verdict.line();
        log.push(format!(
            "reconciler: {key} → hold diagnosis fell back to the earlier message: {why}"
        ));
        event("fallback", key, &why);
    }
    for t in &report.taken {
        let desc = &t.desc;
        match &t.outcome {
            Fate::Done => {
                log.push(format!("reconciler: {} → remedy: {desc}", t.key));
                event("remedy", &t.key, desc);
            }
            Fate::Shadowed => {
                log.push(format!(
                    "reconciler: {} → remedy held (shadow): {desc}",
                    t.key
                ));
                event("shadow", &t.key, desc);
            }
            Fate::Failed(e) => {
                log.push(format!("reconciler: {} → {desc} failed: {e}", t.key));
                if desc.starts_with("no-verdict-fault") {
                    event("fault", &t.key, e);
                }
            }
        }
    }
    if !report.taken.is_empty() {
        log.push(format!(
            "reconciler: holds: visited {}, acted {}",
            report.visited,
            report.taken.len()
        ));
    }
    (log, events)
}

/// Where a hold's diagnosis stands, from what the observe read of its case.
enum Diagnosis {
    /// There is no case: a session is to be started.
    Start,
    /// A session is live and its deadline has not passed; the instant it lapses.
    Pending(u64),
    Answered(Answer),
    Missing(NoVerdict),
}

fn diagnosis_of(view: Option<&CaseView>, now: u64, cfg: &Config) -> Diagnosis {
    let Some(view) = view else {
        return Diagnosis::Start;
    };
    let case = match &view.case {
        Ok(c) => c,
        Err(e) => {
            return Diagnosis::Missing(NoVerdict {
                reason: format!("the case could not be read: {e}"),
                session: None,
            })
        }
    };
    let session = Some(case.session.clone()).filter(|s| !s.is_empty());
    match &view.answer {
        Ok(Some(answer)) => Diagnosis::Answered(answer.clone()),
        Err(e) => Diagnosis::Missing(NoVerdict {
            reason: format!("the verdict could not be read: {e}"),
            session,
        }),
        Ok(None) if now > case.deadline => Diagnosis::Missing(NoVerdict {
            reason: format!(
                "no verdict by the deadline ({}s after the session was called)",
                cfg.deadline_secs
            ),
            session,
        }),
        Ok(None) => Diagnosis::Pending(case.deadline + 1),
    }
}

impl Pass {
    fn new(now_ms: u64, cfg: &Config) -> Pass {
        Pass {
            started_ms: now_ms,
            now_secs: now_ms / 1000,
            phase: Phase::Looking,
            listed: vec![],
            pending: vec![],
            asks: Known::default(),
            observed: Observed::default(),
            built: BTreeMap::new(),
            held: vec![],
            idx: 0,
            seq: 0,
            job: None,
            report: Report {
                breaker_unconfigured: cfg.breaker.as_ref().err().cloned(),
                ..Report::default()
            },
            armed: vec![],
        }
    }

    fn key(&mut self) -> String {
        self.seq += 1;
        format!("{NAME}:{}:{}", self.started_ms, self.seq)
    }

    /// The request that runs `step` for the case `case`.
    fn ask(&mut self, step: &Step, case: Option<&CaseRef>) -> Effect {
        let key = self.key();
        match step {
            Step::Mail(m) => request(MAIL, key, json(m), MAIL_DEADLINE_MS),
            Step::Store { argv, .. } => {
                let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
                Effect::Request(Request::store_call(&key, &argv, STEP_DEADLINE_MS))
            }
            Step::Mark(name) => request(
                CASE,
                key,
                json(&CaseCall {
                    case: case.cloned().unwrap_or_else(|| CaseRef {
                        bead: String::new(),
                        trigger: String::new(),
                        id: String::new(),
                    }),
                    op: CaseOp::Mark(name.clone()),
                }),
                LOOK_DEADLINE_MS,
            ),
            Step::Close => request(
                CASE,
                key,
                json(&CaseCall {
                    case: case.cloned().unwrap_or_else(|| CaseRef {
                        bead: String::new(),
                        trigger: String::new(),
                        id: String::new(),
                    }),
                    op: CaseOp::Close,
                }),
                LOOK_DEADLINE_MS,
            ),
        }
    }
}

impl Decide {
    /// The pass begins: the observe is asked for what lies in files.
    fn begin(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let mut carry = input.carried.clone();
        carry.pass = Some(Pass::new(input.now_ms, input.config));
        Decision {
            effects: vec![
                Effect::Probe(Request {
                    name: OBSERVE.into(),
                    key: OBSERVE.into(),
                    input: String::new(),
                    deadline_ms: LOOK_DEADLINE_MS,
                }),
                Effect::CarryUnjournaled,
            ],
            carry,
            next_wake_ms: None,
        }
    }

    fn woke(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        match input.carried.pass.as_ref().map(|p| &p.phase) {
            None => self.begin(input),
            Some(Phase::Reading) => self.read(input),
            Some(Phase::Looking | Phase::Judging) => unchanged(input.carried),
        }
    }

    /// The observe is heard: a halted world ends the pass; otherwise the holds listed are read.
    fn looked(&self, input: &Input<'_, Carry, Config>, outcome: &Outcome) -> Decision<Carry> {
        let carried = input.carried;
        let Some(mut pass) = carried.pass.clone().filter(|p| p.phase == Phase::Looking) else {
            return unchanged(carried);
        };
        let observed = match outcome {
            Outcome::Succeeded(body) => serde_json::from_str::<Observed>(body).ok(),
            _ => None,
        };
        let Some(observed) = observed.filter(|o| !o.halted) else {
            let mut carry = carried.clone();
            carry.pass = None;
            return Decision {
                effects: vec![Effect::CarryUnjournaled],
                carry,
                next_wake_ms: None,
            };
        };
        let mut carry = carried.clone();
        if !carry.seeded {
            carry.sweep = observed.seed.clone().unwrap_or_default();
            carry.seeded = true;
        }
        pass.observed = observed;
        let listed = input.facts.map_err(str::to_string).and_then(|facts| {
            let mut listed = Vec::new();
            for (kind, fact) in HOLD_FACTS {
                for bead in bead_ids(facts.read(fact)?)? {
                    listed.push((kind, bead));
                }
            }
            let asks = open_asks(facts.read(ASKS)?);
            Ok((listed, asks))
        });
        match listed {
            Err(why) => self.conclude(carry, pass, input, Some(why)),
            Ok((listed, asks)) => {
                let mut pending: Vec<String> = Vec::new();
                for (_, bead) in &listed {
                    if !pending.contains(bead) {
                        pending.push(bead.clone());
                    }
                }
                pass.listed = listed;
                pass.asks = Known::new(asks, &pass.observed.concierge, Some(pass.now_secs));
                pass.pending = pending;
                pass.phase = Phase::Reading;
                if pass.pending.is_empty() {
                    carry.pass = Some(pass);
                    return self.judge(carry, input);
                }
                carry.cursor = pass.pending[0].clone();
                carry.pass = Some(pass);
                Decision {
                    effects: vec![Effect::CarryUnjournaled],
                    carry,
                    next_wake_ms: Some(input.now_ms),
                }
            }
        }
    }

    /// One turn of reading: the history and row of the bead the cursor stands at.
    fn read(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let mut carry = input.carried.clone();
        let Some(mut pass) = carry.pass.take() else {
            return unchanged(input.carried);
        };
        let read = input.facts.map_err(str::to_string).and_then(|facts| {
            let bead = pass.pending.remove(0);
            build(
                &pass.listed,
                &bead,
                (facts.read(HISTORY)?, facts.read(ROW)?, facts.read(ISSUE)?),
            )
            .map(|built| (bead, built))
        });
        match read {
            Err(why) => self.conclude(carry, pass, input, Some(why)),
            Ok((bead, built)) => {
                pass.built.insert(bead, built);
                if let Some(next) = pass.pending.first() {
                    carry.cursor = next.clone();
                    carry.pass = Some(pass);
                    return Decision {
                        effects: vec![Effect::CarryUnjournaled],
                        carry,
                        next_wake_ms: Some(input.now_ms),
                    };
                }
                pass.held = pass
                    .listed
                    .iter()
                    .filter_map(|(kind, bead)| {
                        let built = pass.built.get(bead).filter(|b| !b.terminal)?;
                        Some(Held {
                            hold: built.holds.get(kind)?.clone(),
                            exits: built.exits.clone(),
                            diag: built.diag.clone(),
                        })
                    })
                    .collect();
                pass.built.clear();
                pass.listed.clear();
                carry.cursor = NO_BEAD.to_string();
                carry.pass = Some(pass);
                self.judge(carry, input)
            }
        }
    }

    /// An act's or a session's request is answered.
    fn answered(
        &self,
        input: &Input<'_, Carry, Config>,
        name: &str,
        outcome: &Outcome,
    ) -> Decision<Carry> {
        let carried = input.carried;
        let mut carry = carried.clone();
        let Some(mut pass) = carry.pass.take().filter(|p| p.phase == Phase::Judging) else {
            return unchanged(carried);
        };
        let Some(job) = pass.job.take() else {
            carry.pass = Some(pass);
            return unchanged(carried);
        };
        let cfg = input.config;
        let said = match outcome {
            Outcome::Succeeded(body) => Ok(body.trim().to_string()),
            Outcome::Failed(why) => Err(why.clone()),
            Outcome::TimedOut { .. } => Err(format!("{name} timed out")),
            Outcome::Shadowed => Err(format!("{name}: {}", task_names::SHADOWED)),
        };
        let now = pass.now_secs;
        match job {
            Job::Start {
                candidate,
                deadline,
            } => {
                let held = pass.held[pass.idx].clone();
                match said {
                    Ok(session) => {
                        pass.report.started.push((held.hold.key(), session));
                        pass.armed.push(deadline + 1);
                        pass.idx += 1;
                    }
                    Err(e) => {
                        let no_verdict = NoVerdict {
                            reason: format!("the diagnosing session could not be started: {e}"),
                            session: None,
                        };
                        match self.missing(&mut pass, cfg, &held, &candidate, no_verdict) {
                            Visit::Skip => pass.idx += 1,
                            Visit::Run(job, effect) => {
                                pass.job = Some(*job);
                                carry.pass = Some(pass);
                                return self.carrying(carry, vec![effect], None);
                            }
                        }
                    }
                }
            }
            Job::Act {
                action,
                fallback,
                case,
                at,
                mut ahead,
            } => {
                let held = pass.held[pass.idx].clone();
                let closing = matches!(*at, Step::Close);
                match said {
                    Err(e) if !closing => {
                        let why = match &*at {
                            Step::Store { wrap: Some(w), .. } => format!("{w}{e}"),
                            _ => e,
                        };
                        pass.report.taken.push(Taken {
                            key: held.hold.key(),
                            desc: format!("{} {}", action.name(), held.hold.bead),
                            outcome: Fate::Failed(why),
                        });
                        pass.idx += 1;
                    }
                    _ if !ahead.is_empty() => {
                        let next = ahead.remove(0);
                        let effect = pass.ask(&next, case.as_ref());
                        pass.job = Some(Job::Act {
                            action,
                            fallback,
                            case,
                            at: Box::new(next),
                            ahead,
                        });
                        carry.pass = Some(pass);
                        return self.carrying(carry, vec![effect], None);
                    }
                    _ => {
                        let key = held.hold.key();
                        carry.sweep.acted.insert(key.clone(), now);
                        if let Some(no_verdict) = fallback {
                            pass.report.fallbacks.push((key.clone(), no_verdict));
                        }
                        pass.report.taken.push(Taken {
                            key,
                            desc: format!("{} {}", action.name(), held.hold.bead),
                            outcome: Fate::Done,
                        });
                        pass.idx += 1;
                    }
                }
            }
        }
        carry.pass = Some(pass);
        self.judge(carry, input)
    }

    fn carrying(
        &self,
        carry: Carry,
        mut effects: Vec<Effect>,
        next_wake_ms: Option<u64>,
    ) -> Decision<Carry> {
        effects.push(Effect::CarryUnjournaled);
        Decision {
            effects,
            carry,
            next_wake_ms,
        }
    }
}

/// What the history and row of `bead` make of every hold listed for it.
fn build(
    listed: &[(Kind, String)],
    bead: &str,
    (history, row, issue): (&str, &str, &str),
) -> Result<Built, String> {
    let kinds: Vec<Kind> = listed
        .iter()
        .filter(|(_, b)| b == bead)
        .map(|(k, _)| *k)
        .collect();
    if ends_terminal(history)? {
        return Ok(Built {
            terminal: true,
            ..Built::default()
        });
    }
    let mut holds = BTreeMap::new();
    for kind in &kinds {
        let placed = live_hold_from_history(history, *kind)?;
        holds.insert(
            *kind,
            placed
                .map(|h| Hold {
                    bead: bead.to_string(),
                    ..h
                })
                .unwrap_or(Hold {
                    bead: bead.to_string(),
                    kind: *kind,
                    since: None,
                    detail: None,
                    actor: None,
                }),
        );
    }
    let exits = if kinds.contains(&Kind::Wait) {
        exits_from_history(history)?
    } else {
        vec![]
    };
    let reads_row = kinds.contains(&Kind::Poison) || kinds.contains(&Kind::Match);
    let diag = (reads_row || !exits.is_empty()).then(|| Diag {
        history: history.to_string(),
        row: row.to_string(),
        issue: issue.to_string(),
    });
    Ok(Built {
        terminal: false,
        holds,
        exits,
        diag,
    })
}

/// What the judgement of one hold comes to for now.
enum Visit {
    /// Nothing is asked for; the next hold is judged.
    Skip,
    /// A request is in flight, and the job says what its answer is for.
    Run(Box<Job>, Effect),
}

impl Decide {
    /// Judges the holds from where the pass stands, until one asks for something or all are judged.
    fn judge(&self, mut carry: Carry, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let Some(mut pass) = carry.pass.take() else {
            return unchanged(input.carried);
        };
        pass.phase = Phase::Judging;
        loop {
            let Some(held) = pass.held.get(pass.idx).cloned() else {
                return self.conclude(carry, pass, input, None);
            };
            match self.visit(&mut pass, &carry.sweep, input.config, &held) {
                Visit::Skip => pass.idx += 1,
                Visit::Run(job, effect) => {
                    pass.job = Some(*job);
                    carry.pass = Some(pass);
                    return self.carrying(carry, vec![effect], None);
                }
            }
        }
    }

    fn visit(&self, pass: &mut Pass, sweep: &Sweep, cfg: &Config, held: &Held) -> Visit {
        let hold = &held.hold;
        let key = hold.key();
        let now = pass.now_secs;
        let ask = match hold.kind {
            Kind::Ask => match pass.asks.delivery(&hold.bead, hold.since) {
                Err(e) => {
                    let note = format!("{key}: asks unreadable: {e}");
                    pass.report.skipped.push(note);
                    return Visit::Skip;
                }
                Ok(Delivery::Waiting(m)) => Some(m),
                Ok(Delivery::Answered) => return Visit::Skip,
                Ok(Delivery::Unseen) => {
                    pass.armed.push(hold.since.unwrap_or(now).max(now) + 1);
                    return Visit::Skip;
                }
                Ok(Delivery::Nowhere) => None,
            },
            _ => None,
        };
        let tripped = match (hold.kind, &cfg.breaker) {
            (Kind::Wait, Err(_)) => {
                pass.report.skipped.push(format!(
                    "{key}: no-progress breaker unconfigured, wait not lifted"
                ));
                return Visit::Skip;
            }
            (Kind::Wait, Ok(b)) => {
                let handled = sweep.acted.get(&key).copied();
                match b.tripped_after(&held.exits, handled) {
                    Some(t) => Some((t, b.window_secs())),
                    None if handled.is_some() && b.tripped(&held.exits).is_some() => {
                        return Visit::Skip
                    }
                    None => None,
                }
            }
            _ => None,
        };
        let candidate = match tripped {
            Some((exits, window_secs)) => Some(Action::TripBreaker {
                exits,
                window_secs,
                no_verdict: None,
            }),
            None if hold.kind == Kind::Match => {
                let acted = sweep.acted.get(&key).copied();
                match match_due(hold, cfg.match_deadline_secs, acted) {
                    // First seen past the deadline, it is reported as well as filed.
                    Some((_, Action::FileMatch))
                        if hold
                            .since
                            .is_some_and(|s| now >= s + cfg.match_deadline_secs) =>
                    {
                        Some(Action::ReportUnmatched)
                    }
                    due => due.filter(|(at, _)| *at <= now).map(|(_, a)| a),
                }
            }
            None => decide(now, hold, ask.as_ref(), sweep.acted.get(&key).copied()),
        };
        let Some(candidate) = candidate else {
            return Visit::Skip;
        };
        if matches!(candidate, Action::LiftWait { .. }) {
            return Visit::Skip;
        }
        if cfg.shadow {
            pass.report.taken.push(Taken {
                key,
                desc: format!("{} {}", candidate.name(), hold.bead),
                outcome: Fate::Shadowed,
            });
            return Visit::Skip;
        }
        let subject = match &candidate {
            Action::TripBreaker {
                exits, window_secs, ..
            } => Subject::Breaker {
                exits: exits.clone(),
                window_secs: *window_secs,
            },
            Action::DiagnosePoison { .. } => Subject::Poison,
            _ => return self.act(pass, cfg, held, candidate, None),
        };
        let case = case_of(hold, &subject);
        match diagnosis_of(pass.observed.cases.get(&case.stem()), now, cfg) {
            Diagnosis::Pending(at) => {
                pass.armed.push(at);
                Visit::Skip
            }
            Diagnosis::Answered(answer) => {
                self.act(pass, cfg, held, Action::Execute { subject, answer }, None)
            }
            Diagnosis::Missing(no_verdict) => self.missing(pass, cfg, held, &candidate, no_verdict),
            Diagnosis::Start => {
                let read = held
                    .diag
                    .as_ref()
                    .ok_or_else(|| format!("spira-lc list --ids {}: not read", hold.bead))
                    .and_then(|d| Ok((d.repo(&hold.bead)?, d.history.clone())));
                match read {
                    Ok((repo, history)) => {
                        let deadline = now + cfg.deadline_secs;
                        let start = Start {
                            breaker: matches!(subject, Subject::Breaker { .. }),
                            case,
                            repo,
                            reason: hold.detail.clone().unwrap_or_default(),
                            history,
                            now,
                            deadline,
                        };
                        let effect = request(START, pass.key(), json(&start), STEP_DEADLINE_MS);
                        Visit::Run(Box::new(Job::Start { candidate, deadline }), effect)
                    }
                    Err(e) => self.missing(
                        pass,
                        cfg,
                        held,
                        &candidate,
                        NoVerdict {
                            reason: format!("the diagnosing session could not be started: {e}"),
                            session: None,
                        },
                    ),
                }
            }
        }
    }

    /// No agent's verdict came: today's message stands in for it, or the fault is recorded.
    fn missing(
        &self,
        pass: &mut Pass,
        cfg: &Config,
        held: &Held,
        candidate: &Action,
        no_verdict: NoVerdict,
    ) -> Visit {
        if !cfg.fallback {
            let why = no_verdict.line();
            pass.report.taken.push(Taken {
                key: held.hold.key(),
                desc: format!("no-verdict-fault {}", held.hold.bead),
                outcome: Fate::Failed(why),
            });
            return Visit::Skip;
        }
        let action = match candidate {
            Action::TripBreaker {
                exits, window_secs, ..
            } => Action::TripBreaker {
                exits: exits.clone(),
                window_secs: *window_secs,
                no_verdict: Some(no_verdict.clone()),
            },
            _ => Action::DiagnosePoison {
                no_verdict: Some(no_verdict.clone()),
            },
        };
        self.act(pass, cfg, held, action, Some(no_verdict))
    }

    /// Takes `action` on the hold: its first step is asked for.
    fn act(
        &self,
        pass: &mut Pass,
        cfg: &Config,
        held: &Held,
        action: Action,
        fallback: Option<NoVerdict>,
    ) -> Visit {
        let hold = &held.hold;
        let case = match &action {
            Action::TripBreaker {
                exits, window_secs, ..
            } => Some(case_of(
                hold,
                &Subject::Breaker {
                    exits: exits.clone(),
                    window_secs: *window_secs,
                },
            )),
            Action::DiagnosePoison { .. } => Some(case_of(hold, &Subject::Poison)),
            Action::Execute { subject, .. } => Some(case_of(hold, subject)),
            _ => None,
        };
        let view = case
            .as_ref()
            .and_then(|c| pass.observed.cases.get(&c.stem()))
            .and_then(|v| v.case.as_ref().ok());
        let ctx = acts::Ctx {
            now: pass.now_secs,
            placer_has_mailbox: hold
                .actor
                .as_ref()
                .is_some_and(|a| pass.observed.mailboxes.contains(a)),
            diag: held.diag.as_ref(),
            done: view.map(|c| c.done.as_slice()),
            home_repo: &cfg.home_repo,
        };
        match acts::steps_of(hold, &action, &ctx) {
            Err(e) => {
                pass.report.taken.push(Taken {
                    key: hold.key(),
                    desc: format!("{} {}", action.name(), hold.bead),
                    outcome: Fate::Failed(e),
                });
                Visit::Skip
            }
            Ok(mut steps) if !steps.is_empty() => {
                let at = steps.remove(0);
                let effect = pass.ask(&at, case.as_ref());
                Visit::Run(
                    Box::new(Job::Act {
                        action,
                        fallback,
                        case,
                        at: Box::new(at),
                        ahead: steps,
                    }),
                    effect,
                )
            }
            Ok(_) => Visit::Skip,
        }
    }

    /// The pass is over: what it did is recorded and the next time it must act is asked for.
    fn conclude(
        &self,
        mut carry: Carry,
        mut pass: Pass,
        input: &Input<'_, Carry, Config>,
        cannot_tell: Option<String>,
    ) -> Decision<Carry> {
        let now = pass.now_secs;
        let mut report = std::mem::take(&mut pass.report);
        let mut armed = std::mem::take(&mut pass.armed);
        let sweep = &mut carry.sweep;
        match &cannot_tell {
            Some(why) => report.cannot_tell = Some(why.clone()),
            None => {
                let seen: BTreeSet<String> = pass.held.iter().map(|h| h.hold.key()).collect();
                sweep.acted.retain(|k, _| seen.contains(k));
                report.visited = pass.held.len();
                armed.extend(pass.held.iter().filter_map(|h| {
                    let ask = match h.hold.kind {
                        Kind::Ask => match pass.asks.delivery(&h.hold.bead, h.hold.since).ok()? {
                            Delivery::Waiting(m) => Some(m),
                            Delivery::Nowhere => None,
                            Delivery::Answered | Delivery::Unseen => return None,
                        },
                        _ => None,
                    };
                    let acted = sweep.acted.get(&h.hold.key()).copied();
                    match h.hold.kind {
                        Kind::Match => {
                            match_due(&h.hold, input.config.match_deadline_secs, acted)
                                .map(|(at, _)| at)
                                .filter(|at| *at > now)
                        }
                        _ => next_act_at(now, &h.hold, ask.as_ref(), acted),
                    }
                }));
            }
        }
        sweep.last_pass = now;
        if cannot_tell.is_some() || !report.skipped.is_empty() {
            armed.extend(sweep.next_due);
        }
        let due = armed.into_iter().filter(|at| *at > now).min();
        if cannot_tell.is_none() {
            sweep.next_due = due;
        }
        carry.pass = None;
        carry.cursor = NO_BEAD.to_string();
        let (log, events) = record(&report);
        let effects = if log.is_empty() && events.is_empty() {
            vec![]
        } else {
            vec![request(
                RECORD,
                format!("{NAME}:record:{}", input.now_ms),
                json(&Record {
                    at: input.now_ms,
                    events,
                    log,
                }),
                STEP_DEADLINE_MS,
            )]
        };
        Decision {
            effects,
            carry,
            next_wake_ms: due.map(|at| at * 1000),
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const WATCHES: &'static [Watch] = &[Watch::File(Root::Run, DIAGNOSIS_DIR)];
    const TOPICS: &'static [&'static str] = &[SPIRA_BRANCH_TOPICS];

    fn configure(values: &Values) -> Result<Config, String> {
        let parsed = |key: &str| -> Result<u32, String> {
            let raw = values.get(key)?;
            raw.trim()
                .parse()
                .map_err(|_| format!("{key} is not a valid value: {raw:?}"))
        };
        let deadline = values.get(DEADLINE_KEY)?;
        let match_deadline = values.get(MATCH_DEADLINE_KEY)?;
        Ok(Config {
            shadow: values
                .get(SHADOW_KEY)?
                .split_whitespace()
                .any(|k| k == "*" || k == SHADOW_KIND),
            breaker: parsed(CLAIMS_KEY)
                .and_then(|claims| Ok((claims, parsed(WINDOW_KEY)?)))
                .and_then(|(claims, minutes)| Breaker::new(claims, minutes)),
            deadline_secs: deadline
                .trim()
                .parse()
                .map_err(|_| format!("{DEADLINE_KEY} is not a valid value: {deadline:?}"))?,
            fallback: values.get(FALLBACK_KEY)?.trim() != "0",
            home_repo: values.get(HOME_REPO_KEY)?.to_string(),
            match_deadline_secs: match_deadline.trim().parse().map_err(|_| {
                format!("{MATCH_DEADLINE_KEY} is not a valid value: {match_deadline:?}")
            })?,
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        match input.event {
            Event::Woke => self.woke(input),
            Event::Answered { asked, outcome } => match asked.name.as_str() {
                OBSERVE => self.looked(input, outcome),
                START | MAIL | CASE | decider::STORE_CALL => {
                    self.answered(input, &asked.name, outcome)
                }
                _ => unchanged(input.carried),
            },
            Event::Heard { .. } => unchanged(input.carried),
        }
    }
}

#[cfg(test)]
mod tests;
