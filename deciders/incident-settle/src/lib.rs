//! What `incident.settle` decides: for each open incident the observe read, whether it closes,
//! persists with Ops (a note, then a label) or waits, by `incident_pure::settle::settle_one` with
//! its reads answered from the observe; and when to look again at what only time settles. The
//! observe, every write and the log line are requests answered by the row's runners.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use decider::{Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Values};
use incident_pure::settle as pure;
use serde::{Deserialize, Serialize};

pub const NAME: &str = "incident.settle";
pub const STREAM: &str = "task.incident.settle";
pub const TICK: &str = "incident.settle.tick";
pub const STATE: &str = "incident.settle.state";

pub const OBSERVE: &str = "incident.settle.observe";
pub const CLOSE: &str = "incident.settle.close";
pub const NOTE: &str = "incident.settle.note";
pub const LABEL: &str = "incident.settle.label";
pub const LOG: &str = "incident.settle.log";
pub const EFFECTS: &[&str] = &[OBSERVE, CLOSE, NOTE, LABEL, LOG];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_INCIDENT_SETTLE_SECS";
pub const KEYS: &[&str] = &[
    CADENCE_KEY,
    "SPIRA_DB",
    "SPIRA_INCIDENT_LABEL",
    "SPIRA_HOME_REPO",
    "SPIRA_INCIDENT_LOG",
    "SPIRA_RELEASE",
];

pub const OBSERVE_DEADLINE_MS: u64 = 10_000;
pub const CLOSE_DEADLINE_MS: u64 = 5_000;
pub const NOTE_DEADLINE_MS: u64 = 10_000;
pub const LABEL_DEADLINE_MS: u64 = 10_000;
pub const LOG_DEADLINE_MS: u64 = 2_000;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Landing {
    InForce(String),
    /// On the landing ref, which the active release does not carry.
    OnBase(String),
    #[default]
    NotInRelease,
    Err(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Fix {
    pub id: String,
    /// The lifecycle state: `LANDED`/`DONE` is landed, `DROPPED` does not block.
    pub state: String,
    pub landing: Landing,
    /// The successor this fix was superseded by; `state` and `landing` then describe it.
    pub by: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Detector {
    Quiet,
    Firing(String),
    #[default]
    NoProbe,
    Err(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Inc {
    pub id: String,
    pub external_ref: String,
    pub labels: Vec<String>,
    pub fixes: Vec<Fix>,
    pub detector: Detector,
    /// The reading that ended the condition, for an incident whose filer can see it end.
    pub cleared: Option<String>,
    /// Why that reading could not be taken.
    pub clear_err: Option<String>,
    /// The label a persisting alarm carries for this incident's fix set.
    pub fired: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub incidents: Vec<Inc>,
}

/// Per incident.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Open,
    Waiting,
    Persists,
    Skipped,
    Closing,
    Closed,
}

/// `state × event → state` per incident. A second `persists` for a fix set already labelled is
/// refused naming the `settle-fired:` label.
pub const TRANSITIONS: &[(Phase, &str, Phase)] = &[
    (Phase::Open, "fix:unlanded", Phase::Waiting),
    (Phase::Open, "no-fix", Phase::Skipped),
    (Phase::Open, "landed:quiet", Phase::Closing),
    (Phase::Open, "landed:firing", Phase::Persists),
    (Phase::Waiting, "landed:quiet", Phase::Closing),
    (Phase::Waiting, "landed:firing", Phase::Persists),
    (Phase::Persists, "labelled", Phase::Waiting),
    (Phase::Closing, "close:ok", Phase::Closed),
    (Phase::Closing, "close:failed", Phase::Open),
    (Phase::Skipped, "fix:unlanded", Phase::Waiting),
];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub incidents: BTreeMap<String, Phase>,
    /// `id\twhy` per waiting or skipped incident, so a standing line is silent.
    pub waiting: BTreeMap<String, String>,
}

/// Every write's input: the incident, and what the write records.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    pub id: String,
    /// The close's evidence, the note's text, or the log line.
    pub text: String,
    pub label: String,
    /// `SPIRA_INCIDENT_LOG`, for `log`.
    pub log: String,
    /// The close is the detector's own: the row reads DROPPED with cause `cleared`.
    pub cleared: bool,
}

/// What the decider is built with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// `SPIRA_DB` is set but blank: there is no content database, so nothing settles.
    pub no_db: bool,
    /// `SPIRA_INCIDENT_LOG`, where the log lines go.
    pub log: String,
    /// How long what only time settles waits to be looked at again.
    pub cadence_ms: u64,
}

/// `pure::Settler` answered from one observed [`Inc`]: its reads are the snapshot's, and its
/// writes record what `settle_one` decided instead of doing it.
struct Observed<'a> {
    inc: &'a Inc,
    now_iso: String,
    closed: RefCell<Option<String>>,
    cleared: Cell<bool>,
    persisted: RefCell<Option<(String, String)>>,
}

impl Observed<'_> {
    fn fix(&self, fix: &str) -> Result<&Fix, String> {
        self.inc
            .fixes
            .iter()
            .find(|f| f.id == fix || f.by.as_deref() == Some(fix))
            .ok_or_else(|| format!("{fix} was not observed"))
    }
}

impl pure::Settler for Observed<'_> {
    fn candidates(&self) -> Result<Vec<pure::Candidate>, String> {
        Ok(vec![candidate(self.inc)])
    }
    fn fix_state(&self, fix: &str) -> Result<pure::FixState, String> {
        let f = self.fix(fix)?;
        match &f.by {
            Some(by) if f.id == fix => return Ok(pure::FixState::Superseded { by: by.clone() }),
            _ if f.state == "SUPERSEDED" => {
                return Ok(pure::FixState::Superseded {
                    by: fix.to_string(),
                })
            }
            _ => {}
        }
        Ok(if matches!(f.state.as_str(), "LANDED" | "DONE") {
            pure::FixState::Landed
        } else {
            pure::FixState::Unlanded(f.state.clone())
        })
    }
    fn landing_on_base(&self, fix: &str) -> Result<pure::Landing, String> {
        match &self.fix(fix)?.landing {
            Landing::InForce(sha) | Landing::OnBase(sha) => Ok(pure::Landing { sha: sha.clone() }),
            Landing::NotInRelease => Err(format!("no commit on the landing ref names {fix}")),
            Landing::Err(e) => Err(e.clone()),
        }
    }
    fn landing_in_force(&self, fix: &str) -> Result<Option<pure::Landing>, String> {
        match &self.fix(fix)?.landing {
            Landing::InForce(sha) => Ok(Some(pure::Landing { sha: sha.clone() })),
            Landing::OnBase(_) | Landing::NotInRelease => Ok(None),
            Landing::Err(e) => Err(e.clone()),
        }
    }
    fn detect(&self, _: &pure::Candidate) -> Result<pure::Detector, String> {
        match &self.inc.detector {
            Detector::Quiet => Ok(pure::Detector::Quiet),
            Detector::Firing(d) => Ok(pure::Detector::Firing(d.clone())),
            Detector::NoProbe => Ok(pure::Detector::NoProbe),
            Detector::Err(e) => Err(e.clone()),
        }
    }
    fn clearing(&self, _: &pure::Candidate) -> Result<Option<String>, String> {
        match &self.inc.clear_err {
            Some(e) => Err(e.clone()),
            None => Ok(self.inc.cleared.clone()),
        }
    }
    fn close(&self, _: &str, evidence: &str) -> Result<(), String> {
        *self.closed.borrow_mut() = Some(evidence.into());
        Ok(())
    }
    fn close_cleared(&self, id: &str, evidence: &str) -> Result<(), String> {
        self.cleared.set(true);
        self.close(id, evidence)
    }
    fn persist(&self, _: &str, label: &str, note: &str) -> Result<(), String> {
        *self.persisted.borrow_mut() = Some((label.into(), note.into()));
        Ok(())
    }
    fn now_iso(&self) -> String {
        self.now_iso.clone()
    }
    fn fired_label(&self, _: &[String]) -> String {
        self.inc.fired.clone()
    }
}

fn candidate(inc: &Inc) -> pure::Candidate {
    pure::Candidate {
        id: inc.id.clone(),
        external_ref: Some(inc.external_ref.clone()).filter(|r| !r.is_empty()),
        labels: inc.labels.clone(),
        fixes: inc.fixes.iter().map(|f| f.id.clone()).collect(),
        filed_at: None,
    }
}

fn phase_name(p: Phase) -> &'static str {
    match p {
        Phase::Open => "open",
        Phase::Waiting => "waiting",
        Phase::Persists => "persists",
        Phase::Skipped => "skipped",
        Phase::Closing => "closing",
        Phase::Closed => "closed",
    }
}

/// 64-bit FNV-1a, which keys a log line so one line asked twice is one request.
fn fnv1a(plain: &str) -> u64 {
    plain.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ b as u64).wrapping_mul(0x0100_0000_01b3)
    })
}

fn request(name: &str, key: String, job: Job, deadline_ms: u64) -> Effect {
    Effect::Request(Request {
        name: name.into(),
        key,
        input: serde_json::to_string(&job).unwrap_or_default(),
        deadline_ms,
    })
}

fn line(config: &Config, now_ms: u64, text: String) -> Effect {
    request(
        LOG,
        format!("{NAME}:log:{now_ms}:{:016x}", fnv1a(&text)),
        Job {
            text,
            log: config.log.clone(),
            ..Job::default()
        },
        LOG_DEADLINE_MS,
    )
}

/// What a turn answers before it becomes a [`Decision`]: the carry and the effects, or why the
/// input is refused (which changes nothing).
type Turn = Result<(Carry, Vec<Effect>), String>;

/// `settle_one` with the port's reads answered from each [`Inc`]: a close asks `close`, a
/// persisting alarm asks `note` (then `label` on its success), and a wait or skip whose line
/// changed asks one `log`. A second persist while one is in flight is refused naming the label.
fn observed(config: &Config, carry: &Carry, snap: &Snapshot, now_ms: u64) -> Turn {
    let mut next = carry.clone();
    let mut effects = vec![];
    next.incidents
        .retain(|id, _| snap.incidents.iter().any(|i| &i.id == id));
    next.waiting
        .retain(|id, _| snap.incidents.iter().any(|i| &i.id == id));
    let now_iso = tower_readings::time::fmt_iso((now_ms / 1000) as i64);
    for inc in &snap.incidents {
        let phase = carry.incidents.get(&inc.id).copied().unwrap_or_default();
        if matches!(phase, Phase::Closing | Phase::Closed) {
            continue;
        }
        let port = Observed {
            inc,
            now_iso: now_iso.clone(),
            closed: RefCell::default(),
            cleared: Cell::default(),
            persisted: RefCell::default(),
        };
        let (skipped, why) = match pure::settle_one(&port, &candidate(inc)) {
            pure::Outcome::Closed { evidence, .. } => {
                next.incidents.insert(inc.id.clone(), Phase::Closing);
                next.waiting.remove(&inc.id);
                effects.push(request(
                    CLOSE,
                    format!("{}:close", inc.id),
                    Job {
                        id: inc.id.clone(),
                        text: evidence,
                        cleared: port.cleared.get(),
                        ..Job::default()
                    },
                    CLOSE_DEADLINE_MS,
                ));
                continue;
            }
            pure::Outcome::Persists { .. } => {
                let (label, note) = port.persisted.borrow().clone().unwrap_or_default();
                if phase == Phase::Persists {
                    return Err(format!("{NAME}: {} is in state persists; a second persist for its fix set ({label}) is refused while the first is recorded", inc.id));
                }
                next.incidents.insert(inc.id.clone(), Phase::Persists);
                next.waiting.remove(&inc.id);
                effects.push(request(
                    NOTE,
                    format!("{}:note:{label}", inc.id),
                    Job {
                        id: inc.id.clone(),
                        text: note,
                        label,
                        ..Job::default()
                    },
                    NOTE_DEADLINE_MS,
                ));
                continue;
            }
            pure::Outcome::Waiting { why, .. } => (false, why),
            pure::Outcome::Skipped { why, .. } => (true, why),
        };
        next.incidents.insert(
            inc.id.clone(),
            if skipped {
                Phase::Skipped
            } else {
                Phase::Waiting
            },
        );
        let l = format!("{}\t{}", inc.id, why.replace('\n', " "));
        if carry.waiting.get(&inc.id) != Some(&l) {
            effects.push(line(
                config,
                now_ms,
                format!(
                    "settle: {} {}: {why}",
                    if skipped { "skipped" } else { "waiting" },
                    inc.id
                ),
            ));
        }
        next.waiting.insert(inc.id.clone(), l);
    }
    Ok((next, effects))
}

/// A close, note or label answered: the close closes the incident and logs its evidence, the
/// note asks the label, the label moves the incident to waiting and logs the persist; a failure
/// reopens it. An answer for an incident not awaiting one is refused.
fn written(config: &Config, carry: &Carry, asked: &Asked, ok: bool, now_ms: u64) -> Turn {
    let j: Job = serde_json::from_str(&asked.input)
        .map_err(|e| format!("{NAME}: an answered write's input does not decode: {e}"))?;
    let phase = carry.incidents.get(&j.id).copied().unwrap_or_default();
    let want = if asked.name == CLOSE {
        Phase::Closing
    } else {
        Phase::Persists
    };
    if phase != want {
        return Err(format!(
            "{NAME}: {} is in state {}; an answer of {} is refused",
            j.id,
            phase_name(phase),
            asked.name
        ));
    }
    let mut next = carry.clone();
    let mut effects = vec![];
    match (asked.name.as_str(), ok) {
        (CLOSE, true) => {
            next.incidents.insert(j.id.clone(), Phase::Closed);
            effects.push(line(
                config,
                now_ms,
                format!("settle: closed {}: {}", j.id, j.text),
            ));
        }
        (NOTE, true) => effects.push(request(
            LABEL,
            format!("{}:label:{}", j.id, j.label),
            Job {
                id: j.id,
                label: j.label,
                ..Job::default()
            },
            LABEL_DEADLINE_MS,
        )),
        (LABEL, true) => {
            next.incidents.insert(j.id.clone(), Phase::Waiting);
            next.waiting.insert(
                j.id.clone(),
                format!(
                    "{}\tfix landed but the alarm persists; already with Ops",
                    j.id
                ),
            );
            effects.push(line(
                config,
                now_ms,
                format!("settle: persists {} ({})", j.id, j.label),
            ));
        }
        _ => {
            next.incidents.insert(j.id, Phase::Open);
        }
    }
    Ok((next, effects))
}

/// A close or note lost at a restart reopens its incident; a lost label is asked again.
fn lost(carry: &Carry, asked: &Asked) -> Turn {
    let mut next = carry.clone();
    match asked.name.as_str() {
        CLOSE | NOTE => {
            let j: Job = serde_json::from_str(&asked.input)
                .map_err(|e| format!("{NAME}: a lost write's input does not decode: {e}"))?;
            next.incidents.insert(j.id, Phase::Open);
            Ok((next, vec![]))
        }
        LABEL => {
            let j: Job = serde_json::from_str(&asked.input)
                .map_err(|e| format!("{NAME}: a lost write's input does not decode: {e}"))?;
            let again = request(
                LABEL,
                format!("{}:label:{}", j.id, j.label),
                j,
                LABEL_DEADLINE_MS,
            );
            Ok((next, vec![again]))
        }
        _ => Ok((next, vec![])),
    }
}

/// What only time settles: an incident whose fixes have all landed but whose detector still
/// fires (or cannot be read), or whose fix the active release does not yet carry.
fn waits_on_time(inc: &Inc) -> bool {
    let landed = !inc.fixes.is_empty()
        && inc
            .fixes
            .iter()
            .all(|f| matches!(f.state.as_str(), "LANDED" | "DROPPED"));
    let uncarried = inc
        .fixes
        .iter()
        .any(|f| f.state == "LANDED" && !matches!(f.landing, Landing::InForce(_)));
    landed && (uncarried || matches!(inc.detector, Detector::Firing(_) | Detector::Err(_)))
}

fn is_write(name: &str) -> bool {
    [CLOSE, NOTE, LABEL].contains(&name)
}

#[derive(Default)]
pub struct Decide;

impl Decide {
    fn answered(
        &self,
        input: &Input<'_, Carry, Config>,
        asked: &Asked,
        outcome: &Outcome,
    ) -> (Turn, bool) {
        let (config, carry, now) = (input.config, input.carried, input.now_ms);
        match (asked.name.as_str(), outcome) {
            (OBSERVE, Outcome::Succeeded(body)) => {
                let Ok(snap) = serde_json::from_str::<Snapshot>(body) else {
                    return (Ok((carry.clone(), vec![])), false);
                };
                let owed = snap.incidents.iter().any(waits_on_time);
                (observed(config, carry, &snap, now), owed)
            }
            (OBSERVE, _) => (Ok((carry.clone(), vec![])), false),
            (
                name,
                Outcome::TimedOut {
                    lost_at_restart: true,
                },
            ) => (lost(carry, asked), is_write(name)),
            (LOG, _) => (Ok((carry.clone(), vec![])), false),
            (name, o) if is_write(name) => {
                let ok = matches!(o, Outcome::Succeeded(_));
                (written(config, carry, asked, ok, now), !ok)
            }
            (other, _) => (
                Err(format!("{NAME}: no answer of {other} is expected")),
                false,
            ),
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    fn min_gap_ms(config: &Config) -> u64 {
        config.cadence_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            no_db: values.get("SPIRA_DB")?.trim().is_empty(),
            log: values.get("SPIRA_INCIDENT_LOG")?.to_string(),
            cadence_ms: values.positive::<u64>(CADENCE_KEY)? * 1000,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        let (turn, owed) = match input.event {
            Event::Woke if input.config.no_db => (Ok((carry.clone(), vec![])), false),
            Event::Woke => (
                Ok((
                    carry.clone(),
                    vec![Effect::Probe(Request {
                        name: OBSERVE.into(),
                        key: OBSERVE.into(),
                        input: String::new(),
                        deadline_ms: OBSERVE_DEADLINE_MS,
                    })],
                )),
                false,
            ),
            Event::Answered { asked, outcome } => self.answered(input, asked, outcome),
            Event::Heard { tag, .. } => (Err(format!("{NAME}: {tag} is not heard")), false),
        };
        match turn {
            Ok((next, effects)) => Decision {
                effects,
                carry: next,
                next_wake_ms: owed.then(|| input.now_ms + input.config.cadence_ms),
            },
            Err(_) => Decision {
                effects: vec![],
                carry: carry.clone(),
                next_wake_ms: None,
            },
        }
    }
}

#[cfg(test)]
mod tests;
