//! What `incident.settle` decides: for each open incident, whether it closes, persists with Ops
//! (a note, then a label) or waits, by `incident_pure::settle::settle_one`. The incidents and the
//! lifecycle rows of their fixes are facts it declares; the landing of each landed fix, the active
//! release and the detector's reading are one request `worker-host` answers. The close, the note
//! and the label are store calls the scheduler runs; the log line is a request `worker-host`
//! answers.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use decider::{
    Arg, Ask, Asked, Decider, Decision, Effect, Event, Facts, Input, Outcome, Pick, Request, Row,
    Values, Watch,
};
use incident_pure::settle as pure;
use serde::{Deserialize, Serialize};

pub const NAME: &str = "incident.settle";

pub const OBSERVE: &str = "incident.settle.observe";
pub const LOG: &str = "incident.settle.log";

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_INCIDENT_SETTLE_SECS";
pub const LABEL_KEY: &str = "SPIRA_INCIDENT_LABEL";
pub const RELEASES_KEY: &str = "SPIRA_RELEASES";

/// The lifecycle rows a builder still owes work on: the candidates' states.
pub const READY: &str = "ready";
/// The incident beads among them, from the content store.
pub const INCIDENTS: &str = "incidents";
/// The lifecycle rows of the beads the incidents wait on.
pub const FIXES: &str = "fixes";
/// The rows of the successors a superseded fix names, a hop at a time.
pub const HOPS: [&str; MAX_HOPS] = ["hop1", "hop2", "hop3"];
/// The content rows of every fix and successor, whose `repo:` label names the repository it landed in.
pub const FIX_CONTENT: &str = "fix_content";
/// A superseded fix's successor is followed this far.
pub const MAX_HOPS: usize = 3;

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

/// The log request's input.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    pub text: String,
    /// `SPIRA_INCIDENT_LOG`.
    pub log: String,
}

/// What the decider is built with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// `SPIRA_DB` is set but blank: there is no content database, so nothing settles.
    pub no_db: bool,
    /// `SPIRA_INCIDENT_LABEL`, which an open incident carries.
    pub label: String,
    /// `SPIRA_INCIDENT_LOG`, where the log lines go.
    pub log: String,
    /// How long what only time settles waits to be looked at again.
    pub cadence_ms: u64,
}

/// One fix of an incident as the lifecycle rows read: the bead it waits on, the successor it was
/// followed to, and the state there.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LookFix {
    pub id: String,
    /// The bead whose landing is read: `id`, or the successor it was superseded by.
    pub target: String,
    /// The repository `target` landed in: its `repo:` label, blank when it has none (the home
    /// repository), and none when the store lists no such bead.
    pub repo: Option<String>,
    pub by: Option<String>,
    pub state: String,
}

/// An open incident and its fixes, as the declared facts give them: what the observe request
/// carries to the program.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LookInc {
    pub id: String,
    pub external_ref: String,
    pub labels: Vec<String>,
    /// The incident's `created_at` as the store prints it.
    pub created_at: String,
    pub fixes: Vec<LookFix>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    pub incidents: Vec<LookInc>,
}

/// What the program reads of one incident: the landing of each fix up to the first that does not
/// block further, the detector once every fix has landed, the reading that cleared it, and the
/// label its fix set carries.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Reading {
    pub id: String,
    pub landings: Vec<Landing>,
    pub detector: Detector,
    pub cleared: Option<String>,
    pub clear_err: Option<String>,
    pub fired: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Readings {
    pub incidents: Vec<Reading>,
}

/// The incidents and fixes `look` and `readings` give together, as `settle_one` reads them.
pub fn snapshot(look: &Look, readings: &Readings) -> Snapshot {
    let incidents = look
        .incidents
        .iter()
        .map(|l| {
            let r = readings.incidents.iter().find(|r| r.id == l.id);
            let landings = r.map(|r| r.landings.as_slice()).unwrap_or_default();
            Inc {
                id: l.id.clone(),
                external_ref: l.external_ref.clone(),
                labels: l.labels.clone(),
                fixes: l
                    .fixes
                    .iter()
                    .zip(landings)
                    .map(|(f, landing)| Fix {
                        id: f.id.clone(),
                        state: f.state.clone(),
                        landing: landing.clone(),
                        by: f.by.clone(),
                    })
                    .collect(),
                detector: r.map(|r| r.detector.clone()).unwrap_or_default(),
                cleared: r.and_then(|r| r.cleared.clone()),
                clear_err: r.and_then(|r| r.clear_err.clone()),
                fired: r.map(|r| r.fired.clone()).unwrap_or_default(),
            }
        })
        .collect();
    Snapshot { incidents }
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

fn line(config: &Config, now_ms: u64, text: String) -> Effect {
    Effect::Request(Request {
        name: LOG.into(),
        key: format!("{NAME}:log:{now_ms}:{:016x}", conditions::fnv1a(&text)),
        input: serde_json::to_string(&Job {
            text,
            log: config.log.clone(),
        })
        .unwrap_or_default(),
        deadline_ms: LOG_DEADLINE_MS,
    })
}

fn close_call(id: &str, evidence: &str, cleared: bool) -> Effect {
    let key = format!("{id}:close");
    Effect::Request(if cleared {
        Request::store_call_with_body(
            &key,
            &["close", id, "--reason-file", "-", "--actor", "incident", "--cleared"],
            evidence,
            CLOSE_DEADLINE_MS,
        )
    } else {
        Request::store_call_with_body(
            &key,
            &["close", id, "--reason-file", "-", "--actor", "incident"],
            evidence,
            CLOSE_DEADLINE_MS,
        )
    })
}

fn note_call(id: &str, label: &str, note: &str) -> Effect {
    let mut request = Request::store_call_with_body(
        &format!("{id}:note:{label}"),
        &["content", "note", id, "--stdin"],
        note,
        NOTE_DEADLINE_MS,
    );
    request.input = serde_json::json!({
        "argv": ["content", "note", id, "--stdin"],
        "body": note,
        "label": label,
    })
    .to_string();
    Effect::Request(request)
}

fn label_call(id: &str, label: &str) -> Effect {
    Effect::Request(Request::store_call(
        &format!("{id}:label:{label}"),
        &["content", "label", "add", id, label],
        LABEL_DEADLINE_MS,
    ))
}

/// A write this task asked the store for, as its argv names it.
enum Write {
    Close { id: String, evidence: String },
    Note { id: String, label: String },
    Label { id: String, label: String },
}

impl Write {
    fn of(asked: &Asked) -> Option<Write> {
        let argv = decider::store_argv(&asked.input)?;
        let at = |i: usize| argv.get(i).cloned().unwrap_or_default();
        match argv.first().map(String::as_str)? {
            "close" => Some(Write::Close {
                id: at(1),
                evidence: decider::store_body(&asked.input).unwrap_or_default(),
            }),
            "content" if argv.get(1).map(String::as_str) == Some("note") => {
                let v: serde_json::Value = serde_json::from_str(&asked.input).ok()?;
                Some(Write::Note {
                    id: at(2),
                    label: v["label"].as_str().unwrap_or_default().to_string(),
                })
            }
            "content" if argv.get(1..3) == Some(&["label".to_string(), "add".to_string()]) => {
                Some(Write::Label {
                    id: at(3),
                    label: at(4),
                })
            }
            _ => None,
        }
    }

    fn id(&self) -> &str {
        match self {
            Write::Close { id, .. } | Write::Note { id, .. } | Write::Label { id, .. } => id,
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Write::Close { .. } => "close",
            Write::Note { .. } => "note",
            Write::Label { .. } => "label",
        }
    }
}

/// What a turn answers before it becomes a [`Decision`]: the carry and the effects, or why the
/// input is refused (which changes nothing).
type Turn = Result<(Carry, Vec<Effect>), String>;

/// `settle_one` with the port's reads answered from each [`Inc`]: a close asks the store to
/// close, a persisting alarm asks it to note (then to label on its success), and a wait or skip
/// whose line changed asks one `log`. A second persist while one is in flight is refused naming
/// the label.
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
                effects.push(close_call(&inc.id, &evidence, port.cleared.get()));
                continue;
            }
            pure::Outcome::Persists { .. } => {
                let (label, note) = port.persisted.borrow().clone().unwrap_or_default();
                if phase == Phase::Persists {
                    return Err(format!("{NAME}: {} is in state persists; a second persist for its fix set ({label}) is refused while the first is recorded", inc.id));
                }
                next.incidents.insert(inc.id.clone(), Phase::Persists);
                next.waiting.remove(&inc.id);
                effects.push(note_call(&inc.id, &label, &note));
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
fn written(config: &Config, carry: &Carry, write: &Write, ok: bool, now_ms: u64) -> Turn {
    let id = write.id().to_string();
    let phase = carry.incidents.get(&id).copied().unwrap_or_default();
    let want = if matches!(write, Write::Close { .. }) {
        Phase::Closing
    } else {
        Phase::Persists
    };
    if phase != want {
        return Err(format!(
            "{NAME}: {id} is in state {}; an answer of {} is refused",
            phase_name(phase),
            write.name()
        ));
    }
    let mut next = carry.clone();
    let mut effects = vec![];
    match (write, ok) {
        (Write::Close { evidence, .. }, true) => {
            next.incidents.insert(id.clone(), Phase::Closed);
            effects.push(line(
                config,
                now_ms,
                format!("settle: closed {id}: {evidence}"),
            ));
        }
        (Write::Note { label, .. }, true) => effects.push(label_call(&id, label)),
        (Write::Label { label, .. }, true) => {
            next.incidents.insert(id.clone(), Phase::Waiting);
            next.waiting.insert(
                id.clone(),
                format!("{id}\tfix landed but the alarm persists; already with Ops"),
            );
            effects.push(line(
                config,
                now_ms,
                format!("settle: persists {id} ({label})"),
            ));
        }
        _ => {
            next.incidents.insert(id, Phase::Open);
        }
    }
    Ok((next, effects))
}

/// A close or note lost at a restart reopens its incident; a lost label is asked again.
fn lost(carry: &Carry, write: &Write) -> Turn {
    let mut next = carry.clone();
    match write {
        Write::Close { id, .. } | Write::Note { id, .. } => {
            next.incidents.insert(id.clone(), Phase::Open);
            Ok((next, vec![]))
        }
        Write::Label { id, label } => Ok((next, vec![label_call(id, label)])),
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

fn rows(facts: &Facts, name: &str) -> Result<Vec<serde_json::Value>, String> {
    let text = facts.read(name)?;
    serde_json::from_str::<Vec<serde_json::Value>>(text.trim())
        .map_err(|e| format!("{name} is not a list of rows: {e}"))
}

fn text(row: &serde_json::Value, key: &str) -> String {
    row.get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// The open incidents and their fixes, from the facts the store was read for.
fn looked(facts: &Facts) -> Result<Look, String> {
    let mut lifecycle: BTreeMap<String, (String, String)> = BTreeMap::new();
    for fact in [FIXES].into_iter().chain(HOPS) {
        for r in rows(facts, fact)? {
            lifecycle.insert(text(&r, "bead_id"), (text(&r, "state"), text(&r, "reason")));
        }
    }
    let mut repos: BTreeMap<String, String> = BTreeMap::new();
    for r in rows(facts, FIX_CONTENT)? {
        let repo = r
            .get("labels")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|l| l.as_str()?.strip_prefix("repo:"))
            .next()
            .unwrap_or_default();
        repos.insert(text(&r, "id"), repo.to_string());
    }
    let follow = |fix: &str| -> LookFix {
        let (mut target, mut by, mut hops) = (fix.to_string(), None, 0);
        let state = loop {
            match lifecycle.get(&target) {
                None => break "unknown: no lifecycle row".to_string(),
                Some((state, reason)) if state == "SUPERSEDED" => {
                    if !decider::is_bead_id(reason) {
                        break "unknown: superseded with no successor recorded".to_string();
                    }
                    if hops >= MAX_HOPS {
                        break "SUPERSEDED".to_string();
                    }
                    hops += 1;
                    by = Some(reason.clone());
                    target = reason.clone();
                }
                Some((state, _)) if matches!(state.as_str(), "LANDED" | "DONE") => {
                    break "LANDED".to_string()
                }
                Some((state, _)) => break state.clone(),
            }
        };
        LookFix {
            id: fix.to_string(),
            repo: repos.get(&target).cloned(),
            target,
            by,
            state,
        }
    };
    let incidents = rows(facts, INCIDENTS)?
        .iter()
        .map(|r| LookInc {
            id: text(r, "id"),
            external_ref: text(r, "external_ref"),
            labels: r
                .get("labels")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|l| l.as_str().map(str::to_string))
                .collect(),
            created_at: text(r, "created_at"),
            fixes: decider::blocks_of(r).iter().map(|f| follow(f)).collect(),
        })
        .collect();
    Ok(Look { incidents })
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Decide {
    /// The decider reading the incidents that carry `label`, and the lifecycle rows of the beads
    /// they wait on and of the successors a superseded one names.
    pub fn labelled(label: &str) -> Decide {
        let text = |a: &[&str]| a.iter().map(|s| Arg::text(s)).collect::<Vec<_>>();
        let by = |from: &str, pick: Pick| {
            let mut argv = text(&["list", "--ids"]);
            argv.push(Arg::Ids(vec![(from.to_string(), pick)]));
            argv
        };
        let mut incidents = text(&["content", "list", "--limit", "0", "--json"]);
        incidents.extend(
            nonwork_pure::status_args(nonwork_pure::Kind::Incident, nonwork_pure::Which::Open)
                .map(Arg::Text),
        );
        incidents.extend([Arg::text("--label-any"), Arg::text(label)]);
        let mut asks = vec![
            Ask::read(INCIDENTS, incidents),
            Ask::read(FIXES, by(INCIDENTS, Pick::Blocks)),
        ];
        let mut from = FIXES;
        for hop in HOPS {
            asks.push(Ask::read(hop, by(from, Pick::Successors)));
            from = hop;
        }
        let mut content = text(&["content", "list", "--all", "--limit", "0", "--json", "--brief", "--id"]);
        content.push(Arg::Ids(
            std::iter::once(FIXES)
                .chain(HOPS)
                .map(|fact| (fact.to_string(), Pick::Rows))
                .collect(),
        ));
        asks.push(Ask::read(FIX_CONTENT, content));
        Decide { asks }
    }

    fn woke(&self, input: &Input<'_, Carry, Config>) -> Turn {
        let (carry, config) = (input.carried, input.config);
        let facts = input.facts.map_err(|e| format!("{NAME}: {e}"))?;
        let look = looked(facts).map_err(|e| format!("{NAME}: {e}"))?;
        if look.incidents.is_empty() {
            return observed(config, carry, &Snapshot::default(), input.now_ms);
        }
        Ok((
            carry.clone(),
            vec![Effect::Probe(Request {
                name: OBSERVE.into(),
                key: OBSERVE.into(),
                input: serde_json::to_string(&look).map_err(|e| e.to_string())?,
                deadline_ms: OBSERVE_DEADLINE_MS,
            })],
        ))
    }

    fn answered(
        &self,
        input: &Input<'_, Carry, Config>,
        asked: &Asked,
        outcome: &Outcome,
    ) -> (Turn, bool) {
        let (config, carry, now) = (input.config, input.carried, input.now_ms);
        let unchanged = || (Ok((carry.clone(), vec![])), false);
        match (asked.name.as_str(), outcome) {
            (OBSERVE, Outcome::Succeeded(body)) => {
                let (Ok(look), Ok(readings)) = (
                    serde_json::from_str::<Look>(&asked.input),
                    serde_json::from_str::<Readings>(body),
                ) else {
                    return unchanged();
                };
                if look
                    .incidents
                    .iter()
                    .any(|l| !readings.incidents.iter().any(|r| r.id == l.id))
                {
                    return unchanged();
                }
                let snap = snapshot(&look, &readings);
                let owed = snap.incidents.iter().any(waits_on_time);
                (observed(config, carry, &snap, now), owed)
            }
            (OBSERVE, _) | (LOG, _) => unchanged(),
            (decider::STORE_CALL, outcome) => {
                let Some(write) = Write::of(asked) else {
                    return (
                        Err(format!("{NAME}: no answer of {} is expected", asked.input)),
                        false,
                    );
                };
                match outcome {
                    Outcome::TimedOut {
                        lost_at_restart: true,
                    } => (lost(carry, &write), true),
                    o => {
                        let ok = matches!(o, Outcome::Succeeded(_));
                        (written(config, carry, &write, ok, now), !ok)
                    }
                }
            }
            (other, _) => (
                Err(format!("{NAME}: no answer of {other} is expected")),
                false,
            ),
        }
    }
}

impl Default for Decide {
    fn default() -> Self {
        Decide::labelled("")
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;
    const ROWS: &'static [Row] = &[Row::Map("incidents"), Row::Map("waiting")];
    const WATCHES: &'static [Watch] = &[Watch::Path(RELEASES_KEY)];

    fn min_gap_ms(config: &Config) -> u64 {
        config.cadence_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            no_db: values.get("SPIRA_DB")?.trim().is_empty(),
            label: values.get(LABEL_KEY)?.to_string(),
            log: values.get("SPIRA_INCIDENT_LOG")?.to_string(),
            cadence_ms: values.positive::<u64>(CADENCE_KEY)? * 1000,
        })
    }

    fn for_config(config: &Config) -> Option<Decide> {
        Some(Decide::labelled(&config.label))
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        let (turn, owed) = match input.event {
            Event::Woke if input.config.no_db => (Ok((carry.clone(), vec![])), false),
            Event::Woke => (self.woke(input), false),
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
