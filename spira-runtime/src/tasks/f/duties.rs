//! # duties — contract
//!
//! Contract page: `wiki/projects/spira/designs/tasks/duties.md`; its Acceptance is `tests/it/task_duties.rs`.
//!
//! A duty's owner is told once when the fact the duty names becomes true, and nothing while it is not.
//!
//! ## Causes
//!
//! - A `store.changed` naming `lifecycle/<item>` or `duties/<id>`: the row hears the keys, says
//!   them to its own stream as [`MOVED`], and one [`LOOK`] answers for exactly those items and
//!   duties. The wake the engine arms for the same change runs a tick that does nothing.
//! - [`DEADLINE`], the one timer the row arms: for the nearest deadline among the open duties,
//!   re-armed from each look that reads the deadlines.
//! - The boot tick, the restart's catch-up: the one read of every WAITING `item-state` duty and
//!   of every deadline passed, for what changed while the process was stopped.
//!
//! The row has no period and runs on no elapsed time.
//!
//! ## Decide
//!
//! A WAITING duty whose condition is `item-state=<S>` is DUE when its item's lifecycle row is in
//! state `S`. The item's state is read once per item and compared once per distinct
//! (condition, argument) pair; each wake records how many duties it evaluated
//! (`duties.evaluated`) and how many pairs (`duties.pairs`). Conditions other than `item-state`
//! stay WAITING; a duty with none waits for its deadline.
//!
//! At its deadline a duty still open and not marked is marked overdue. Its topic's value becomes
//! OVERDUE and the operator is mailed once. A duty that is DONE or WITHDRAWN has its topic cleared.
//!
//! ## Act
//!
//! | Effect | Class | Does |
//! |---|---|---|
//! | `duties.look` | store | reads the items and duties named, or the catch-up, or the deadlines passed |
//! | `duties.mark-due` | store | `spira-lc mark-duty <id> --as due` |
//! | `duties.mark-overdue` | store | `spira-lc mark-duty <id> --as overdue`, then one operator mail if it moved |
//! //!
//! `watch.publish` (shared) sets or clears `duty/<owner>/<id>`. A mark the machine refuses (the duty moved first) changes nothing and publishes nothing.

use std::collections::BTreeSet;

use runtime::event::*;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spira_store::lc_call::LcClient;

use crate::watch_topics::{key, Change};
use crate::watchers::{answered_spec, WATCH_PUBLISH};

pub const NAME: &str = "duties";
pub const STREAM: &str = "task.duties";
pub const TICK: EventKindTag = "duties.tick";
pub const MOVED: EventKindTag = "duties.moved";
pub const DEADLINE: EventKindTag = "duties.deadline";
pub const LOOK: &str = "duties.look";
pub const MARK_DUE: &str = "duties.mark-due";
pub const MARK_OVERDUE: &str = "duties.mark-overdue";
pub const EFFECTS: &[&str] = &[LOOK, MARK_DUE, MARK_OVERDUE, WATCH_PUBLISH];
pub const READS: &[&str] = &["lifecycle/", "duties/"];

const BOOT: &str = "boot";
const CHANGED: &str = "changed";
const LOOK_DEADLINE_MS: u64 = 30_000;
const ACT_DEADLINE_MS: u64 = 15_000;
const PUBLISH_DEADLINE_MS: u64 = 10_000;
const LIFECYCLE: &str = "lifecycle/";
const DUTIES: &str = "duties/";
/// The most duties one read of the deadlines marks overdue; the rest follow on the next look.
const OVERDUE_BATCH: usize = 200;
const PAGE: usize = 500;
pub const OPERATOR_FROM: &str = "Duties <duties@spira>";

/// A duty as `spira-lc` answers it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Duty {
    pub duty_id: String,
    pub owner: String,
    pub item: Option<String>,
    pub condition: Option<String>,
    /// Epoch seconds.
    pub deadline: i64,
    pub text: String,
    pub state: String,
    pub overdue: bool,
    pub version: u64,
}

impl Duty {
    /// The `item-state` argument of a duty waiting on its item's state.
    fn item_state(&self) -> Option<&str> {
        if self.state != "WAITING" {
            return None;
        }
        self.condition.as_deref()?.strip_prefix("item-state=")
    }

    fn closed(&self) -> bool {
        self.state == "DONE" || self.state == "WITHDRAWN"
    }

    fn topic_value(&self, state: &str) -> Value {
        json!({ "state": state, "item": self.item, "deadline": self.deadline, "text": self.text })
    }
}

/// What [`LOOK`] is asked for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    /// Items whose lifecycle row moved.
    pub items: Vec<String>,
    /// Duties added or changed.
    pub duties: Vec<String>,
    /// Read the deadlines: the epoch second the duties overdue are counted at.
    pub now: Option<i64>,
    /// Read every WAITING `item-state` duty: the restart's catch-up.
    pub catch_up: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ItemLook {
    pub item: String,
    /// The lifecycle state, when a duty is waiting on the item.
    pub state: Option<String>,
    /// The WAITING `item-state` duties on it.
    pub waiting: Vec<Duty>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DutyLook {
    pub duty: Duty,
    /// The lifecycle state of the item of a duty waiting on it.
    pub item_state: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Looked {
    pub items: Vec<ItemLook>,
    pub duties: Vec<DutyLook>,
    /// Duties open, not yet marked, whose deadline has passed.
    pub overdue: Vec<Duty>,
    /// The nearest deadline not yet passed, when the look read the deadlines.
    pub next_deadline: Option<i64>,
}

/// What [`MOVED`] carries.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Moved {
    pub items: Vec<String>,
    pub duties: Vec<String>,
}

/// What a mark answers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Marked {
    pub moved: bool,
    pub duty: Duty,
}

pub struct Duties;

/// The items and duties a change's moved keys name.
pub fn moved_by(keys: &[String], unmoved: &[String]) -> Moved {
    let mut moved = Moved::default();
    for k in keys.iter().filter(|k| !unmoved.contains(k)) {
        if let Some(item) = k.strip_prefix(LIFECYCLE).filter(|i| !i.is_empty() && !i.contains('/')) {
            moved.items.push(item.to_string());
        } else if let Some(id) = k.strip_prefix(DUTIES).filter(|i| !i.is_empty() && !i.contains('/')) {
            moved.duties.push(id.to_string());
        }
    }
    moved
}

fn spec(name: &str, key: String, input: &impl Serialize, deadline_ms: u64) -> EffectSpec {
    EffectSpec::keyed(name, key, serde_json::to_string(input).unwrap_or_default(), deadline_ms)
}

fn publish(duty: &Duty, value: Option<Value>, at: u64) -> Command {
    let prefix = format!("duty/{}", duty.owner);
    let mut change: Change<Value> = Change { prefix: prefix.clone(), set: Default::default(), clear: vec![], seq: duty.version, event: None };
    match value {
        Some(v) => drop(change.set.insert(duty.duty_id.clone(), v)),
        None => change.clear.push(duty.duty_id.clone()),
    }
    let input = serde_json::to_string(&change).unwrap_or_default();
    Command::Effect(EffectSpec::keyed(WATCH_PUBLISH, key(&prefix, &input, at), input, PUBLISH_DEADLINE_MS))
}

#[derive(Default)]
struct Plan {
    cmds: Vec<Command>,
    marked: BTreeSet<String>,
    evaluated: BTreeSet<String>,
    pairs: BTreeSet<(String, String)>,
}

impl Plan {
    fn evaluate(&mut self, d: &Duty, want: &str, holds: bool) {
        self.evaluated.insert(d.duty_id.clone());
        self.pairs.insert((d.item.clone().unwrap_or_default(), want.to_string()));
        if holds && self.marked.insert(d.duty_id.clone()) {
            self.cmds.push(Command::Effect(spec(MARK_DUE, format!("{NAME}/{}/due/{}", d.duty_id, d.version), d, ACT_DEADLINE_MS)));
        }
    }
}

/// What a look calls for: the marks, the topics to clear, the timer, and how many duties and
/// distinct (item, argument) pairs it evaluated.
pub fn decide(looked: &Looked, at: u64) -> (Vec<Command>, usize, usize) {
    let mut plan = Plan::default();
    for i in &looked.items {
        for d in &i.waiting {
            if let Some(want) = d.item_state() {
                plan.evaluate(d, want, i.state.as_deref() == Some(want));
            }
        }
    }
    for l in &looked.duties {
        match (l.duty.closed(), l.duty.item_state()) {
            (true, _) => plan.cmds.push(publish(&l.duty, None, at)),
            (false, Some(want)) => plan.evaluate(&l.duty, want, l.item_state.as_deref() == Some(want)),
            _ => {}
        }
    }
    for d in &looked.overdue {
        plan.cmds.push(Command::Effect(spec(MARK_OVERDUE, format!("{NAME}/{}/overdue/{}", d.duty_id, d.version), d, ACT_DEADLINE_MS)));
    }
    if let Some(next) = looked.next_deadline {
        plan.cmds.push(Command::Timer { at: (next.max(0) as u64 * 1000).max(at + 1000), kind: EventKind::new(DEADLINE, "") });
    }
    (plan.cmds, plan.evaluated.len(), plan.pairs.len())
}

impl Duties {
    pub fn registration(self) -> Registration {
        Registration::new(NAME, self)
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("duties/boot", STREAM, EventKind::new(TICK, BOOT))
    }
}

impl Handler for Duties {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, STORE_CHANGED, MOVED, DEADLINE, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        let look = |look: Look| vec![Command::Probe(spec(LOOK, format!("{NAME}/look/{}", ev.id.0), &look, LOOK_DEADLINE_MS))];
        match ev.kind.tag.as_str() {
            TICK if ev.stream.0 == STREAM && ev.kind.body == BOOT => {
                let mut cmds = look(Look { now: Some((ev.at / 1000) as i64), catch_up: true, ..Look::default() });
                cmds.push(Command::Timer { at: ev.at, kind: EventKind::new(TICK, CHANGED) });
                cmds
            }
            STORE_CHANGED => {
                let Some(change) = StoreChanged::parse(&ev.kind.body) else { return vec![] };
                let moved = moved_by(&change.keys, &change.unmoved);
                if moved.items.is_empty() && moved.duties.is_empty() {
                    return vec![];
                }
                vec![Command::EmitTo { stream: StreamKey(STREAM.into()), kind: EventKind::new(MOVED, &serde_json::to_string(&moved).unwrap_or_default()) }]
            }
            MOVED if ev.stream.0 == STREAM => {
                let Ok(moved) = serde_json::from_str::<Moved>(&ev.kind.body) else { return vec![] };
                look(Look { items: moved.items, duties: moved.duties, now: None, catch_up: false })
            }
            DEADLINE if ev.stream.0 == STREAM => look(Look { now: Some((ev.at / 1000) as i64), ..Look::default() }),
            EFFECT_SUCCEEDED => {
                let Some(asked) = answered_spec(view, ev).filter(|s| s.name == LOOK || s.name == MARK_DUE || s.name == MARK_OVERDUE) else { return vec![] };
                if asked.name == LOOK {
                    let Ok(looked) = serde_json::from_str::<Looked>(&ev.kind.body) else { return vec![] };
                    let (cmds, evaluated, pairs) = decide(&looked, ev.at);
                    ctx.event().set("duties.evaluated", evaluated);
                    ctx.event().set("duties.pairs", pairs);
                    return cmds;
                }
                let Ok(marked) = serde_json::from_str::<Marked>(&ev.kind.body) else { return vec![] };
                if !marked.moved {
                    return vec![];
                }
                vec![publish(&marked.duty, Some(marked.duty.topic_value(if asked.name == MARK_DUE { "DUE" } else { "OVERDUE" })), ev.at)]
            }
            _ => vec![],
        }
    }
}

fn answer(lc: &LcClient, argv: &[&str]) -> Result<Value, String> {
    let out = lc.answer(argv).map_err(|e| format!("{}: {e}", argv.join(" ")))?;
    serde_json::from_str(&out).map_err(|e| format!("{}: {e}", argv.join(" ")))
}

fn duties_of(v: &Value) -> Vec<Duty> {
    v["duties"].as_array().into_iter().flatten().filter_map(|d| serde_json::from_value(d.clone()).ok()).collect()
}

fn lifecycle_state(lc: &LcClient, item: &str) -> Result<Option<String>, String> {
    let shown = answer(lc, &["show", item])?;
    Ok(shown["bead"]["state"].as_str().map(str::to_string))
}

fn waiting_on(lc: &LcClient, item: &str) -> Result<ItemLook, String> {
    let listed = answer(lc, &["list-duties", "--item", item, "--state", "WAITING", "--limit", &PAGE.to_string()])?;
    let waiting: Vec<Duty> = duties_of(&listed).into_iter().filter(|d| d.item_state().is_some()).collect();
    let state = if waiting.is_empty() { None } else { lifecycle_state(lc, item)? };
    Ok(ItemLook { item: item.to_string(), state, waiting })
}

/// The runner of [`LOOK`].
pub fn look(lc: &LcClient, input: &str) -> Result<String, String> {
    let ask: Look = serde_json::from_str(input).map_err(|e| format!("{LOOK}: bad input: {e}"))?;
    let mut out = Looked::default();
    let mut items: BTreeSet<String> = ask.items.iter().cloned().collect();
    if ask.catch_up {
        let mut after: Option<String> = None;
        loop {
            let mut argv = vec!["list-duties", "--state", "WAITING", "--limit", "500"];
            if let Some(a) = after.as_deref() {
                argv.extend(["--after", a]);
            }
            let page = answer(lc, &argv)?;
            items.extend(duties_of(&page).into_iter().filter(|d| d.item_state().is_some()).filter_map(|d| d.item));
            match page["next"].as_str() {
                Some(next) => after = Some(next.to_string()),
                None => break,
            }
        }
    }
    for item in &items {
        let l = waiting_on(lc, item)?;
        if !l.waiting.is_empty() {
            out.items.push(l);
        }
    }
    for id in ask.duties.iter().collect::<BTreeSet<_>>() {
        let shown = answer(lc, &["show-duty", id]);
        let Ok(shown) = shown else { continue };
        let Ok(duty) = serde_json::from_value::<Duty>(shown) else { continue };
        let item_state = match (duty.item_state(), duty.item.as_deref()) {
            (Some(_), Some(item)) => lifecycle_state(lc, item)?,
            _ => None,
        };
        out.duties.push(DutyLook { duty, item_state });
    }
    if let Some(now) = ask.now {
        let listed = answer(lc, &["duty-deadlines", "--limit", &(OVERDUE_BATCH + 1).to_string()])?;
        let all = duties_of(&listed);
        let (passed, ahead): (Vec<Duty>, Vec<Duty>) = all.into_iter().partition(|d| d.deadline <= now);
        out.next_deadline = if passed.len() > OVERDUE_BATCH { Some(now) } else { ahead.first().map(|d| d.deadline) };
        out.overdue = passed.into_iter().take(OVERDUE_BATCH).collect();
    } else if !ask.duties.is_empty() {
        let listed = answer(lc, &["duty-deadlines", "--limit", "1"])?;
        out.next_deadline = duties_of(&listed).first().map(|d| d.deadline);
    }
    serde_json::to_string(&out).map_err(|e| e.to_string())
}

/// The runner of [`MARK_DUE`]: the duty as the machine now holds it, and whether this call moved it.
pub fn mark_due(lc: &LcClient, input: &str) -> Result<String, String> {
    mark(lc, input, "due").map(|(m, _)| m)
}

/// The mail the operator is sent for a duty gone overdue.
pub fn overdue_mail(d: &Duty) -> (String, String) {
    let item = d.item.as_deref().map(|i| format!(" on {i}")).unwrap_or_default();
    (format!("Duty overdue: {}{item}", d.duty_id), format!("{} owes: {}\nDeadline passed (epoch {}); state {}.\n", d.owner, d.text, d.deadline, d.state))
}

/// The runner of [`MARK_OVERDUE`]: `send` is the operator mail, sent only when this call moved the duty.
pub fn mark_overdue(lc: &LcClient, input: &str, send: &dyn Fn(&str, &str) -> Result<String, String>) -> Result<String, String> {
    let (answered, moved) = mark(lc, input, "overdue")?;
    if moved {
        let marked: Marked = serde_json::from_str(&answered).map_err(|e| e.to_string())?;
        let (subject, body) = overdue_mail(&marked.duty);
        send(&subject, &body).map_err(|e| format!("{} is marked overdue; its mail failed: {e}", marked.duty.duty_id))?;
    }
    Ok(answered)
}

fn mark(lc: &LcClient, input: &str, as_: &str) -> Result<(String, bool), String> {
    let duty: Duty = serde_json::from_str(input).map_err(|e| format!("bad input: {e}"))?;
    let reply = lc.call(&["mark-duty", &duty.duty_id, "--as", as_]).map_err(|e| format!("mark-duty {}: {e}", duty.duty_id))?;
    let (moved, row) = match reply.code {
        0 => (true, serde_json::from_str::<Duty>(&reply.out).map_err(|e| e.to_string())?),
        spira_store::lc_call::REFUSED => (false, duty),
        _ => return Err(format!("mark-duty {}: {}", duty.duty_id, reply.why())),
    };
    Ok((serde_json::to_string(&Marked { moved, duty: row }).map_err(|e| e.to_string())?, moved))
}
