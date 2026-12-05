//! # duties — contract
//!
//! Contract page: `wiki/projects/spira/designs/tasks/duties.md`; its acceptance is `tests/it/task_duties.rs`.
//!
//! Tells a duty's owner once when the fact the duty names becomes true: a WAITING `item-state=<S>`
//! duty is DUE when its item's lifecycle row is in `S`, and is published retained on
//! `duty/<owner>/<id>`. At its deadline a duty still open is marked overdue, its topic says
//! OVERDUE, and the operator is mailed once. A DONE or WITHDRAWN duty's topic is cleared.
//!
//! Causes: a change under `lifecycle/` or `duties/`, whose run is delivered the keys that moved
//! (`Wake::keys`); the one [`DEADLINE`] timer, armed for the nearest deadline. A run delivered no
//! key (the first tick of a process, or a change the watch missed) reads every WAITING
//! `item-state` duty once. No period.
//!
//! | Effect | Class | Does |
//! |---|---|---|
//! | `duties.look` | store | reads the items and duties named, the catch-up, or the deadlines passed |
//! | `duties.mark-due` | store | `spira-lc mark-duty <id> --as due` |
//! | `duties.mark-overdue` | store | `spira-lc mark-duty <id> --as overdue` |
//! | `duties.mail` | host | one operator mail for a duty that moved to overdue |
//!
//! `watch.publish` (shared) sets or clears the topic. A mark the machine refuses changes nothing.

use std::collections::BTreeSet;

use runtime::engine::{STORE_KEYS_OVERFLOW, STORE_KEY_PREFIX};
use runtime::event::*;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spira_store::lc_call::LcClient;

use crate::watch_topics::{key, Change};
use crate::watchers::{answered_spec, WATCH_PUBLISH};

pub const NAME: &str = "duties";
pub const STREAM: &str = "task.duties";
pub const TICK: EventKindTag = "duties.tick";
pub const DEADLINE: EventKindTag = "duties.deadline";
pub const LOOK: &str = "duties.look";
pub const MARK_DUE: &str = "duties.mark-due";
pub const MARK_OVERDUE: &str = "duties.mark-overdue";
pub const MAIL: &str = "duties.mail";
pub const EFFECTS: &[&str] = &[LOOK, MARK_DUE, MARK_OVERDUE, MAIL, WATCH_PUBLISH];
pub const READS: &[&str] = &["lifecycle/", "duties/"];

/// What `spira-lc show` reads for the item a waiting duty names; the task decides from its lifecycle row alone.
pub const LOOKS: &[&str] = &["deliveries/", "locks/lifecycle/", "readiness/"];

const BOOT: &str = "boot";
const LOOK_DEADLINE_MS: u64 = 30_000;
const ACT_DEADLINE_MS: u64 = 15_000;
const PUBLISH_DEADLINE_MS: u64 = 10_000;
const LIFECYCLE: &str = "lifecycle/";
const DUTIES: &str = "duties/";
/// The most duties one read of the deadlines marks overdue; the rest follow on the next look.
const OVERDUE_BATCH: usize = 200;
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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Marked {
    pub moved: bool,
    pub duty: Duty,
}

pub struct Duties;

/// The items and duties the delivered keys name; a key of another shape names none.
pub fn moved_by(delivered: &[String]) -> Look {
    let mut look = Look::default();
    for k in delivered.iter().filter_map(|d| d.strip_prefix(STORE_KEY_PREFIX)) {
        if let Some(item) = k.strip_prefix(LIFECYCLE).filter(|i| !i.is_empty() && !i.contains('/')) {
            look.items.push(item.to_string());
        } else if let Some(id) = k.strip_prefix(DUTIES).filter(|i| !i.is_empty() && !i.contains('/')) {
            look.duties.push(id.to_string());
        }
    }
    look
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
        &[TICK, DEADLINE, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        let look = |look: Look| vec![Command::Probe(spec(LOOK, format!("{NAME}/look/{}", ev.id.0), &look, LOOK_DEADLINE_MS))];
        let now = Some((ev.at / 1000) as i64);
        match ev.kind.tag.as_str() {
            TICK if ev.stream.0 == STREAM => {
                let heard = ctx.delivered().iter().any(|d| d.starts_with(STORE_KEY_PREFIX));
                if !heard || ctx.delivered().iter().any(|d| d == STORE_KEYS_OVERFLOW) {
                    return look(Look { now, catch_up: true, ..Look::default() });
                }
                let moved = moved_by(ctx.delivered());
                if moved.items.is_empty() && moved.duties.is_empty() {
                    return vec![];
                }
                look(moved)
            }
            DEADLINE if ev.stream.0 == STREAM => look(Look { now, ..Look::default() }),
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
                if asked.name == MARK_DUE {
                    return vec![publish(&marked.duty, Some(marked.duty.topic_value("DUE")), ev.at)];
                }
                vec![publish(&marked.duty, Some(marked.duty.topic_value("OVERDUE")), ev.at), Command::Effect(spec(MAIL, format!("{NAME}/{}/mail", marked.duty.duty_id), &marked.duty, ACT_DEADLINE_MS))]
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
    let shown = answer(lc, &["show", item])?; // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
    Ok(shown["bead"]["state"].as_str().map(str::to_string))
}

fn waiting_on(lc: &LcClient, item: &str) -> Result<ItemLook, String> {
    let mut waiting = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let mut argv = vec!["list-duties", "--item", item, "--state", "WAITING", "--limit", "500"];
        argv.extend(after.as_deref().into_iter().flat_map(|a| ["--after", a]));
        let page = answer(lc, &argv)?;
        waiting.extend(duties_of(&page).into_iter().filter(|d| d.item_state().is_some()));
        match page["next"].as_str() {
            Some(next) => after = Some(next.to_string()),
            None => break,
        }
    }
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
    mark(lc, input, "due")
}

/// The runner of [`MARK_OVERDUE`].
pub fn mark_overdue(lc: &LcClient, input: &str) -> Result<String, String> {
    mark(lc, input, "overdue")
}

/// The runner of [`MAIL`]: `send` is the operator mail.
pub fn mail(input: &str, send: &dyn Fn(&str, &str) -> Result<String, String>) -> Result<String, String> {
    let d: Duty = serde_json::from_str(input).map_err(|e| format!("bad input: {e}"))?;
    let item = d.item.as_deref().map(|i| format!(" on {i}")).unwrap_or_default();
    send(&format!("Duty overdue: {}{item}", d.duty_id), &format!("{} owes: {}\nDeadline passed (epoch {}); state {}.\n", d.owner, d.text, d.deadline, d.state))
}

fn mark(lc: &LcClient, input: &str, as_: &str) -> Result<String, String> {
    let duty: Duty = serde_json::from_str(input).map_err(|e| format!("bad input: {e}"))?;
    let reply = lc.call(&["mark-duty", &duty.duty_id, "--as", as_]).map_err(|e| format!("mark-duty {}: {e}", duty.duty_id))?;
    let (moved, row) = match reply.code {
        0 => (true, serde_json::from_str::<Duty>(&reply.out).map_err(|e| e.to_string())?),
        spira_store::lc_call::REFUSED => (false, duty),
        _ => return Err(format!("mark-duty {}: {}", duty.duty_id, reply.why())),
    };
    serde_json::to_string(&Marked { moved, duty: row }).map_err(|e| e.to_string())
}
