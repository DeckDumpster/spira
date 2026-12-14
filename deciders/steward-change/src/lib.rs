//! STEWARD CHANGE: a submitted tip its repository's brief selects gets a steward pass, at submit
//! and beside the gate. A tip with no verdict by the pass's deadline is one retained condition on
//! `watch/steward-change/<item>`; it stays out of landing, which the landing paths hold. An
//! express, operator-filed or hand-landed item is read after it lands, and every selected landing is recorded
//! with whether it had captures. A tip that could not be read is said only once every read of it
//! has failed for the reconciler grace and its deadline has passed.
//!
//! A woken turn is given the in-flight rows, what moved in the store since the revision it read
//! through, and the states of the ids it carried from its last turn. It asks the observe
//! (`steward-change.observe`, a request the row's runner answers from git, the brief at each tip,
//! the item's content and steward facts, and the captures on disk) about the in-flight rows and
//! the landed ones; the answer decides the passes to file and the landings to record
//! (`steward-change.act`) and what is held.

use std::collections::{BTreeMap, BTreeSet};

use conditions::{resend, Change, Standing, Watching};
use decider::{
    Arg, Ask, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request, Values, PUBLISH,
};
use serde::{Deserialize, Serialize};

pub use crate::row_hysteresis::GRACE_KEY;

pub const NAME: &str = "steward-change";
pub const STREAM: &str = "watch.steward-change";
pub const TICK: &str = "steward-change.tick";
pub const STATE: &str = "steward-change.state";
pub const OBSERVE: &str = "steward-change.observe";
pub const ACT: &str = "steward-change.act";
pub const DEADLINE_KEY: &str = "SPIRA_STEWARD_DEADLINE_SECS";
/// The shortest gap between passes.
pub const CADENCE_MS: u64 = 60_000;
/// The states whose tip the steward is owed on.
pub const IN_FLIGHT: [&str; 3] = ["SUBMITTED", "CERTIFIED", "IN_DELIVERY"];

const OBSERVE_DEADLINE_MS: u64 = 120_000;
const ACT_DEADLINE_MS: u64 = 300_000;
/// The most revisions one read of what moved covers, as the store's other readers take.
pub const EVENT_SEQ_SPAN: u64 = 10_000;
const HEAD: &str = "head";
const MOVED: &str = "moved";
const FLYING: &str = "flying";
const STATES: &str = "states";

/// `SPIRA_STEWARD_DEADLINE_SECS` is read by the observe, which dates each item's deadline.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// How long every read of a tip must have failed before the row says so.
    pub grace_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    /// The store revision read through; `None` before the first pass.
    pub through: Option<u64>,
    /// `<item> <tip>` pairs the brief does not select, so their trees are read once.
    pub unselected: Vec<String>,
    /// Landed items still owed a pass or a record.
    pub owing: Vec<String>,
    pub watch: Watching,
    /// When the first of the unbroken run of failed reads of each `<item> <tip>` was answered.
    pub unread_since: BTreeMap<String, u64>,
    /// Ids that moved since the revision read through whose state is not read yet.
    pub moved: Vec<String>,
    /// The next turn's reads as the scheduler takes them: what moved from `since` to `until`,
    /// and the states of `ids` (the moved and the owing).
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
        let ids: BTreeSet<&String> = self.moved.iter().chain(&self.owing).collect();
        self.ids = ids
            .into_iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(",");
        self
    }
}

/// A row the observe is asked about: in flight, or landed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Row {
    pub bead_id: String,
    pub state: String,
    pub tip: Option<String>,
    /// When the row entered its state, epoch seconds.
    pub since: Option<i64>,
    pub express: bool,
}

/// What the observe is asked: the rows in flight, the landed rows among what moved or is owed,
/// and the pairs already known unselected. What the row has published rides beside them, as
/// [`conditions::asked_with`] puts it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Asked {
    pub flying: Vec<Row>,
    pub landed: Vec<Row>,
    pub unselected: Vec<String>,
}

/// One tip the steward is owed on, or one selected landing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Item {
    pub id: String,
    pub tip: String,
    pub base: String,
    pub repo: String,
    pub title: String,
    pub external_ref: String,
    pub priority: u8,
    /// When the tip was submitted.
    pub ready_ms: u64,
    pub due_ms: u64,
    pub pass: Option<String>,
    pub judged: bool,
    pub express: bool,
    pub landed: bool,
    /// A landed item that is read after it lands.
    pub read_after: bool,
    pub recorded: bool,
    pub captures: bool,
}

impl Item {
    /// Lands without waiting on a verdict, and is read after it lands.
    fn unheld(&self) -> bool {
        self.express || drafts::issue::trusted_ref(&self.external_ref)
    }

    fn wants_pass(&self) -> bool {
        let owed = if self.landed {
            self.read_after
        } else {
            !self.unheld()
        };
        owed && self.pass.is_none() && !self.judged
    }

    fn held(&self) -> bool {
        !self.landed && !self.unheld() && !self.judged
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub items: Vec<Item>,
    pub unselected: Vec<String>,
    /// Candidates whose read failed.
    pub unreadable: Vec<String>,
    /// The in-flight ones among them, whose deadline still runs: a verdict may be owed.
    pub blind: Vec<Blind>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Blind {
    pub id: String,
    pub tip: String,
    pub due_ms: u64,
    /// Why the read failed.
    pub error: String,
}

impl Blind {
    fn pair(&self) -> String {
        format!("{} {}", self.id, self.tip)
    }

    /// When the failing read may first be said: its deadline passed and its grace run out.
    fn say_ms(&self, unread_since: &BTreeMap<String, u64>, grace_ms: u64) -> u64 {
        unread_since.get(&self.pair()).map_or(self.due_ms, |since| {
            self.due_ms.max(since.saturating_add(grace_ms))
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    Dispatch(Item),
    Landed(Item),
}

/// A title or error as the line shows it: a bare priority word in it would be read as the line's level.
fn plain(title: &str) -> String {
    title
        .split_whitespace()
        .map(|w| match w {
            "P0" | "P1" | "P2" | "P3" => "P-",
            w => w,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn overdue(i: &Item) -> String {
    let pass = i.pass.as_deref().unwrap_or("none filed");
    format!(
        "Item {} \"{}\" P{} — OVERDUE: no steward verdict on tip {} by the pass's deadline (pass {pass}); it stays out of landing",
        i.id,
        plain(&i.title),
        i.priority,
        i.tip
    )
}

fn unread(b: &Blind) -> String {
    format!(
        "Item {} — whether it owes a steward verdict is not known: tip {} could not be read: {}",
        b.id,
        b.tip,
        plain(&b.error)
    )
}

/// The carry after `snap`, what is to be done about it, and the condition effect if one moved.
fn judged(
    carry: &Carry,
    snap: &Snapshot,
    now_ms: u64,
    grace_ms: u64,
) -> (Carry, Vec<Action>, Option<Change>) {
    let mut next = carry.clone();
    next.unselected = snap.unselected.clone();
    next.unread_since = snap
        .blind
        .iter()
        .map(|b| {
            let pair = b.pair();
            let since = carry.unread_since.get(&pair).copied().unwrap_or(now_ms);
            (pair, since)
        })
        .collect();
    let mut actions = Vec::new();
    let mut owing: Vec<String> = Vec::new();
    for item in &snap.items {
        let wants_pass = item.wants_pass();
        if wants_pass {
            actions.push(Action::Dispatch(item.clone()));
        }
        if item.landed {
            if !item.recorded {
                actions.push(Action::Landed(item.clone()));
            }
            if wants_pass || !item.recorded {
                owing.push(item.id.clone());
            }
        }
    }
    owing.extend(
        snap.unreadable
            .iter()
            .filter(|id| carry.watch.find(id, id).is_none())
            .cloned(),
    );
    next.owing = owing;
    let mut held: Vec<Standing> = snap
        .items
        .iter()
        .filter(|i| i.held() && now_ms >= i.due_ms)
        .map(|i| Standing {
            id: i.id.clone(),
            subject: i.id.clone(),
            line: overdue(i),
        })
        .collect();
    held.extend(snap.unreadable.iter().filter_map(|id| {
        carry.watch.find(id, id).cloned().or_else(|| {
            let b = snap.blind.iter().find(|b| &b.id == id)?;
            (now_ms >= b.say_ms(&next.unread_since, grace_ms)).then(|| Standing {
                id: id.clone(),
                subject: id.clone(),
                line: unread(b),
            })
        })
    }));
    let change = next.watch.pass(NAME, held, now_ms);
    (next, actions, change)
}

/// The text of `v` as `spira-lc list` prints a column: a string, or any other scalar's JSON.
fn text(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::Null => None,
        serde_json::Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

fn rows(fact: &str, printed: &str) -> Result<Vec<Row>, String> {
    let listed: Vec<serde_json::Value> =
        serde_json::from_str(printed.trim()).map_err(|e| format!("{fact} unparsed: {e}"))?;
    listed
        .iter()
        .filter_map(|r| {
            let id = text(&r["bead_id"]).filter(|id| !id.is_empty())?;
            let express = match text(&r["express"]).as_deref() {
                None | Some("" | "0" | "false") => Ok(false),
                Some("1" | "true") => Ok(true),
                Some(x) => Err(format!("{fact}: {id}: express is not a flag: {x:?}")),
            };
            Some(express.map(|express| Row {
                state: text(&r["state"]).unwrap_or_default(),
                tip: text(&r["tip"]).filter(|t| !t.is_empty()),
                since: text(&r["since"]).and_then(|s| s.trim().parse().ok()),
                express,
                bead_id: id,
            }))
        })
        .collect()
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

fn request(name: &str, key: String, input: String, deadline_ms: u64) -> Request {
    Request {
        name: name.to_string(),
        key,
        input,
        deadline_ms,
    }
}

impl Action {
    fn effect(&self) -> Effect {
        let (what, item) = match self {
            Action::Dispatch(item) => ("pass", item),
            Action::Landed(item) => ("landed", item),
        };
        Effect::Request(request(
            ACT,
            format!("{NAME}:{what}:{}:{}", item.id, item.tip),
            serde_json::to_string(self).unwrap_or_default(),
            ACT_DEADLINE_MS,
        ))
    }
}

/// A turn that read nothing has spent the wake it was called on: the grace ends still ahead are
/// armed again, and one already passed is not.
fn grace_wake(carry: &Carry, now_ms: u64, grace_ms: u64) -> Option<u64> {
    carry
        .unread_since
        .values()
        .map(|since| since.saturating_add(grace_ms))
        .filter(|end| *end > now_ms)
        .min()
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
                Ask::read(FLYING, text(&["list", "--state", &IN_FLIGHT.join(",")])),
                Ask::read(STATES, states),
            ],
        }
    }
}

/// The carry `next` after `carry`, journaled only when something is owed or held: any other write
/// moves the head the next read sees.
fn kept(
    carry: &Carry,
    next: Carry,
    mut effects: Vec<Effect>,
    wake: Option<u64>,
) -> Decision<Carry> {
    let journaled =
        carry.through.is_none() || next.watch != carry.watch || next.owing != carry.owing;
    if next != *carry && !journaled {
        effects.push(Effect::CarryUnjournaled);
    }
    Decision {
        effects,
        carry: next,
        next_wake_ms: wake,
    }
}

impl Decide {
    /// A woken turn: what moved, and the observe asked about the rows the facts name.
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
        let flying = rows(FLYING, facts.read(FLYING)?)?;
        let in_flight: BTreeSet<&str> = flying.iter().map(|r| r.bead_id.as_str()).collect();
        let read: BTreeSet<&str> = carry.ids.split(',').filter(|s| !s.is_empty()).collect();
        let landed: Vec<Row> = rows(STATES, facts.read(STATES)?)?
            .into_iter()
            .filter(|r| {
                read.contains(r.bead_id.as_str()) && !in_flight.contains(r.bead_id.as_str())
            })
            .filter(|r| r.state.starts_with("LANDED"))
            .collect();
        let mut moved: BTreeSet<String> = carry
            .moved
            .iter()
            .filter(|id| !read.contains(id.as_str()))
            .cloned()
            .collect();
        moved.extend(keys);
        moved.retain(|id| !in_flight.contains(id.as_str()));
        let next = Carry {
            through: Some(through),
            moved: moved.into_iter().collect(),
            ..carry.clone()
        }
        .with_reads();
        let asked = Asked {
            flying: flying.into_iter().filter(|r| r.tip.is_some()).collect(),
            landed,
            unselected: carry.unselected.clone(),
        };
        let observe = Effect::Probe(request(
            OBSERVE,
            String::new(),
            conditions::asked_with(
                serde_json::to_value(&asked).unwrap_or_default(),
                NAME,
                &carry.watch.published,
            ),
            OBSERVE_DEADLINE_MS,
        ));
        let wake = (!next.moved.is_empty()).then_some(input.now_ms);
        Ok(kept(carry, next, vec![observe], wake))
    }

    fn looked(&self, input: &Input<'_, Carry, Config>, snap: &Snapshot) -> Decision<Carry> {
        let (carry, now) = (input.carried, input.now_ms);
        let grace_ms = input.config.grace_ms;
        let (next, actions, change) = judged(carry, snap, now, grace_ms);
        let next = next.with_reads();
        let mut effects: Vec<Effect> = actions.iter().map(Action::effect).collect();
        effects.extend(change.map(Effect::Publish));
        // Neither a steward that never runs nor a store that stays down changes anything in the
        // store, so the deadline and the grace's end are their own wakes.
        let due = snap
            .items
            .iter()
            .filter(|i| i.held())
            .map(|i| i.due_ms)
            .chain(
                snap.blind
                    .iter()
                    .map(|b| b.say_ms(&next.unread_since, grace_ms)),
            )
            .filter(|due| *due > now)
            .chain((!next.moved.is_empty()).then_some(now))
            .min();
        kept(carry, next, effects, due)
    }

    /// An observe that did not answer: the landed rows it was asked about are read again.
    fn unanswered(&self, input: &Input<'_, Carry, Config>, asked: &str) -> Decision<Carry> {
        let carry = input.carried;
        let asked: Asked = serde_json::from_str(asked).unwrap_or_default();
        let mut moved: BTreeSet<String> = carry.moved.iter().cloned().collect();
        moved.extend(asked.landed.into_iter().map(|r| r.bead_id));
        let next = Carry {
            moved: moved.into_iter().collect(),
            ..carry.clone()
        }
        .with_reads();
        let wake = grace_wake(carry, input.now_ms, input.config.grace_ms);
        kept(carry, next, vec![], wake)
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const ROWS: &'static [decider::Row] = &[
        decider::Row::Field("through"),
        decider::Row::Field("unselected"),
        decider::Row::Field("owing"),
        decider::Row::Field("watch"),
        decider::Row::Map("unread_since"),
        decider::Row::Field("moved"),
        decider::Row::Field("since"),
        decider::Row::Field("until"),
        decider::Row::Field("ids"),
    ];

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let grace_ms = values
            .positive::<u64>(GRACE_KEY)?
            .checked_mul(1000)
            .ok_or_else(|| format!("{GRACE_KEY} is too large"))?;
        Ok(Config { grace_ms })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        let Event::Answered { asked, outcome } = input.event else {
            let woke = input
                .facts
                .map_err(str::to_string)
                .and_then(|f| self.woke(input, f));
            return woke.unwrap_or_else(|_| {
                let next = carry.clone().with_reads();
                let wake = grace_wake(carry, input.now_ms, input.config.grace_ms);
                kept(carry, next, vec![], wake)
            });
        };
        match (asked.name.as_str(), outcome) {
            (
                PUBLISH,
                Outcome::TimedOut {
                    lost_at_restart: true,
                },
            ) => Decision {
                effects: serde_json::from_str(&asked.input)
                    .ok()
                    .and_then(|lost| resend(&lost, &carry.watch.published))
                    .map(Effect::Publish)
                    .into_iter()
                    .collect(),
                carry: carry.clone(),
                next_wake_ms: None,
            },
            (OBSERVE, Outcome::Succeeded(body)) => match serde_json::from_str::<Snapshot>(body) {
                Ok(snap) => self.looked(input, &snap),
                Err(_) => Decision {
                    effects: vec![],
                    carry: carry.clone(),
                    next_wake_ms: grace_wake(carry, input.now_ms, input.config.grace_ms),
                },
            },
            (OBSERVE, _) => self.unanswered(input, &asked.input),
            _ => Decision {
                effects: vec![],
                carry: carry.clone(),
                next_wake_ms: None,
            },
        }
    }
}

#[cfg(test)]
mod tests;
