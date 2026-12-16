//! STEWARD UPKEEP: after an item lands in a repository with a brief, the brief is checked against
//! the landing ref's new head. A Surfaces path a landing made untrue is corrected with no ask; every
//! other drift reaches the operator as an amendment ask. It is a
//! consequence of the `LANDED` transition, never a step of it: no landing path asks it, and
//! nothing it does holds an item.
//!
//! A woken turn is given what moved in the store and the states of the ids carried from its last
//! turn. The landed rows go to the observe (`steward-upkeep.observe`); landings that arrive while
//! one is out wait in the carry and go out as one observe over the newest head. The answer decides
//! the Surfaces correction, the asks, the steward session and the settle (`steward-upkeep.act`).

use std::collections::{BTreeMap, BTreeSet};

use decider::{Arg, Ask, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request, Values};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "steward-upkeep";
pub const STATE: &str = "steward-upkeep.state";
pub const OBSERVE: &str = "steward-upkeep.observe";
pub const ACT: &str = "steward-upkeep.act";
/// The shortest gap between turns, and the wait before an unanswered observe is read again.
pub const CADENCE_MS: u64 = 60_000;

const OBSERVE_DEADLINE_MS: u64 = 120_000;
const ACT_DEADLINE_MS: u64 = 300_000;
/// The most revisions one read of what moved covers, as the store's other readers take.
pub const EVENT_SEQ_SPAN: u64 = 10_000;
const HEAD: &str = "head";
const MOVED: &str = "moved";
const STATES: &str = "states";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    /// The store revision read through; `None` before the first turn.
    pub through: Option<u64>,
    /// Ids that moved since the revision read through whose state is not read yet.
    pub moved: Vec<String>,
    /// The head of each repository's landing ref at its last pass.
    pub seen: BTreeMap<String, String>,
    /// Whether an observe is out.
    pub observing: bool,
    /// Landed rows that arrived while an observe was out.
    pub waiting: Vec<Row>,
    /// The next turn's reads as the scheduler takes them.
    pub since: String,
    pub until: String,
    pub ids: String,
}

impl Carry {
    fn with_reads(mut self) -> Carry {
        let through = self.through.unwrap_or(0);
        self.since = through.to_string();
        self.until = self
            .through
            .map_or(0, |t| t.saturating_add(EVENT_SEQ_SPAN))
            .to_string();
        let ids: BTreeSet<&String> = self.moved.iter().collect();
        self.ids = ids
            .into_iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(",");
        self
    }
}

/// One change to the brief a landing calls for, as the observe found it. `key` names it for as
/// long as it stands, so the same fault seen by a later landing is the same amendment.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Amendment {
    /// `pointer`, `surfaces`, `surface`, `departure` or `ruling`.
    pub kind: String,
    pub key: String,
    pub subject: String,
    pub why: String,
    /// The whole brief as proposed; `None` when the fix is a judgement.
    pub text: Option<String>,
    /// The paths of the surfaces it concerns, which stay under the change pass while it is open.
    pub covers: Vec<String>,
}

/// A landed row, as the lifecycle store lists it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Row {
    pub bead_id: String,
    pub tip: Option<String>,
}

/// What the observe is asked: the landed rows, and the head of each repository at its last pass.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Asked {
    pub landed: Vec<Row>,
    pub seen: BTreeMap<String, String>,
}

/// An amendment still open, and how long.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Open {
    pub key: String,
    pub age_secs: u64,
}

/// What one repository's landings left of its brief at `head`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pass {
    pub repo: String,
    pub head: String,
    /// The revision the landings are read from.
    pub base: String,
    /// The brief with its renamed Surfaces paths followed, when that is all they need.
    pub correction: Option<String>,
    /// The faults `correction` mends.
    pub corrected: Vec<Amendment>,
    /// The landed items this pass covers; the first carries the amendments' facts.
    pub items: Vec<String>,
    /// The faults not yet handed over: each amendment whose key is not known. Those with no text
    /// are the steward's to judge.
    pub amendments: Vec<Amendment>,
    /// The amendments open before this pass.
    pub open: Vec<Open>,
    /// Pointers of the brief that do not resolve at `head`.
    pub broken: u32,
    /// The surfaces every open amendment, new or not, names.
    pub covers: Vec<String>,
    pub ready_secs: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub passes: Vec<Pass>,
    /// Landed items whose repository could not be read; read again.
    pub unreadable: Vec<Row>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    /// One amendment, as one ask to the operator.
    Amend {
        repo: String,
        head: String,
        item: String,
        amendment: Amendment,
    },
    /// The corrected Surfaces, committed and landed with no ask.
    Correct {
        repo: String,
        head: String,
        items: Vec<String>,
        brief: String,
        faults: Vec<Amendment>,
    },
    /// One steward session for what the deterministic pass could not decide.
    Session(Pass),
    /// The pass's cover and gauges.
    Settle(Pass),
}

impl Action {
    fn effect(&self) -> Effect {
        let key = match self {
            Action::Amend {
                repo, amendment, ..
            } => format!("{NAME}:amend:{repo}:{}", amendment.key),
            Action::Correct { repo, head, .. } => format!("{NAME}:correct:{repo}:{head}"),
            Action::Session(p) => format!("{NAME}:session:{}:{}", p.repo, p.head),
            Action::Settle(p) => format!("{NAME}:settle:{}:{}", p.repo, p.head),
        };
        Effect::Request(Request {
            name: ACT.to_string(),
            key,
            input: serde_json::to_string(self).unwrap_or_default(),
            deadline_ms: ACT_DEADLINE_MS,
        })
    }
}

/// The actions a pass calls for. A pass with no candidate asks for its settle alone.
pub fn actions(pass: &Pass) -> Vec<Action> {
    let item = pass.items.first().cloned().unwrap_or_default();
    let mut out: Vec<Action> = pass
        .amendments
        .iter()
        .filter(|a| a.text.is_some())
        .map(|a| Action::Amend {
            repo: pass.repo.clone(),
            head: pass.head.clone(),
            item: item.clone(),
            amendment: a.clone(),
        })
        .collect();
    if let Some(brief) = &pass.correction {
        out.push(Action::Correct {
            repo: pass.repo.clone(),
            head: pass.head.clone(),
            items: pass.items.clone(),
            brief: brief.clone(),
            faults: pass.corrected.clone(),
        });
    }
    if pass.amendments.iter().any(|a| a.text.is_none()) {
        out.push(Action::Session(pass.clone()));
    }
    out.push(Action::Settle(pass.clone()));
    out
}

fn text(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::Null => None,
        serde_json::Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

fn rows(fact: &str, printed: &str) -> Result<Vec<(String, String, Option<String>)>, String> {
    let listed: Vec<serde_json::Value> =
        serde_json::from_str(printed.trim()).map_err(|e| format!("{fact} unparsed: {e}"))?;
    Ok(listed
        .iter()
        .filter_map(|r| {
            let id = text(&r["bead_id"]).filter(|id| !id.is_empty())?;
            Some((
                id,
                text(&r["state"]).unwrap_or_default(),
                text(&r["tip"]).filter(|t| !t.is_empty()),
            ))
        })
        .collect())
}

/// `event-seq`'s answer: the revision read through, and the keys that moved.
fn seq(fact: &str, printed: &str) -> Result<(u64, Vec<String>), String> {
    let seen: serde_json::Value =
        serde_json::from_str(printed).map_err(|e| format!("{fact} unparsed: {e}"))?;
    let through = seen["seq"]
        .as_u64()
        .ok_or_else(|| format!("{fact}: no seq"))?;
    let keys = seen["keys"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|k| k.as_str().map(str::to_string))
        .collect();
    Ok((through, keys))
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        let text = |words: &[&str]| words.iter().map(|w| Arg::text(w)).collect::<Vec<_>>();
        let mut moved = text(&["event-seq", "--since"]);
        moved.push(Arg::carried("/since", "0")); // not a path: a JSON pointer into the carry
        moved.push(Arg::text("--through"));
        moved.push(Arg::carried("/until", "0")); // not a path: a JSON pointer into the carry
        let mut states = text(&["list", "--bare", "--ids"]);
        states.push(Arg::carried("/ids", "")); // not a path: a JSON pointer into the carry
        Decide {
            asks: vec![
                Ask::read(HEAD, text(&["event-seq", "--head"])),
                Ask::read(MOVED, moved),
                Ask::read(STATES, states),
            ],
        }
    }
}

/// The carry `next` after `carry`, journaled only when what it holds besides the read position
/// changed: any other write moves the head the next read sees.
fn kept(
    carry: &Carry,
    next: Carry,
    mut effects: Vec<Effect>,
    wake: Option<u64>,
) -> Decision<Carry> {
    let journaled = carry.through.is_none()
        || next.seen != carry.seen
        || next.waiting != carry.waiting
        || next.observing != carry.observing;
    if next != *carry && !journaled {
        effects.push(Effect::CarryUnjournaled);
    }
    Decision {
        effects,
        carry: next,
        next_wake_ms: wake,
    }
}

fn observe(rows: &[Row], seen: &BTreeMap<String, String>) -> Effect {
    let asked = Asked {
        landed: rows.to_vec(),
        seen: seen.clone(),
    };
    Effect::Probe(Request {
        name: OBSERVE.to_string(),
        key: String::new(),
        input: serde_json::to_string(&asked).unwrap_or_default(),
        deadline_ms: OBSERVE_DEADLINE_MS,
    })
}

impl Decide {
    fn woke(
        &self,
        input: &Input<'_, Carry, Config>,
        facts: &Facts,
    ) -> Result<Decision<Carry>, String> {
        let carry = input.carried;
        let (through, keys) = match carry.through {
            None => (seq(HEAD, facts.read(HEAD)?)?.0, vec![]),
            Some(_) => seq(MOVED, facts.read(MOVED)?)?,
        };
        let read: BTreeSet<&str> = carry.ids.split(',').filter(|s| !s.is_empty()).collect();
        let landed: Vec<Row> = rows(STATES, facts.read(STATES)?)?
            .into_iter()
            .filter(|(id, state, _)| read.contains(id.as_str()) && state.starts_with("LANDED"))
            .map(|(bead_id, _, tip)| Row { bead_id, tip })
            .collect();
        let mut moved: BTreeSet<String> = carry
            .moved
            .iter()
            .filter(|id| !read.contains(id.as_str()))
            .cloned()
            .collect();
        moved.extend(keys);
        let mut next = Carry {
            through: Some(through),
            moved: moved.into_iter().collect(),
            ..carry.clone()
        };
        let mut effects = vec![];
        if !landed.is_empty() {
            if carry.observing {
                next.waiting.extend(landed);
            } else {
                effects.push(observe(&landed, &carry.seen));
                next.observing = true;
            }
        }
        let next = next.with_reads();
        let wake = (!next.moved.is_empty()).then_some(input.now_ms);
        Ok(kept(carry, next, effects, wake))
    }

    fn looked(&self, input: &Input<'_, Carry, Config>, snap: &Snapshot) -> Decision<Carry> {
        let carry = input.carried;
        let mut next = carry.clone();
        let mut effects: Vec<Effect> = vec![];
        for pass in &snap.passes {
            effects.extend(actions(pass).iter().map(Action::effect));
            next.seen.insert(pass.repo.clone(), pass.head.clone());
        }
        next.observing = false;
        let mut again = std::mem::take(&mut next.waiting);
        again.extend(snap.unreadable.iter().cloned());
        let wake = if again.is_empty() {
            None
        } else if snap.unreadable.is_empty() {
            effects.push(observe(&again, &next.seen));
            next.observing = true;
            None
        } else {
            next.waiting = again;
            None
        };
        let next = next.with_reads();
        let wake = wake.or((!next.moved.is_empty()).then_some(input.now_ms));
        kept(carry, next, effects, wake)
    }

    /// An observe that did not answer: its rows are put again at the next wake.
    fn unanswered(&self, input: &Input<'_, Carry, Config>, asked: &str) -> Decision<Carry> {
        let carry = input.carried;
        let asked: Asked = serde_json::from_str(asked).unwrap_or_default();
        let mut next = carry.clone();
        next.observing = false;
        next.waiting.extend(asked.landed);
        let next = next.with_reads();
        kept(carry, next, vec![], None)
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const ROWS: &'static [decider::Row] = &[
        decider::Row::Field("through"),
        decider::Row::Field("moved"),
        decider::Row::Field("seen"),
        decider::Row::Field("observing"),
        decider::Row::Field("waiting"),
        decider::Row::Field("since"),
        decider::Row::Field("until"),
        decider::Row::Field("ids"),
    ];

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(_: &Values) -> Result<Config, String> {
        Ok(Config)
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        match input.event {
            Event::Answered { asked, outcome } => match (asked.name.as_str(), outcome) {
                (OBSERVE, Outcome::Succeeded(body)) => {
                    match serde_json::from_str::<Snapshot>(body) {
                        Ok(snap) => self.looked(input, &snap),
                        Err(_) => self.unanswered(input, &asked.input),
                    }
                }
                (OBSERVE, _) => self.unanswered(input, &asked.input),
                _ => Decision {
                    effects: vec![],
                    carry: carry.clone(),
                    next_wake_ms: None,
                },
            },
            _ => {
                let woke = input
                    .facts
                    .map_err(str::to_string)
                    .and_then(|f| self.woke(input, f));
                woke.unwrap_or_else(|_| {
                    let next = carry.clone().with_reads();
                    kept(carry, next, vec![], None)
                })
            }
        }
    }
}

#[cfg(test)]
mod tests;
