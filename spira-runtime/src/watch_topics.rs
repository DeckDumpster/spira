//! The watch rows' conditions on `watch/<row>/<subject>` and their one-shot reports on
//! `watch/<row>/event`: [`settle`] is what a row's handler says changed, [`WatchTopics`] the
//! effects' publisher, off the loop. What it would republish to a broker that comes back is
//! what each row's latest observe carried, with every publish since on top. A report is chatter,
//! never held.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use runtime::event::{fnv1a, EffectSpec, Event, Projection};
use serde::{Deserialize, Serialize};
use serde_json::json;
use spira_pub::{Class, Publisher};

use crate::watchers::{answered_spec, lost_at_restart, WATCH_PUBLISH};

const PUBLISH_DEADLINE_MS: u64 = 10_000;
/// One effect's input, well under the store's 65,535-byte column once journaled.
const CHANGE_BYTES: usize = 16 * 1024;
/// How long the broker is given to take a clear before it is kept to be sent again.
const CLEAR_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

/// One held condition: the payload of its topic.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Condition {
    pub level: String,
    pub text: String,
    /// Epoch seconds the subject first held a condition, kept while it goes on holding one.
    pub since: u64,
    /// Epoch seconds of the pass that last changed the value.
    pub at: u64,
}

/// What one row has published, by subject.
pub type Published = BTreeMap<String, Condition>;

/// One of the conditions a row holds, with the line it was first said with: a line rebuilt
/// each pass would move with its ages, and the value with it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Standing {
    pub id: String,
    pub subject: String,
    pub line: String,
}

/// `now`, each condition that was already in `before` keeping its line.
pub fn keep(before: &[Standing], mut now: Vec<Standing>) -> Vec<Standing> {
    for c in &mut now {
        if let Some(held) = held_as(before, &c.id, &c.subject) {
            c.line.clone_from(&held.line);
        }
    }
    now
}

fn held_as<'a>(held: &'a [Standing], id: &str, subject: &str) -> Option<&'a Standing> {
    held.iter().find(|h| h.id == id && h.subject == subject)
}

/// Puts `c` ahead of the rest unless a condition of its id is already held.
pub fn lead(held: &mut Vec<Standing>, c: Standing) {
    if !held.iter().any(|h| h.id == c.id) {
        held.insert(0, c);
    }
}

const ORPHAN: &str = "orphan/";

/// The condition of a maintenance, begun at `since`, whose owner is gone: its own, beside the
/// BLIND a row pages for a store it cannot read, so neither says the other's remedy.
pub fn orphan(since: u64, line: String) -> Standing {
    Standing { id: format!("{ORPHAN}{since}"), subject: "all".into(), line }
}

/// Drops every [`orphan`] but the one begun at `still`.
pub fn drop_orphans(held: &mut Vec<Standing>, still: Option<u64>) {
    let still = still.map(|since| format!("{ORPHAN}{since}"));
    held.retain(|c| !c.id.starts_with(ORPHAN) || Some(&c.id) == still.as_ref());
}

/// The pass over a row whose subjects may hold several conditions: each subject's lines are
/// joined in the order of `held`. Moves `published` on, and returns the effect that takes the
/// broker there, if anything changed.
pub fn stand(row: &str, published: &mut Published, held: &[Standing], now_ms: u64) -> Option<EffectSpec> {
    let mut lines: BTreeMap<String, String> = BTreeMap::new();
    for c in held {
        lines.entry(c.subject.clone()).and_modify(|text| *text = format!("{text}; {}", c.line)).or_insert_with(|| c.line.clone());
    }
    let (next, change) = settle(row, published, lines, now_ms);
    *published = next;
    change.map(|c| effect(&c, now_ms))
}

/// A condition row's topics, carried beside its own state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Watched {
    /// What holds, each with the line it is said with.
    pub held: Vec<Standing>,
    pub published: Published,
    /// For a row that reads only what moved: whether it has read everything once for these.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub seeded: bool,
}

impl Watched {
    /// The condition `id` on `subject`: with the line it is already held with, else `line`.
    pub fn kept(&self, id: &str, subject: &str, line: impl FnOnce() -> String) -> Standing {
        self.find(id, subject).cloned().unwrap_or_else(|| Standing { id: id.into(), subject: subject.into(), line: line() })
    }

    /// The condition `id` on `subject` if it is already held.
    pub fn find(&self, id: &str, subject: &str) -> Option<&Standing> {
        held_as(&self.held, id, subject)
    }

    /// What `row`'s observe is asked with: see [`carried`].
    pub fn input(&self, row: &str) -> String {
        carried(row, &self.published)
    }

    /// The pass at `now_ms` over everything that holds, [`bounded`]: see [`stand`]. The caller
    /// chooses each line, with [`kept`](Watched::kept) where the held one stands, since a row may
    /// also replace one; [`keep`] is for a row that never does.
    pub fn pass(&mut self, row: &str, held: Vec<Standing>, now_ms: u64) -> Option<EffectSpec> {
        self.held = bounded(held);
        stand(row, &mut self.published, &self.held, now_ms)
    }
}

/// What a row's conditions may weigh. The carry holds each line twice, in `held` and joined in
/// `published`, and is one row of the store's 65,535-byte column.
const HELD_BYTES: usize = 16 * 1024;
const LINE_BYTES: usize = 1024;

fn cut(line: &mut String, most: usize) {
    if line.len() > most {
        let end = (0..=most).rev().find(|i| line.is_char_boundary(*i)).unwrap_or(0);
        line.truncate(end);
        line.push('…');
    }
}

const MORE: &str = "more/";

/// How many conditions `c` stands for, when it is the count of those past the bound.
pub fn counted(c: &Standing) -> Option<usize> {
    c.id.strip_prefix(MORE).and_then(|n| n.parse().ok())
}

/// `held` inside [`HELD_BYTES`]: long lines are cut, and the conditions past the bound become a
/// last one counting them, on their subject if they share one, else on `all`.
fn bounded(held: Vec<Standing>) -> Vec<Standing> {
    let (mut kept, mut over, mut spent) = (vec![], Vec::<Standing>::new(), 0);
    for mut c in held {
        cut(&mut c.line, LINE_BYTES);
        // The JSON around a condition and its published value.
        let cost = c.id.len() + 2 * (c.subject.len() + c.line.len()) + 128;
        if over.is_empty() && spent + cost <= HELD_BYTES {
            spent += cost;
            kept.push(c);
        } else {
            over.push(c);
        }
    }
    if let Some(first) = over.first() {
        let subject = if over.iter().all(|c| c.subject == first.subject) { first.subject.clone() } else { "all".into() };
        let n: usize = over.iter().map(|c| counted(c).unwrap_or(1)).sum();
        kept.push(Standing { id: format!("{MORE}{n}"), subject, line: format!("and {n} more") });
    }
    kept
}

/// An inbox line less its leading `<iso>` stamp and `[tag]`, whichever it has.
pub fn unstamped(line: &str) -> &str {
    let stamped = line.split_once(' ').filter(|(first, _)| first.ends_with('Z') && first.starts_with(|c: char| c.is_ascii_digit()));
    let line = stamped.map_or(line, |(_, rest)| rest);
    line.strip_prefix('[').and_then(|l| l.split_once("] ")).map_or(line, |(_, rest)| rest)
}

/// One report of a single act: the payload of `watch/<row>/event`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub level: String,
    pub text: String,
    /// Epoch seconds.
    pub at: u64,
}

/// The effect that publishes `line` once to `watch/<row>/event`.
pub fn report(row: &str, line: &str, now_ms: u64) -> EffectSpec {
    let event = Report { level: level(line).to_string(), text: line.to_string(), at: now_ms / 1000 };
    effect(&Change { row: row.to_string(), event: Some(event), ..Change::default() }, now_ms)
}

/// The effect that says again whatever of `published` the publisher does not hold, for a row
/// with no observe to carry it. `None` with nothing published.
pub fn say_again(row: &str, published: &Published, now_ms: u64) -> Option<EffectSpec> {
    let input = carried(row, published);
    (!input.is_empty()).then(|| EffectSpec::keyed(WATCH_PUBLISH, format!("watch/{row}/{now_ms}/held"), input, PUBLISH_DEADLINE_MS))
}

/// The input of one `watch.publish`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub row: String,
    pub set: Published,
    pub clear: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<Report>,
}

/// The input of a row's observe: what it last published.
#[derive(Serialize, Deserialize)]
struct Carried {
    row: String,
    published: Published,
}

/// The most urgent priority word in the text, else `P2`.
fn level(text: &str) -> &str {
    text.split_whitespace().filter(|w| matches!(*w, "P0" | "P1" | "P2" | "P3")).min().unwrap_or("P2")
}

/// The pass at `now_ms` over `row`'s current conditions (subject → line): what the row has
/// published after it, and the change that takes the broker there, if any. A condition whose
/// line is unchanged keeps its value, `at` included.
pub fn settle(row: &str, published: &Published, conditions: BTreeMap<String, String>, now_ms: u64) -> (Published, Option<Change>) {
    let conditions = conditions.into_iter().map(|(subject, text)| (subject, (level(&text).to_string(), text))).collect();
    settle_levelled(row, published, conditions, now_ms)
}

/// [`settle`] for a row whose lines name priorities that are not the condition's: subject →
/// (level, line).
pub fn settle_levelled(row: &str, published: &Published, conditions: BTreeMap<String, (String, String)>, now_ms: u64) -> (Published, Option<Change>) {
    let now = now_ms / 1000;
    let (mut next, mut change) = (Published::new(), Change { row: row.to_string(), ..Change::default() });
    for (subject, (level, text)) in conditions {
        let held = published.get(&subject);
        let value = match held {
            Some(held) if held.text == text => held.clone(),
            _ => {
                let value = Condition { level, since: held.map_or(now, |h| h.since), at: now, text };
                change.set.insert(subject.clone(), value.clone());
                value
            }
        };
        next.insert(subject, value);
    }
    change.clear = published.keys().filter(|s| !next.contains_key(*s)).cloned().collect();
    let changed = !change.set.is_empty() || !change.clear.is_empty();
    (next, changed.then_some(change))
}

/// The effect that publishes `change`. Its key is the change's own: a shared one would have the
/// engine refuse a change while an earlier one is in flight, with the carry already past it.
pub fn effect(change: &Change, now_ms: u64) -> EffectSpec {
    let input = serde_json::to_string(change).unwrap_or_default();
    EffectSpec::keyed(WATCH_PUBLISH, format!("watch/{}/{now_ms}/{:016x}", change.row, fnv1a(&input)), input, PUBLISH_DEADLINE_MS)
}

/// `change` as effects whose inputs each fit [`CHANGE_BYTES`]; one value past it goes alone.
pub fn effects(change: Change, now_ms: u64) -> Vec<EffectSpec> {
    let bytes = |v: &serde_json::Value| v.to_string().len() + 1;
    let (mut out, mut part, mut spent) = (vec![], Change { row: change.row.clone(), ..Change::default() }, 0);
    let mut room_for = |part: &mut Change, cost: usize| {
        if spent > 0 && spent + cost > CHANGE_BYTES {
            out.push(effect(part, now_ms));
            (part.set, part.clear, spent) = (Published::new(), vec![], 0);
        }
        spent += cost;
    };
    for (subject, value) in change.set {
        room_for(&mut part, bytes(&json!(subject)) + bytes(&json!(value)));
        part.set.insert(subject, value);
    }
    for subject in change.clear {
        room_for(&mut part, bytes(&json!(subject)));
        part.clear.push(subject);
    }
    out.push(effect(&part, now_ms));
    out
}

/// The effect again when `ev` says a `watch.publish` was lost with a stopping process, less
/// whatever `published` has moved past. A lost clear is in no carry, so nothing else resends it.
pub fn again(view: &Projection, ev: &Event, published: &Published) -> Option<EffectSpec> {
    let lost = answered_spec(view, ev).filter(|s| s.name == WATCH_PUBLISH && lost_at_restart(ev))?;
    let mut change: Change = serde_json::from_str(&lost.input).ok()?;
    // A report is chatter: a lost one is not said twice.
    change.event = None;
    change.set.retain(|subject, value| published.get(subject) == Some(value));
    change.clear.retain(|subject| !published.contains_key(subject));
    (!change.set.is_empty() || !change.clear.is_empty()).then(|| effect(&change, ev.at))
}

/// What `row`'s observe is asked with; empty when it has published nothing.
pub fn carried(row: &str, published: &Published) -> String {
    if published.is_empty() {
        return String::new();
    }
    serde_json::to_string(&Carried { row: row.to_string(), published: published.clone() }).unwrap_or_default()
}

/// The observe input `input` of a row that also takes parameters, carrying what the row last
/// published when it has published anything.
pub fn asked_with(mut input: serde_json::Value, row: &str, published: &Published) -> String {
    if !published.is_empty() {
        input["row"] = json!(row);
        input["published"] = json!(published);
    }
    input.to_string()
}

/// Whether an observe's input carries anything a row published.
pub fn carries(input: &str) -> bool {
    serde_json::from_str::<Carried>(input).is_ok()
}

fn topic(row: &str, subject: &str) -> String {
    format!("watch/{row}/{}", spira_pub::segment(subject))
}

fn event_topic(row: &str) -> String {
    format!("watch/{row}/event")
}

#[derive(Default)]
struct State {
    held: BTreeMap<String, Published>,
    /// Topics cleared here that the broker has not been seen to take.
    uncleared: BTreeSet<String>,
}

pub struct WatchTopics {
    publisher: Publisher,
    state: Arc<Mutex<State>>,
    asked_to_connect: AtomicBool,
}

fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    m.lock().unwrap_or_else(|e| e.into_inner()) // loop-safe: taken only by effects on the pool and the publisher thread
}

impl WatchTopics {
    pub fn new(publisher: Publisher) -> WatchTopics {
        let state = Arc::new(Mutex::new(State::default()));
        let republish = state.clone();
        publisher.resident();
        publisher.on_connect(move |again| {
            let state = lock(&republish);
            for (row, published) in &state.held {
                for (subject, value) in published {
                    // A refusal is the publisher's to log; nothing here can mend it.
                    let _ = again.publish(Class::State, &topic(row, subject), &json!(value));
                }
            }
            for cleared in &state.uncleared {
                let _ = again.clear(cleared);
            }
        });
        WatchTopics { publisher, state, asked_to_connect: AtomicBool::new(false) }
    }

    /// Takes the carried state an observe was asked with. Whatever of it is not already held is
    /// published, so a restarted process says it again.
    pub fn track(&self, input: &str) {
        let Ok(Carried { row, published }) = serde_json::from_str(input) else { return };
        let held = lock(&self.state).held.get(&row).cloned().unwrap_or_default();
        let unsaid: Vec<(&String, &Condition)> = published.iter().filter(|(s, v)| held.get(*s) != Some(*v)).collect();
        if !unsaid.is_empty() && !self.asked_to_connect.swap(true, Ordering::SeqCst) {
            // A failure is logged by the publisher, which connects when the broker appears.
            let _ = self.publisher.connect();
        }
        for (subject, value) in unsaid {
            let _ = self.publisher.publish(Class::State, &topic(&row, subject), &json!(value));
        }
        let mut state = lock(&self.state);
        for subject in published.keys() {
            state.uncleared.remove(&topic(&row, subject));
        }
        // Held only after the publishes: the connect hook takes this lock while they wait.
        state.held.insert(row, published);
        drop(state);
        self.send_clears();
    }

    /// Publishes the [`Change`] in `input`, or takes the carried state of a [`say_again`]. A
    /// broker that cannot be reached is logged by the publisher and is not the effect's failure:
    /// the state goes out on reconnect.
    pub fn publish(&self, input: &str) -> Result<String, String> {
        if carries(input) {
            self.track(input);
            return Ok("held again".to_string());
        }
        let Change { row, set, clear, event } = serde_json::from_str(input).map_err(|e| e.to_string())?;
        if let Some(event) = event {
            let sent = self.publisher.publish(Class::Chatter, &event_topic(&row), &json!(event)).is_ok();
            if set.is_empty() && clear.is_empty() {
                return Ok(format!("published {} report", u8::from(sent)));
            }
        }
        {
            // A clear is recorded before anything is sent, so a connect on the way cannot put
            // the old value back.
            let mut state = lock(&self.state);
            for subject in &clear {
                state.uncleared.insert(topic(&row, subject));
                if let Some(published) = state.held.get_mut(&row) {
                    published.remove(subject);
                }
            }
            for subject in set.keys() {
                state.uncleared.remove(&topic(&row, subject));
            }
        }
        let sent = set.iter().filter(|(s, v)| self.publisher.publish(Class::State, &topic(&row, s), &json!(v)).is_ok()).count();
        let said = format!("published {sent} of {} value(s), {} clear(s)", set.len(), clear.len());
        // Held only after the publishes: the connect hook takes this lock while they wait.
        lock(&self.state).held.entry(row).or_default().extend(set);
        self.send_clears();
        Ok(said)
    }

    /// Sends every clear not yet seen to arrive, and forgets those the broker then takes.
    fn send_clears(&self) {
        let owed: Vec<String> = lock(&self.state).uncleared.iter().cloned().collect();
        let queued: Vec<&String> = owed.iter().filter(|t| self.publisher.clear(t).is_ok()).collect();
        if queued.is_empty() || self.publisher.flush(CLEAR_DEADLINE).is_err() {
            return;
        }
        let mut state = lock(&self.state);
        for taken in queued {
            state.uncleared.remove(taken);
        }
    }

    /// Waits for the broker to take what is queued.
    pub fn flush(&self, deadline: std::time::Duration) -> Result<(), String> {
        self.publisher.flush(deadline).map_err(|e| e.to_string())
    }
}

/// The changes a rig's row has asked `watch.publish` for, in order.
#[cfg(test)]
pub(crate) fn asked(rig: &runtime::taskrig::TaskRig) -> Vec<Change> {
    rig.requested().iter().filter(|q| q.name == WATCH_PUBLISH).map(|q| serde_json::from_str(&q.input).unwrap()).collect()
}

/// A rig on `registration`, whose `observe` answers `world`, after the boot tick.
#[cfg(test)]
pub(crate) fn fired(registration: runtime::event::Registration, boot: (&str, &str, runtime::event::EventKind), observe: &str, world: String) -> runtime::taskrig::TaskRig {
    let mut rig = runtime::taskrig::TaskRig::new(1, registration).unwrap().double(observe, move |_| Ok(world.clone()));
    rig.tick(boot.1, boot.2).unwrap();
    rig
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(trtmpm8)]
    #[test]
    fn a_change_past_one_effects_bound_is_split_and_loses_nothing() {
        let lines = (0..300).map(|n| (format!("sp-{n}"), "x".repeat(200))).collect();
        let (_, change) = settle("r", &Published::new(), lines, 1000);
        let mut whole = change.unwrap();
        whole.clear = (0..2000).map(|n| format!("sp-gone-{n:020}")).collect();
        let specs = effects(whole.clone(), 1000);
        assert!(specs.len() > 1 && specs.iter().all(|s| s.input.len() <= CHANGE_BYTES + 100), "{}", specs.len());
        let keys: BTreeSet<&str> = specs.iter().map(|s| s.key.as_str()).collect();
        assert_eq!(keys.len(), specs.len());
        let mut back = Change { row: "r".into(), ..Change::default() };
        for s in &specs {
            let part: Change = serde_json::from_str(&s.input).unwrap();
            back.set.extend(part.set);
            back.clear.extend(part.clear);
        }
        assert_eq!(back, whole);
    }

    #[test_id(t5pm5ay)]
    #[test]
    fn a_line_loses_its_stamp_and_tag_and_nothing_else() {
        assert_eq!(unstamped("2026-10-28T05:45:43Z [watch:x] CLEAR: y [z]"), "CLEAR: y [z]");
        assert_eq!(unstamped("2026-10-28T05:45:43Z testenv over-cap killed"), "testenv over-cap killed");
        assert_eq!(unstamped("[persona.ops] the sweep"), "the sweep");
        assert_eq!(unstamped("OVER r: 3"), "OVER r: 3");
    }

    #[test_id(t329bzl)]
    #[test]
    fn conditions_past_the_byte_bound_are_counted_and_the_carry_stays_inside_the_column() {
        let many: Vec<Standing> = (0..2000).map(|i| Standing { id: format!("sp-{i}"), subject: format!("sp-{i}"), line: "é".repeat(2000) }).collect();
        let mut watch = Watched::default();
        let change = watch.pass("r", many, 1000).expect("a change");
        let carried = serde_json::to_string(&watch).unwrap().len();
        assert!(carried < 40_000 && change.input.len() < 40_000, "{carried} {}", change.input.len());
        let last = watch.held.last().unwrap();
        assert_eq!((last.subject.as_str(), last.line.starts_with("and 19")), ("all", true), "{last:?}");
        let few = vec![Standing { id: "a".into(), subject: "r".into(), line: "x".into() }];
        assert_eq!(bounded(few.clone()), few, "under the bound nothing is touched");
    }

    #[test_id(tk2kbpc)]
    #[test]
    fn a_condition_takes_its_lines_priority_word_and_p2_without_one() {
        assert_eq!(level("P0 BLIND: the store"), "P0");
        assert_eq!(level("SUSPECT sp-r REWORK P1 WAITING"), "P1");
        assert_eq!(level("CLAIMS sp-a: claimed 4 times"), "P2");
        assert_eq!(level("sp-P0 and P4 are not priority words"), "P2");
    }
}
