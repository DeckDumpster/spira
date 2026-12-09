//! The watch rows' conditions as the kit reads and writes them: what a row has published, the
//! change that takes a broker there, and the observe input that carries it.
//! The broker-facing publisher is the host's.

use std::collections::BTreeMap;

use runtime::event::{fnv1a, EffectSpec, Event, Projection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spira_pub::report::level;
pub use spira_pub::report::Report;

use crate::answers::{answered_spec, lost_at_restart, WATCH_PUBLISH};

pub const PUBLISH_DEADLINE_MS: u64 = 10_000;
/// One effect's input, well under the store's 65,535-byte column once journaled.
pub const CHANGE_BYTES: usize = 16 * 1024;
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

/// A condition's id for free `text`, such as an error: an id is never cut, so it must be short.
pub fn digest_id(prefix: &str, text: &str) -> String {
    format!("{prefix}{:016x}", fnv1a(text))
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
    Standing {
        id: format!("{ORPHAN}{since}"),
        subject: "all".into(),
        line,
    }
}

/// Drops every [`orphan`] but the one begun at `still`.
pub fn drop_orphans(held: &mut Vec<Standing>, still: Option<u64>) {
    let still = still.map(|since| format!("{ORPHAN}{since}"));
    held.retain(|c| !c.id.starts_with(ORPHAN) || Some(&c.id) == still.as_ref());
}

/// The pass over a row whose subjects may hold several conditions: each subject's lines are
/// joined in the order of `held`. Moves `published` on, and returns the effect that takes the
/// broker there, if anything changed.
pub fn stand(
    row: &str,
    published: &mut Published,
    held: &[Standing],
    now_ms: u64,
) -> Option<EffectSpec> {
    let mut lines: BTreeMap<String, String> = BTreeMap::new();
    for c in held {
        lines
            .entry(c.subject.clone())
            .and_modify(|text| *text = format!("{text}; {}", c.line))
            .or_insert_with(|| c.line.clone());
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
        self.find(id, subject).cloned().unwrap_or_else(|| Standing {
            id: id.into(),
            subject: subject.into(),
            line: line(),
        })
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
pub const LINE_BYTES: usize = 1024;

pub fn cut(line: &mut String, most: usize) {
    if line.len() > most {
        let end = (0..=most)
            .rev()
            .find(|i| line.is_char_boundary(*i))
            .unwrap_or(0);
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
pub fn bounded(held: Vec<Standing>) -> Vec<Standing> {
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
        let subject = if over.iter().all(|c| c.subject == first.subject) {
            first.subject.clone()
        } else {
            "all".into()
        };
        let n: usize = over.iter().map(|c| counted(c).unwrap_or(1)).sum();
        kept.push(Standing {
            id: format!("{MORE}{n}"),
            subject,
            line: format!("and {n} more"),
        });
    }
    kept
}

/// A stamped line less its leading `<iso>` stamp and `[tag]`, whichever it has.
pub fn unstamped(line: &str) -> &str {
    let stamped = line.split_once(' ').filter(|(first, _)| {
        first.ends_with('Z') && first.starts_with(|c: char| c.is_ascii_digit())
    });
    let line = stamped.map_or(line, |(_, rest)| rest);
    line.strip_prefix('[')
        .and_then(|l| l.split_once("] "))
        .map_or(line, |(_, rest)| rest)
}

/// The effect that publishes `line` once to `watch/<row>/event`.
pub fn report(row: &str, line: &str, now_ms: u64) -> EffectSpec {
    let event = Report::new(line, now_ms / 1000);
    effect(
        &Change {
            prefix: prefix(row),
            set: Published::new(),
            clear: vec![],
            seq: 0,
            event: Some(event),
        },
        now_ms,
    )
}

/// The effect that says again whatever of `published` the publisher does not hold, for a row
/// with no observe to carry it. `None` with nothing published.
pub fn say_again(row: &str, published: &Published, now_ms: u64) -> Option<EffectSpec> {
    let input = carried(row, published);
    (!input.is_empty()).then(|| {
        EffectSpec::keyed(
            WATCH_PUBLISH,
            format!("watch/{row}/{now_ms}/held"),
            input,
            PUBLISH_DEADLINE_MS,
        )
    })
}

/// The input of one publish: the values to retain and the subjects to forget under `prefix`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change<V = Condition> {
    pub prefix: String,
    pub set: BTreeMap<String, V>,
    pub clear: Vec<String>,
    /// The order the change was decided in: a topic already told a later one is left alone.
    /// Zero is unordered.
    #[serde(default, skip_serializing_if = "unordered")]
    pub seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<Report>,
}

fn unordered(seq: &u64) -> bool {
    *seq == 0
}

/// What an observe was last told had been published under `prefix`.
#[derive(Serialize, Deserialize)]
pub struct Carried<V> {
    pub prefix: String,
    pub published: BTreeMap<String, V>,
}

/// The pass at `now_ms` over `row`'s current conditions (subject → line): what the row has
/// published after it, and the change that takes the broker there, if any. A condition whose
/// line is unchanged keeps its value, `at` included.
pub fn settle(
    row: &str,
    published: &Published,
    conditions: BTreeMap<String, String>,
    now_ms: u64,
) -> (Published, Option<Change>) {
    let conditions = conditions
        .into_iter()
        .map(|(subject, text)| (subject, (level(&text).to_string(), text)))
        .collect();
    settle_levelled(row, published, conditions, now_ms)
}

/// [`settle`] for a row whose lines name priorities that are not the condition's: subject →
/// (level, line).
pub fn settle_levelled(
    row: &str,
    published: &Published,
    conditions: BTreeMap<String, (String, String)>,
    now_ms: u64,
) -> (Published, Option<Change>) {
    let now = now_ms / 1000;
    let (mut next, mut change) = (
        Published::new(),
        Change {
            prefix: prefix(row),
            set: Published::new(),
            clear: Vec::new(),
            seq: 0,
            event: None,
        },
    );
    for (subject, (level, text)) in conditions {
        let held = published.get(&subject);
        let value = match held {
            Some(held) if held.text == text => held.clone(),
            _ => {
                let value = Condition {
                    level,
                    since: held.map_or(now, |h| h.since),
                    at: now,
                    text,
                };
                change.set.insert(subject.clone(), value.clone());
                value
            }
        };
        next.insert(subject, value);
    }
    change.clear = published
        .keys()
        .filter(|s| !next.contains_key(*s))
        .cloned()
        .collect();
    let changed = !change.set.is_empty() || !change.clear.is_empty();
    (next, changed.then_some(change))
}

/// The effect that publishes `change`. Its key is the change's own: a shared one would have the
/// engine refuse a change while an earlier one is in flight, with the carry already past it.
pub fn effect(change: &Change, now_ms: u64) -> EffectSpec {
    let input = serde_json::to_string(change).unwrap_or_default();
    EffectSpec::keyed(
        WATCH_PUBLISH,
        key(&change.prefix, &input, now_ms),
        input,
        PUBLISH_DEADLINE_MS,
    )
}

/// The idempotency key of the publish of `input` under `prefix`.
pub fn key(prefix: &str, input: &str, now_ms: u64) -> String {
    format!("{prefix}/{now_ms}/{:016x}", fnv1a(input))
}

/// `change` as changes whose inputs each fit [`CHANGE_BYTES`]; one value past it goes alone.
pub fn split<V: Serialize>(change: Change<V>) -> Vec<Change<V>> {
    fn bytes(v: &impl Serialize) -> usize {
        serde_json::to_string(v).map_or(0, |s| s.len()) + 1
    }
    let empty = || Change {
        prefix: change.prefix.clone(),
        set: BTreeMap::new(),
        clear: vec![],
        seq: change.seq,
        event: None,
    };
    let (mut out, mut part, mut spent) = (vec![], empty(), 0);
    part.event.clone_from(&change.event);
    let mut room_for = |part: &mut Change<V>, cost: usize| {
        if spent > 0 && spent + cost > CHANGE_BYTES {
            out.push(std::mem::replace(part, empty()));
            spent = 0;
        }
        spent += cost;
    };
    for (subject, value) in change.set {
        room_for(&mut part, bytes(&subject) + bytes(&value));
        part.set.insert(subject, value);
    }
    for subject in change.clear {
        room_for(&mut part, bytes(&subject));
        part.clear.push(subject);
    }
    out.push(part);
    out
}

/// [`effect`] for each part of `change`'s [`split`].
pub fn effects(change: Change, now_ms: u64) -> Vec<EffectSpec> {
    split(change)
        .iter()
        .map(|part| effect(part, now_ms))
        .collect()
}

/// The effect again when `ev` says a `watch.publish` was lost with a stopping process, less
/// whatever `published` has moved past. A lost clear is in no carry, so nothing else resends it.
pub fn again(view: &Projection, ev: &Event, published: &Published) -> Option<EffectSpec> {
    let lost =
        answered_spec(view, ev).filter(|s| s.name == WATCH_PUBLISH && lost_at_restart(ev))?;
    let mut change: Change = serde_json::from_str(&lost.input).ok()?;
    // A report is chatter: a lost one is not said twice.
    change.event = None;
    change
        .set
        .retain(|subject, value| published.get(subject) == Some(value));
    change
        .clear
        .retain(|subject| !published.contains_key(subject));
    (!change.set.is_empty() || !change.clear.is_empty()).then(|| effect(&change, ev.at))
}

pub fn prefix(row: &str) -> String {
    format!("watch/{row}")
}

/// What `row`'s observe is asked with; empty when it has published nothing.
pub fn carried(row: &str, published: &Published) -> String {
    carried_under(&prefix(row), published.clone())
}

/// [`carried`] for any prefix and payload.
pub fn carried_under<V: Serialize>(prefix: &str, published: BTreeMap<String, V>) -> String {
    if published.is_empty() {
        return String::new();
    }
    serde_json::to_string(&Carried {
        prefix: prefix.to_string(),
        published,
    })
    .unwrap_or_default()
}

/// The observe input `input` of a row that also takes parameters, carrying what the row last
/// published when it has published anything.
pub fn asked_with(mut input: serde_json::Value, row: &str, published: &Published) -> String {
    if !published.is_empty() {
        input["prefix"] = json!(prefix(row));
        input["published"] = json!(published);
    }
    input.to_string()
}

/// Whether an observe's input carries anything a row published.
pub fn carries(input: &str) -> bool {
    serde_json::from_str::<Carried<Value>>(input).is_ok()
}
