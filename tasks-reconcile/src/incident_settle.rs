//! # incident.settle — contract
//!
//! Family B of the scheduler consolidation, ported. The sections below are the contract page `wiki/projects/spira/designs/tasks/incident-settle.md`.
//!
//! **Pattern (corrections from the contracts).** A P2 machine, not a P1/P4 tick: the state
//! table is `TRANSITIONS`, and a long leg run as a transient unit ends on its `unit.ran`,
//! recognised by `UnitRan::key_for(NAME)`.
//!
//! ## Tick
//!
//! - Cadence 5 min (`OnUnitActiveSec=5min`, `OnBootSec=3min`, `AccuracySec=30s`). Boot tick at +180 s.
//! - Also woken by a lifecycle transition to `LANDED`/`DONE` of a bead that `blocks` an open
//!   incident, and by `release.activated` (unverified: neither event is delivered to handlers today;
//!   without them, cadence alone suffices — the fix waits for the active release anyway).
//! - Single-flight. No `world guard` on the unit; settle runs while halted. Proposed unchanged.
//! - Refuses to arm without a content database: today `SPIRA_DB` unset exits early (`main.rs:872`).
//!
//! ## Observe
//!
//! Probe `incident.settle.observe` returns one row per open incident:
//!
//! ```text
//! Snapshot { incidents: Vec<Inc> }
//! Inc { id, external_ref, labels, fixes: Vec<Fix>, detector: Quiet | Firing(String) | NoProbe | Err(String) }
//! Fix { id, state: String /* lifecycle state */, landing: InForce(sha) | OnBase(sha) | NotInRelease | Err(String), by: Option<String> /* successor; state and landing are its */ }
//! ```
//!
//! - Candidates: content `list --all --json` by label `SPIRA_INCIDENT_LABEL` (default `incident`),
//!   open only (`settle_real.rs:57-62`), joined to the lifecycle list (`real.rs:136`) → S7 `content`
//!   verb + lifecycle projection.
//! - Fixes: the incident's `blocks` edges (`settle_real.rs:27`, read via `bdq list --id`, `:19`) →
//!   `content` verb.
//! - Fix state: `lc_state::row(fix)` (`settle_real.rs:70`; `spira-store/src/lc_state.rs:241`) →
//!   `LcClient` show. `LANDED`/`DONE` is landed, `DROPPED` is non-blocking (`settle.rs:8,81`).
//! - Landing in force: `git log <base> --grep <id>` then `merge-base --is-ancestor <sha> <release>`
//!   (`settle_real.rs:87,95`); repo from the fix's `repo:` label and the registry. Git stays a child
//!   (class B, allowed). Release sha from `$SPIRA_RELEASE` (`settle_real.rs:135`) → pinned at boot.
//! - Detector: `systemctl --user is-failed <unit>` for `incident:<unit>` refs (`settle_real.rs:102-112`)
//!   → `unit.facts` (S6) read in-process. Non-unit refs are `NoProbe`, and close on the landing alone
//!   (see Decide).
//!
//! A fix retired as SUPERSEDED is followed to its successor (at most 3 hops), whose state and landing
//! the `Fix` carries. The probe stops reading an incident at its first fix that is neither dropped nor
//! landed on the landing ref (`InForce` or `OnBase`), so the detector is never run for one.
//!
//! ## Decide
//!
//! `decide(carry, snap) -> (Carry, Vec<Act>)`: `settle_one` with the port's read methods answered
//! from `Inc`. Outcomes `Closed | Persists | Waiting | Skipped` (`settle.rs:52`).
//!
//! - Close when every fix is landed or dropped and the detector is `Quiet` (each landing in force in
//!   the active release); evidence names each fix, its sha, and "detector quiet at <now>". With
//!   `NoProbe` the landing on the landing ref (`OnBase` or `InForce`) is the reading: evidence ends
//!   "no detector to re-run: the landing passed its round on the landing ref at <now>", and a
//!   superseded fix reads "fix <fix> superseded by <by>, landed at <sha>". This reverses sp-8acg4g's
//!   "never closed on a guess" for incidents with no unit probe: every landing passed its round's suite.
//! - Persist (note + label `settle-fired:<hash of sorted fixes>`, `settle.rs:59,112`) once per fix set;
//!   an incident already carrying the label waits (`settle.rs:109`).
//! - Carry: the `Waiting` set as `id\twhy` lines (`settle.rs:124`), today the file
//!   `<incident.log>.settle-waiting` (`main.rs:626-631`). It now lives in the stream's carried state;
//!   a changed line is logged, an unchanged one is not.
//! - Fixtures: the eight tests in `incident/src/settle.rs:209-286` become snapshot fixtures.
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `incident.settle.close` (`spira_store::lifecycle_row::close(id, evidence, "incident")`, `settle_real.rs:116`) | store | 5 s | incident id | row already terminal (store answers 3); unreachable store |
//! | `incident.settle.note` (`bdq note <id> --stdin`, `settle_real.rs:120`) | store | 10 s | incident id + fired label | missing bead |
//! | `incident.settle.label` (`bdq label add <id> settle-fired:<h>`, `settle_real.rs:123`) | store | 10 s | incident id + label (set-add) | missing bead |
//! | `incident.settle.log` (append `settle: <outcome>` to `incident.log`, `main.rs:629`) | host | 2 s | event id | none |
//!
//! `note` then `label` are ordered: label only after note succeeds, as today (`settle_real.rs:120-125`).
//! A failed note leaves no label, so the next tick retries.
//!
//! Lost at a restart: a `close` or `note` returns the incident to open, so the next observe
//! settles it again (a note may then be written twice); a `label` is asked again.
//!
//! ## Silence
//!
//! Idle: no incident changes outcome. Nothing is emitted beyond the probe; carried state is emitted
//! only when the waiting set changes; `incident.settle.log` fires only for a changed waiting line or a
//! non-waiting outcome. Today `Skipped` outcomes (e.g. "no fix dependency") are logged every pass
//! (`settle.rs:137`, `_ => fresh.push(o)`); proposed: carry them like `Waiting`, so a standing skip is
//! silent.
//!
//! ## Replaces
//!
//! - `spira-incident-settle-prod.service` + `.timer`; `incident settle` stays a CLI for hand use.
//! - File `run/incident.settle-waiting` (carried state instead).
//! - Children per tick: `bdq` 1 + 2·incidents (`real.rs:33`), `spira-lc` list + 1 per fix
//!   (`real.rs:136`, `lc_state.rs:241`), `systemctl` 1 per unit-referenced incident
//!   (`settle_real.rs:107`), `git` 1–2 per landed fix (stays).
//! - Keys pinned: `SPIRA_DB`, `SPIRA_INCIDENT_LABEL`, `SPIRA_HOME_REPO` (default `spira`,
//!   `main.rs:167`), `SPIRA_INCIDENT_LOG`, `SPIRA_RELEASE`, the repo registry (`main.rs:621`),
//!   `BD_TIMEOUT`, `SPIRA_BDQ_CONN_RETRIES` (`real.rs:23-24`).
//!
//! ## Reverse
//!
//! Release rollback restores the unit and timer. Per task: `Observe` mode journals `close`/`note`/
//! `label` as `effect.shadowed`; nothing closes. Running the old unit alongside is safe: close is
//! terminal-refusing and the label is set-add.
//!

use std::collections::BTreeMap;

use runtime::event::{fnv1a, EventKindTag};
use serde::{Deserialize, Serialize};

use task_kernel::kit::{Act, Cadence, Cfg, Decision, Input, Spec};

pub const NAME: &str = "incident.settle";
pub const STREAM: &str = "task.incident.settle";
pub const TICK: EventKindTag = "incident.settle.tick";
pub const STATE: EventKindTag = "incident.settle.state";

pub const OBSERVE: &str = "incident.settle.observe";
pub const CLOSE: &str = "incident.settle.close";
pub const NOTE: &str = "incident.settle.note";
pub const LABEL: &str = "incident.settle.label";
pub const LOG: &str = "incident.settle.log";
pub const EFFECTS: &[&str] = &[OBSERVE, CLOSE, NOTE, LABEL, LOG];

/// The label a persisting incident carries per fix set.
pub const FIRED_PREFIX: &str = "settle-fired:";

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_INCIDENT_SETTLE_SECS";
pub const KEYS: &[&str] = &[
    CADENCE_KEY,
    "SPIRA_DB",
    "SPIRA_INCIDENT_LABEL",
    "SPIRA_HOME_REPO",
    "SPIRA_INCIDENT_LOG",
    "SPIRA_RELEASE",
];

pub const SPEC: Spec = Spec {
    name: NAME,
    stream: STREAM,
    tick: TICK,
    state: STATE,
    probe: OBSERVE,
    probe_deadline_ms: 10_000,
    cadence_key: CADENCE_KEY,
    calendar: false,
    effects: EFFECTS,
    keys: KEYS,
    probe_input_key: None,
    jitter_key: None,
};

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
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub incidents: Vec<Inc>,
}

/// The P2 machine, per incident (T3).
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

/// `state × event → state` per incident, as data. A second `persists` for a fix set already
/// labelled is refused naming the `settle-fired:` label. The long leg, when the check runs as a
/// transient unit, ends on its `unit.ran` (`UnitRan::key_for(NAME)` names the incident).
pub const TRANSITIONS: &[(Phase, &str, Phase)] = &[
    (Phase::Open, "fix:unlanded", Phase::Waiting),
    (Phase::Open, "no-fix", Phase::Skipped),
    (Phase::Open, "landed:quiet", Phase::Closing),
    (Phase::Open, "landed:firing", Phase::Persists),
    (Phase::Waiting, "landed:quiet", Phase::Closing),
    (Phase::Waiting, "landed:firing", Phase::Persists),
    (Phase::Persists, "labelled", Phase::Waiting),
    (Phase::Closing, "close:ok", Phase::Closed),
    (Phase::Closing, "unit.ran", Phase::Closed),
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

pub struct IncidentSettle {
    pub cadence: Cadence,
    pub cfg: Cfg,
}

/// `incident::settle::Settler` answered from one observed [`Inc`]: its reads are the
/// snapshot's, and its two writes record what `settle_one` decided instead of doing it.
struct Observed<'a> {
    inc: &'a Inc,
    now_iso: String,
    closed: std::cell::RefCell<Option<String>>,
    cleared: std::cell::Cell<bool>,
    persisted: std::cell::RefCell<Option<(String, String)>>,
}

impl incident::settle::Settler for Observed<'_> {
    fn candidates(&self) -> Result<Vec<incident::settle::Candidate>, String> {
        Ok(vec![candidate(self.inc)])
    }
    fn fix_state(&self, fix: &str) -> Result<incident::settle::FixState, String> {
        let find = |id: &str| {
            self.inc
                .fixes
                .iter()
                .find(|f| f.id == id || f.by.as_deref() == Some(id))
        };
        let f = find(fix).ok_or_else(|| format!("{fix} was not observed"))?;
        match &f.by {
            Some(by) if f.id == fix => {
                return Ok(incident::settle::FixState::Superseded { by: by.clone() })
            }
            _ if f.state == "SUPERSEDED" => {
                return Ok(incident::settle::FixState::Superseded {
                    by: fix.to_string(),
                })
            }
            _ => {}
        }
        Ok(if matches!(f.state.as_str(), "LANDED" | "DONE") {
            incident::settle::FixState::Landed
        } else {
            incident::settle::FixState::Unlanded(f.state.clone())
        })
    }
    fn landing_on_base(&self, fix: &str) -> Result<incident::settle::Landing, String> {
        match self.landing_of(fix)? {
            Landing::InForce(sha) | Landing::OnBase(sha) => Ok(incident::settle::Landing { sha }),
            Landing::NotInRelease => Err(format!("no commit on the landing ref names {fix}")),
            Landing::Err(e) => Err(e),
        }
    }
    fn landing_in_force(&self, fix: &str) -> Result<Option<incident::settle::Landing>, String> {
        match self.landing_of(fix)? {
            Landing::InForce(sha) => Ok(Some(incident::settle::Landing { sha })),
            Landing::OnBase(_) | Landing::NotInRelease => Ok(None),
            Landing::Err(e) => Err(e),
        }
    }
    fn detect(
        &self,
        _: &incident::settle::Candidate,
    ) -> Result<incident::settle::Detector, String> {
        match &self.inc.detector {
            Detector::Quiet => Ok(incident::settle::Detector::Quiet),
            Detector::Firing(d) => Ok(incident::settle::Detector::Firing(d.clone())),
            Detector::NoProbe => Ok(incident::settle::Detector::NoProbe),
            Detector::Err(e) => Err(e.clone()),
        }
    }
    fn clearing(&self, _: &incident::settle::Candidate) -> Result<Option<String>, String> {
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
}

impl Observed<'_> {
    fn landing_of(&self, fix: &str) -> Result<Landing, String> {
        self.inc
            .fixes
            .iter()
            .find(|f| f.id == fix || f.by.as_deref() == Some(fix))
            .map(|f| f.landing.clone())
            .ok_or_else(|| format!("{fix} was not observed"))
    }
}

fn candidate(inc: &Inc) -> incident::settle::Candidate {
    incident::settle::Candidate {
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

/// Every act's input: the incident, and what the act writes.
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

fn act(name: &str, key: String, j: Job, deadline_ms: u64) -> Act {
    Act {
        name: name.into(),
        key,
        input: serde_json::to_string(&j).unwrap_or_default(),
        deadline_ms,
        probe: false,
    }
}

/// `settle_one` with the port's reads answered from `Inc`: a close asks `close`, a persisting
/// alarm asks `note` (then `label` on its success), and a wait or skip whose line changed asks
/// one `log`. A second persist while one is in flight is refused naming the fired label.
pub fn decide(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Decision<Carry> {
    let log = cfg.get("SPIRA_INCIDENT_LOG").cloned().unwrap_or_default();
    let line = |text: String| {
        act(
            LOG,
            format!("{NAME}:log:{now_ms}:{:016x}", fnv1a(&text)),
            Job {
                text,
                log: log.clone(),
                ..Job::default()
            },
            2_000,
        )
    };
    let mut next = carry.clone();
    let mut acts = vec![];
    match input {
        Input::Fire => {}
        Input::Observed(s) => {
            if cfg.get("SPIRA_DB").is_some_and(|d| d.trim().is_empty()) {
                return Ok((next, acts));
            }
            next.incidents
                .retain(|id, _| s.incidents.iter().any(|i| &i.id == id));
            next.waiting
                .retain(|id, _| s.incidents.iter().any(|i| &i.id == id));
            for inc in &s.incidents {
                let phase = carry.incidents.get(&inc.id).copied().unwrap_or_default();
                if matches!(phase, Phase::Closing | Phase::Closed) {
                    continue;
                }
                let port = Observed {
                    inc,
                    now_iso: incident::run::iso_now_public((now_ms / 1000) as i64),
                    closed: Default::default(),
                    cleared: Default::default(),
                    persisted: Default::default(),
                };
                match incident::settle::settle_one(&port, &candidate(inc)) {
                    incident::settle::Outcome::Closed { evidence, .. } => {
                        next.incidents.insert(inc.id.clone(), Phase::Closing);
                        next.waiting.remove(&inc.id);
                        acts.push(act(
                            CLOSE,
                            format!("{}:close", inc.id),
                            Job {
                                id: inc.id.clone(),
                                text: evidence,
                                cleared: port.cleared.get(),
                                ..Job::default()
                            },
                            5_000,
                        ));
                    }
                    incident::settle::Outcome::Persists { .. } => {
                        let (label, note) = port.persisted.borrow().clone().unwrap_or_default();
                        if phase == Phase::Persists {
                            return Err(format!("{NAME}: {} is in state persists; a second persist for its fix set ({label}) is refused while the first is recorded", inc.id));
                        }
                        next.incidents.insert(inc.id.clone(), Phase::Persists);
                        next.waiting.remove(&inc.id);
                        acts.push(act(
                            NOTE,
                            format!("{}:note:{label}", inc.id),
                            Job {
                                id: inc.id.clone(),
                                text: note,
                                label,
                                ..Job::default()
                            },
                            10_000,
                        ));
                    }
                    o @ (incident::settle::Outcome::Waiting { .. }
                    | incident::settle::Outcome::Skipped { .. }) => {
                        let (skipped, why) = match o {
                            incident::settle::Outcome::Skipped { why, .. } => (true, why),
                            incident::settle::Outcome::Waiting { why, .. } => (false, why),
                            other => (true, format!("{other:?}")),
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
                            acts.push(line(format!(
                                "settle: {} {}: {why}",
                                if skipped { "skipped" } else { "waiting" },
                                inc.id
                            )));
                        }
                        next.waiting.insert(inc.id.clone(), l);
                    }
                }
            }
        }
        Input::Outcome { effect, ok, body } if [CLOSE, NOTE, LABEL].contains(&effect.as_str()) => {
            let j: Job = serde_json::from_str(body).unwrap_or_else(|_| Job {
                id: body.split(": ").next().unwrap_or_default().into(),
                ..Job::default()
            });
            let phase = carry.incidents.get(&j.id).copied().unwrap_or_default();
            let want = if effect == CLOSE {
                Phase::Closing
            } else {
                Phase::Persists
            };
            if phase != want {
                return Err(format!(
                    "{NAME}: {} is in state {}; an outcome of {effect} is refused",
                    j.id,
                    phase_name(phase)
                ));
            }
            match (effect.as_str(), ok) {
                (CLOSE, true) => {
                    next.incidents.insert(j.id.clone(), Phase::Closed);
                    acts.push(line(format!("settle: closed {}: {}", j.id, j.text)));
                }
                (NOTE, true) => acts.push(act(
                    LABEL,
                    format!("{}:label:{}", j.id, j.label),
                    Job {
                        id: j.id,
                        label: j.label,
                        ..Job::default()
                    },
                    10_000,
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
                    acts.push(line(format!("settle: persists {} ({})", j.id, j.label)));
                }
                _ => {
                    next.incidents.insert(j.id.clone(), Phase::Open);
                }
            }
        }
        Input::Outcome { effect, .. } if effect == LOG => {}
        Input::Outcome { effect, .. } => {
            return Err(format!("{NAME}: no outcome of {effect} is expected"))
        }
        Input::Lost(a) => match a.name.as_str() {
            CLOSE | NOTE => {
                let j: Job = serde_json::from_str(&a.input)
                    .map_err(|e| format!("{NAME}: a lost act's input does not decode: {e}"))?;
                next.incidents.insert(j.id, Phase::Open);
            }
            LABEL => acts.push(a.clone()),
            _ => {}
        },
        Input::Ran(r) => {
            let id = r.key_for(NAME).unwrap_or_default();
            let phase = carry.incidents.get(&id).copied().unwrap_or_default();
            if phase != Phase::Closing {
                return Err(format!(
                    "{NAME}: {id} is in state {}; its unit's end is refused",
                    phase_name(phase)
                ));
            }
            next.incidents.insert(id, Phase::Closed);
        }
    }
    Ok((next, acts))
}

/// `Arc<dyn Units>` as the boxed port `RealSettler` reads its detector through.
struct Shared(std::sync::Arc<dyn runtime::units::Units>);

impl runtime::units::Units for Shared {
    fn start(
        &self,
        spec: &runtime::units::UnitSpec,
    ) -> runtime::Result<runtime::units::UnitHandle> {
        self.0.start(spec)
    }
    fn stop(&self, h: &runtime::units::UnitHandle) -> runtime::Result<()> {
        self.0.stop(h)
    }
    fn restart(&self, h: &runtime::units::UnitHandle) -> runtime::Result<()> {
        self.0.restart(h)
    }
    fn facts(&self, h: &runtime::units::UnitHandle) -> runtime::Result<runtime::units::UnitFacts> {
        self.0.facts(h)
    }
}

fn bd(e: &impl crate::Host) -> Result<incident::real::RealBd, String> {
    Ok(incident::real::RealBd {
        lc: Some(crate::lc(e)),
    })
}

/// The observe: `RealSettler`'s reads (the content list, the blocks edges, each fix's state
/// and landing, the detector through the unit port), stopping at an incident's first
/// unlanded fix as `settle_one` does. The label, home repo and release are the row's pinned keys.
pub fn observe(e: &(impl crate::Host + Needs)) -> Result<String, String> {
    use incident::settle::Settler;
    let cfg = spira_config::process::cfg;
    let (label, home_repo, release) = (
        cfg("SPIRA_INCIDENT_LABEL")?,
        cfg("SPIRA_HOME_REPO")?,
        cfg("SPIRA_RELEASE")?,
    );
    let bd = bd(e)?;
    let home = spira_config::resolve::locate_home_for_process()?;
    let settler = incident::settle_real::RealSettler {
        bd: &bd,
        db: String::new(),
        incident_label: label,
        home_repo,
        registry: spira_config::repos::Registry::from_env(BTreeMap::new(), &home),
        release_sha: incident::settle_real::release_sha_of(&release),
        units: e
            .unit_manager()
            .map(|u| Box::new(Shared(u)) as Box<dyn runtime::units::Units>)
            .ok_or_else(|| "no unit manager configured".to_string()),
        fixes: Default::default(),
    };
    let mut incidents = vec![];
    for c in settler.candidates()? {
        let (cleared, clear_err) = match settler.clearing(&c) {
            Ok(r) => (r, None),
            Err(e) => (None, Some(e)),
        };
        let mut inc = Inc {
            id: c.id.clone(),
            external_ref: c.external_ref.clone().unwrap_or_default(),
            labels: c.labels.clone(),
            fixes: vec![],
            detector: Detector::NoProbe,
            cleared,
            clear_err,
        };
        let mut all_landed = true;
        for fix in c.fixes.clone() {
            let (mut target, mut by, mut hops) = (fix.clone(), None, 0);
            let state = loop {
                match settler.fix_state(&target) {
                    Ok(incident::settle::FixState::Superseded { by: next }) if hops < 3 => {
                        hops += 1;
                        by = Some(next.clone());
                        target = next;
                    }
                    Ok(incident::settle::FixState::Superseded { .. }) => {
                        break "SUPERSEDED".to_string()
                    }
                    Ok(incident::settle::FixState::Landed) => break "LANDED".to_string(),
                    Ok(incident::settle::FixState::Unlanded(s)) => break s,
                    Err(e) => break format!("unknown: {e}"),
                }
            };
            let landing = if state != "LANDED" {
                Landing::NotInRelease
            } else {
                match settler.landing_in_force(&target) {
                    Ok(Some(l)) => Landing::InForce(l.sha),
                    Ok(None) => settler
                        .landing_on_base(&target)
                        .map_or_else(Landing::Err, |l| Landing::OnBase(l.sha)),
                    Err(e) => settler
                        .landing_on_base(&target)
                        .map_or(Landing::Err(e), |l| Landing::OnBase(l.sha)),
                }
            };
            let stop =
                state != "DROPPED" && !matches!(landing, Landing::InForce(_) | Landing::OnBase(_));
            inc.fixes.push(Fix {
                id: fix,
                state,
                landing,
                by,
            });
            if stop {
                all_landed = false;
                break;
            }
        }
        if all_landed && !inc.fixes.is_empty() {
            inc.detector = match settler.detect(&c) {
                Ok(incident::settle::Detector::Quiet) => Detector::Quiet,
                Ok(incident::settle::Detector::Firing(d)) => Detector::Firing(d),
                Ok(incident::settle::Detector::NoProbe) => Detector::NoProbe,
                Err(e) => Detector::Err(e),
            };
        }
        incidents.push(inc);
    }
    serde_json::to_string(&Snapshot { incidents }).map_err(|e| e.to_string())
}

/// Every act's runner but the observe, by `spec.name`. Success answers the job back.
pub fn run(e: &impl crate::Host, spec: &runtime::EffectSpec) -> Result<String, String> {
    use incident::ports::Bd;
    let j: Job = serde_json::from_str(&spec.input).map_err(|e| e.to_string())?;
    let done = || serde_json::to_string(&j).map_err(|e| e.to_string());
    match spec.name.as_str() {
        CLOSE => {
            let r = if j.cleared {
                crate::lc(e).call_stdin(
                    &[
                        "close",
                        j.id.as_str(),
                        "--reason-file",
                        "-",
                        "--actor",
                        "incident",
                        "--cleared",
                    ],
                    &j.text,
                )
            } else {
                crate::lc(e).call_stdin(
                    &[
                        "close",
                        j.id.as_str(),
                        "--reason-file",
                        "-",
                        "--actor",
                        "incident",
                    ],
                    &j.text,
                )
            };
            let r = r.map_err(|why| format!("{}: {why}", j.id))?;
            if r.code != 0 {
                return Err(format!("{}: close exited {}: {}", j.id, r.code, r.why()));
            }
            done()
        }
        NOTE => {
            if !bd(e)?.note("", &j.id, &j.text) {
                return Err(format!("{}: bd note failed", j.id));
            }
            done()
        }
        LABEL => {
            if !bd(e)?.label_add("", &j.id, &j.label) {
                return Err(format!("{}: bd label add failed", j.id));
            }
            done()
        }
        LOG => {
            use std::io::Write;
            let path = if j.log.is_empty() {
                e.run_dir().join("incident.log")
            } else {
                std::path::PathBuf::from(&j.log)
            };
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .map_err(|err| format!("{}: {err}", path.display()))?;
            writeln!(f, "{}", j.text).map_err(|err| err.to_string())?;
            Ok("logged".into())
        }
        other => Err(format!("{NAME}: no runner for {other}")),
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Map {
        name: "incidents",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "waiting",
        drop: &[],
    },
];

/// What only time settles: an incident whose fixes have all landed but whose detector still
/// fires (or cannot be read), or whose fix the active release does not yet carry, is looked at
/// again a cadence later; a write that failed or was lost is asked again then too.
fn due_on(cfg: &Cfg, _: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Option<u64> {
    let cadence_ms = cfg.get(CADENCE_KEY)?.trim().parse::<u64>().ok()? * 1000;
    let waits = |inc: &Inc| {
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
    };
    let owed = match input {
        Input::Observed(s) => s.incidents.iter().any(waits),
        Input::Outcome {
            effect, ok: false, ..
        } => [CLOSE, NOTE, LABEL].contains(&effect.as_str()),
        Input::Lost(a) => [CLOSE, NOTE, LABEL].contains(&a.name.as_str()),
        _ => false,
    };
    owed.then_some(now_ms + cadence_ms)
}

task_kernel::hosted!(
    IncidentSettle,
    extra = {
        fn due_on(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Option<u64> {
            due_on(cfg, carry, input, now_ms)
        }
    },
    failure = task_kernel::kit::plain_failure
);

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    /// The unit manager the settle observe reads its detector through.
    fn unit_manager(&self) -> Option<std::sync::Arc<dyn runtime::units::Units>>;
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host + Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &[
                "lifecycle/",
                "planning/",
                "incidents/",
                "readiness/",
                "deliveries/",
            ],
            looks: &["locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: IncidentSettle::boot,
        cadence_ms: task_kernel::kit::cadence_ms::<IncidentSettle, S>,
        files: files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |e, _, _| observe(e)),
            (CLOSE, |e, _, s| run(e, s)),
            (NOTE, |e, _, s| run(e, s)),
            (LABEL, |e, _, s| run(e, s)),
            (LOG, |e, _, s| run(e, s)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: task_kernel::kit::build::<IncidentSettle, S>,
    };
}

#[cfg(test)]
impl Needs for crate::tests::Nowhere {
    fn unit_manager(&self) -> Option<std::sync::Arc<dyn runtime::units::Units>> {
        None
    }
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("incident.settle.close", runtime::pools::EffectClass::Store),
    ("incident.settle.label", runtime::pools::EffectClass::Store),
    ("incident.settle.log", runtime::pools::EffectClass::Host),
    ("incident.settle.note", runtime::pools::EffectClass::Store),
    (
        "incident.settle.observe",
        runtime::pools::EffectClass::Store,
    ),
];

pub(crate) fn files(s: &impl task_kernel::Settings) -> Vec<std::path::PathBuf> {
    s.task_config()
        .get("SPIRA_RELEASES")
        .map(std::path::PathBuf::from)
        .into_iter()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000_000;

    fn cfg(pairs: &[(&str, &str)]) -> Cfg {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn fix(id: &str, state: &str, landing: Landing) -> Fix {
        Fix {
            id: id.into(),
            state: state.into(),
            landing,
            by: None,
        }
    }

    fn inc(id: &str, fixes: Vec<Fix>, detector: Detector) -> Inc {
        Inc {
            id: id.into(),
            fixes,
            detector,
            ..Inc::default()
        }
    }

    fn observed(incs: Vec<Inc>) -> Input<Snapshot> {
        Input::Observed(Snapshot { incidents: incs })
    }

    fn at(pairs: &[(&str, Phase)]) -> Carry {
        Carry {
            incidents: pairs.iter().map(|(i, p)| (i.to_string(), *p)).collect(),
            ..Carry::default()
        }
    }

    fn outcome(effect: &str, ok: bool, job: &Job) -> Input<Snapshot> {
        Input::Outcome {
            effect: effect.into(),
            ok,
            body: serde_json::to_string(job).unwrap(),
        }
    }

    fn job_of(id: &str) -> Job {
        Job {
            id: id.into(),
            text: "evidence".into(),
            label: "settle-fired:x".into(),
            ..Job::default()
        }
    }

    fn names(acts: &[Act]) -> Vec<&str> {
        acts.iter().map(|a| a.name.as_str()).collect()
    }

    fn job(a: &Act) -> Job {
        serde_json::from_str(&a.input).unwrap()
    }

    fn run(carry: &Carry, input: &Input<Snapshot>) -> (Carry, Vec<Act>) {
        decide(&cfg(&[]), carry, input, NOW).unwrap()
    }

    fn landed_in_force() -> Inc {
        inc(
            "i1",
            vec![fix("f1", "LANDED", Landing::InForce("abc123".into()))],
            Detector::Quiet,
        )
    }

    #[test_id(tt2s7b5)]
    #[test]
    fn a_fire_changes_nothing() {
        let c = at(&[("i1", Phase::Waiting)]);
        assert_eq!(run(&c, &Input::Fire), (c, vec![]));
    }

    #[test_id(tib4x0a)]
    #[test]
    fn an_incident_whose_fix_landed_in_force_with_a_quiet_detector_is_closed_with_the_landing_as_evidence(
    ) {
        let (next, acts) = run(&Carry::default(), &observed(vec![landed_in_force()]));
        assert_eq!(next.incidents["i1"], Phase::Closing);
        assert_eq!(names(&acts), [CLOSE]);
        assert_eq!(acts[0].key, "i1:close");
        assert_eq!(acts[0].deadline_ms, 5_000);
        assert!(!acts[0].probe);
        let j = job(&acts[0]);
        assert!(j.text.contains("fix landed: f1 at abc123"), "{}", j.text);
        assert!(!j.cleared);
    }

    #[test_id(tg0nfo0)]
    #[test]
    fn a_fix_with_no_detector_closes_on_the_landing_ref_alone() {
        let i = inc(
            "i1",
            vec![fix("f1", "LANDED", Landing::OnBase("beef".into()))],
            Detector::NoProbe,
        );
        let (next, acts) = run(&Carry::default(), &observed(vec![i]));
        assert_eq!(next.incidents["i1"], Phase::Closing);
        assert!(job(&acts[0]).text.contains("fix landed: f1 at beef"));
    }

    #[test_id(t5tbhtn)]
    #[test]
    fn a_landed_fix_the_release_does_not_carry_waits_and_says_so_once() {
        let i = inc(
            "i1",
            vec![fix("f1", "LANDED", Landing::OnBase("beef".into()))],
            Detector::Quiet,
        );
        let (next, acts) = run(&Carry::default(), &observed(vec![i.clone()]));
        assert_eq!(next.incidents["i1"], Phase::Waiting);
        assert_eq!(names(&acts), [LOG]);
        assert_eq!(acts[0].deadline_ms, 2_000);
        assert!(job(&acts[0]).text.starts_with("settle: waiting i1:"));
        assert!(next.waiting["i1"].starts_with("i1\t"));
        let (again, acts) = run(&next, &observed(vec![i]));
        assert!(acts.is_empty());
        assert_eq!(again, next);
    }

    #[test_id(t0sbmmq)]
    #[test]
    fn a_log_line_is_written_to_the_configured_log() {
        let i = inc(
            "i1",
            vec![fix("f1", "WORKING", Landing::default())],
            Detector::Quiet,
        );
        let (_, acts) = decide(
            &cfg(&[("SPIRA_INCIDENT_LOG", "log-pin")]),
            &Carry::default(),
            &observed(vec![i]),
            NOW,
        )
        .unwrap();
        assert_eq!(job(&acts[0]).log, "log-pin");
    }

    #[test_id(tbe68hg)]
    #[test]
    fn an_incident_with_no_fix_is_skipped_and_logged() {
        let (next, acts) = run(
            &Carry::default(),
            &observed(vec![inc("i1", vec![], Detector::Quiet)]),
        );
        assert_eq!(next.incidents["i1"], Phase::Skipped);
        assert!(job(&acts[0]).text.starts_with("settle: skipped i1:"));
    }

    #[test_id(t1powug)]
    #[test]
    fn a_detector_that_still_fires_after_the_landing_notes_it_and_labels_after_the_note() {
        let i = inc(
            "i1",
            vec![fix("f1", "LANDED", Landing::InForce("abc".into()))],
            Detector::Firing("still".into()),
        );
        let (next, acts) = run(&Carry::default(), &observed(vec![i]));
        assert_eq!(next.incidents["i1"], Phase::Persists);
        assert_eq!(names(&acts), [NOTE]);
        let label = job(&acts[0]).label;
        assert!(!label.is_empty());
        assert_eq!(acts[0].key, format!("i1:note:{label}"));
        assert_eq!(acts[0].deadline_ms, 10_000);
    }

    #[test_id(th8emc5)]
    #[test]
    fn a_second_persist_while_the_first_is_recorded_is_refused() {
        let i = inc(
            "i1",
            vec![fix("f1", "LANDED", Landing::InForce("abc".into()))],
            Detector::Firing("still".into()),
        );
        let err = decide(
            &cfg(&[]),
            &at(&[("i1", Phase::Persists)]),
            &observed(vec![i]),
            NOW,
        )
        .unwrap_err();
        assert!(err.contains("i1 is in state persists"), "{err}");
    }

    #[test_id(tivu56c)]
    #[test]
    fn an_incident_the_detector_cleared_is_closed_as_cleared() {
        let mut i = inc("i1", vec![], Detector::Quiet);
        i.cleared = Some("the alarm ended".into());
        let (_, acts) = run(&Carry::default(), &observed(vec![i]));
        let j = job(&acts[0]);
        assert!(j.cleared);
        assert_eq!(j.text, "the alarm ended");
    }

    #[test_id(tz3icxv)]
    #[test]
    fn an_incident_already_closing_or_closed_is_not_settled_again() {
        let c = at(&[("i1", Phase::Closing), ("i2", Phase::Closed)]);
        let (next, acts) = run(
            &c,
            &observed(vec![landed_in_force(), {
                let mut o = landed_in_force();
                o.id = "i2".into();
                o
            }]),
        );
        assert!(acts.is_empty());
        assert_eq!(next.incidents, c.incidents);
    }

    #[test_id(tvy9b96)]
    #[test]
    fn an_incident_that_left_the_store_is_forgotten() {
        let mut c = at(&[("gone", Phase::Waiting)]);
        c.waiting.insert("gone".into(), "gone\twhy".into());
        let (next, _) = run(&c, &observed(vec![]));
        assert!(next.incidents.is_empty() && next.waiting.is_empty());
    }

    #[test_id(tcyfbu8)]
    #[test]
    fn a_blank_store_path_settles_nothing() {
        let c = Carry::default();
        let (next, acts) = decide(
            &cfg(&[("SPIRA_DB", "  ")]),
            &c,
            &observed(vec![landed_in_force()]),
            NOW,
        )
        .unwrap();
        assert_eq!((next, acts), (c, vec![]));
    }

    #[test_id(t5hwtuf)]
    #[test]
    fn a_close_that_succeeded_closes_the_incident_and_logs_the_evidence() {
        let (next, acts) = run(
            &at(&[("i1", Phase::Closing)]),
            &outcome(CLOSE, true, &job_of("i1")),
        );
        assert_eq!(next.incidents["i1"], Phase::Closed);
        assert_eq!(names(&acts), [LOG]);
        assert_eq!(job(&acts[0]).text, "settle: closed i1: evidence");
    }

    #[test_id(tfsingf)]
    #[test]
    fn a_failed_close_or_note_or_label_reopens_the_incident() {
        for (effect, phase) in [
            (CLOSE, Phase::Closing),
            (NOTE, Phase::Persists),
            (LABEL, Phase::Persists),
        ] {
            let (next, acts) = run(
                &at(&[("i1", phase)]),
                &outcome(effect, false, &job_of("i1")),
            );
            assert_eq!(next.incidents["i1"], Phase::Open, "{effect}");
            assert!(acts.is_empty());
        }
    }

    #[test_id(tykvn7b)]
    #[test]
    fn a_note_that_succeeded_asks_for_the_label() {
        let (next, acts) = run(
            &at(&[("i1", Phase::Persists)]),
            &outcome(NOTE, true, &job_of("i1")),
        );
        assert_eq!(next.incidents["i1"], Phase::Persists);
        assert_eq!(names(&acts), [LABEL]);
        assert_eq!(acts[0].key, "i1:label:settle-fired:x");
        assert_eq!(job(&acts[0]).label, "settle-fired:x");
    }

    #[test_id(t47ob79)]
    #[test]
    fn a_label_that_succeeded_moves_the_incident_to_waiting_and_logs_the_persist() {
        let (next, acts) = run(
            &at(&[("i1", Phase::Persists)]),
            &outcome(LABEL, true, &job_of("i1")),
        );
        assert_eq!(next.incidents["i1"], Phase::Waiting);
        assert!(next.waiting["i1"].contains("already with Ops"));
        assert_eq!(job(&acts[0]).text, "settle: persists i1 (settle-fired:x)");
    }

    #[test_id(trtgfn7)]
    #[test]
    fn an_outcome_in_the_wrong_state_is_refused() {
        let err = decide(
            &cfg(&[]),
            &at(&[("i1", Phase::Open)]),
            &outcome(CLOSE, true, &job_of("i1")),
            NOW,
        )
        .unwrap_err();
        assert!(err.contains("i1 is in state open"), "{err}");
        let err = decide(
            &cfg(&[]),
            &at(&[("i1", Phase::Closing)]),
            &outcome(NOTE, true, &job_of("i1")),
            NOW,
        )
        .unwrap_err();
        assert!(err.contains("i1 is in state closing"), "{err}");
    }

    #[test_id(tmeow3n)]
    #[test]
    fn a_log_outcome_is_ignored_and_a_foreign_one_is_refused() {
        let c = at(&[("i1", Phase::Waiting)]);
        assert_eq!(
            run(&c, &outcome(LOG, true, &job_of("i1"))),
            (c.clone(), vec![])
        );
        let err = decide(&cfg(&[]), &c, &outcome("zzz", true, &job_of("i1")), NOW).unwrap_err();
        assert!(err.contains("no outcome of zzz is expected"), "{err}");
    }

    fn lost(name: &str, j: &Job) -> Input<Snapshot> {
        Input::Lost(Act {
            name: name.into(),
            key: "k".into(),
            input: serde_json::to_string(j).unwrap(),
            deadline_ms: 1,
            probe: false,
        })
    }

    #[test_id(ttegepd)]
    #[test]
    fn a_lost_close_or_note_reopens_the_incident_and_a_lost_label_is_asked_again() {
        for n in [CLOSE, NOTE] {
            let (next, acts) = run(&at(&[("i1", Phase::Closing)]), &lost(n, &job_of("i1")));
            assert_eq!(next.incidents["i1"], Phase::Open);
            assert!(acts.is_empty());
        }
        let c = at(&[("i1", Phase::Persists)]);
        let (next, acts) = run(&c, &lost(LABEL, &job_of("i1")));
        assert_eq!(next, c);
        assert_eq!(names(&acts), [LABEL]);
        assert!(run(&c, &lost(LOG, &job_of("i1"))).1.is_empty());
    }

    #[test_id(twkw4ar)]
    #[test]
    fn a_lost_act_whose_input_does_not_decode_is_refused() {
        let input = Input::Lost(Act {
            name: CLOSE.into(),
            key: "k".into(),
            input: "nope".into(),
            deadline_ms: 1,
            probe: false,
        });
        let err = decide(&cfg(&[]), &Carry::default(), &input, NOW).unwrap_err();
        assert!(err.contains("does not decode"), "{err}");
    }

    fn ran(id: &str) -> Input<Snapshot> {
        Input::Ran(runtime::units::UnitRan {
            handle: runtime::units::UnitHandle::of(NAME, id).unwrap(),
            exit: runtime::units::Exit::Code(0),
            duration_ms: 1,
        })
    }

    #[test_id(tjnkr28)]
    #[test]
    fn the_end_of_a_closing_incidents_unit_closes_it_and_one_in_another_state_is_refused() {
        let (next, _) = run(&at(&[("i1", Phase::Closing)]), &ran("i1"));
        assert_eq!(next.incidents["i1"], Phase::Closed);
        let err = decide(&cfg(&[]), &at(&[("i1", Phase::Open)]), &ran("i1"), NOW).unwrap_err();
        assert!(
            err.contains("is in state open; its unit's end is refused"),
            "{err}"
        );
    }

    #[test_id(t1cb27a)]
    #[test]
    fn a_landed_fix_not_in_force_or_a_firing_detector_is_looked_at_again_a_cadence_later() {
        let c = cfg(&[(CADENCE_KEY, "30")]);
        let carry = Carry::default();
        let uncarried = inc(
            "i1",
            vec![fix("f", "LANDED", Landing::OnBase("x".into()))],
            Detector::Quiet,
        );
        let firing = inc(
            "i2",
            vec![fix("f", "LANDED", Landing::InForce("x".into()))],
            Detector::Firing("d".into()),
        );
        let unreadable = inc(
            "i3",
            vec![fix("f", "DROPPED", Landing::default())],
            Detector::Err("e".into()),
        );
        for i in [uncarried, firing, unreadable] {
            assert_eq!(due_on(&c, &carry, &observed(vec![i]), 1_000), Some(31_000));
        }
        assert_eq!(
            due_on(&c, &carry, &observed(vec![landed_in_force()]), 1_000),
            None
        );
        let unlanded = inc(
            "i4",
            vec![fix("f", "WORKING", Landing::default())],
            Detector::Firing("d".into()),
        );
        assert_eq!(due_on(&c, &carry, &observed(vec![unlanded]), 1_000), None);
        assert_eq!(
            due_on(
                &c,
                &carry,
                &observed(vec![inc("i5", vec![], Detector::Firing("d".into()))]),
                1_000
            ),
            None
        );
    }

    #[test_id(txj4vj3)]
    #[test]
    fn a_failed_or_lost_write_is_asked_again_a_cadence_later() {
        let c = cfg(&[(CADENCE_KEY, "30")]);
        let carry = Carry::default();
        for e in [CLOSE, NOTE, LABEL] {
            assert_eq!(
                due_on(&c, &carry, &outcome(e, false, &job_of("i")), 0),
                Some(30_000)
            );
            assert_eq!(due_on(&c, &carry, &lost(e, &job_of("i")), 0), Some(30_000));
            assert_eq!(due_on(&c, &carry, &outcome(e, true, &job_of("i")), 0), None);
        }
        assert_eq!(
            due_on(&c, &carry, &outcome(LOG, false, &job_of("i")), 0),
            None
        );
        assert_eq!(
            due_on(&cfg(&[]), &carry, &outcome(CLOSE, false, &job_of("i")), 0),
            None
        );
    }
}
