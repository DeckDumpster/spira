//! The watch rows' conditions as plain data: what a row holds, the change that takes a broker
//! to a new set of them, and the pass that decides it.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// A report's level: the most urgent priority word in its text, else `P2`.
pub fn level(text: &str) -> &str {
    text.split_whitespace()
        .filter(|w| matches!(*w, "P0" | "P1" | "P2" | "P3"))
        .min()
        .unwrap_or("P2")
}

/// One report of a single act: the payload of `watch/<writer>/event`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub level: String,
    pub text: String,
    /// Epoch seconds.
    pub at: u64,
}

impl Report {
    pub fn new(text: &str, at: u64) -> Report {
        Report {
            level: level(text).to_string(),
            text: text.to_string(),
            at,
        }
    }
}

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

pub fn prefix(row: &str) -> String {
    format!("watch/{row}")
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

/// The change that publishes `line` once to `watch/<row>/event`, holding and clearing nothing.
pub fn report(row: &str, line: &str, now_ms: u64) -> Change {
    Change {
        prefix: prefix(row),
        set: Published::new(),
        clear: vec![],
        seq: 0,
        event: Some(Report::new(line, now_ms / 1000)),
    }
}

/// `lost`, a publish that was lost with a stopping process, less whatever `published` has moved
/// past, as the change to say again. A report is chatter: a lost one is not said twice.
pub fn resend(lost: &Change, published: &Published) -> Option<Change> {
    let mut change = lost.clone();
    change.event = None;
    change
        .set
        .retain(|subject, value| published.get(subject) == Some(value));
    change
        .clear
        .retain(|subject| !published.contains_key(subject));
    (!change.set.is_empty() || !change.clear.is_empty()).then_some(change)
}

/// The key of the publish that says again what `row` holds, at `now_ms`.
pub fn held_key(row: &str, now_ms: u64) -> String {
    format!("watch/{row}/{now_ms}/held")
}

/// What an observe was last told had been published under `prefix`.
#[derive(Serialize, Deserialize)]
pub struct Carried<V> {
    pub prefix: String,
    pub published: BTreeMap<String, V>,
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
        input["prefix"] = serde_json::json!(prefix(row));
        input["published"] = serde_json::json!(published);
    }
    input.to_string()
}

/// One condition a row holds, with the line it was first said with: a line rebuilt each pass
/// would move with its ages, and the value with it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Standing {
    pub id: String,
    pub subject: String,
    pub line: String,
}

/// The 64-bit FNV-1a hash of `plain`.
pub fn fnv1a(plain: &str) -> u64 {
    plain.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ b as u64).wrapping_mul(0x0100_0000_01b3)
    })
}

/// One effect's input, well under the store's 65,535-byte column once journaled.
pub const CHANGE_BYTES: usize = 16 * 1024;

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

/// A condition's id for free `text`, such as an error: an id is never cut, so it must be short.
pub fn digest_id(prefix: &str, text: &str) -> String {
    format!("{prefix}{:016x}", fnv1a(text))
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

/// `now`, each condition that was already in `before` keeping its line.
pub fn keep(before: &[Standing], mut now: Vec<Standing>) -> Vec<Standing> {
    for c in &mut now {
        if let Some(held) = before
            .iter()
            .find(|h| h.id == c.id && h.subject == c.subject)
        {
            c.line.clone_from(&held.line);
        }
    }
    now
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

/// Each subject's line: the lines of its conditions joined in the order of `held`.
pub fn lines(held: &[Standing]) -> BTreeMap<String, String> {
    let mut lines: BTreeMap<String, String> = BTreeMap::new();
    for c in held {
        lines
            .entry(c.subject.clone())
            .and_modify(|text| *text = format!("{text}; {}", c.line))
            .or_insert_with(|| c.line.clone());
    }
    lines
}

/// A row's conditions as it carries them: what holds, each with its line, and what it published.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Watching {
    pub held: Vec<Standing>,
    pub published: Published,
    /// For a row that reads only what moved: whether it has read everything once for these.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub seeded: bool,
}

impl Watching {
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
        self.held
            .iter()
            .find(|h| h.id == id && h.subject == subject)
    }

    /// The pass at `now_ms` over everything that holds, [`bounded`]: moves `published` on and
    /// returns the change that takes the broker there, if anything changed.
    pub fn pass(&mut self, row: &str, held: Vec<Standing>, now_ms: u64) -> Option<Change> {
        self.held = bounded(held);
        let (next, change) = settle(row, &self.published, lines(&self.held), now_ms);
        self.published = next;
        change
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test_id(t4w7k2m)]
    #[test]
    fn an_unchanged_line_keeps_its_value_and_a_vanished_subject_is_cleared() {
        let (held, change) = settle("r", &Published::new(), lines(&[("a", "P1 x")]), 5_000);
        assert_eq!(held["a"].level, "P1");
        assert_eq!(change.expect("a set").set.len(), 1);
        let (_, same) = settle("r", &held, lines(&[("a", "P1 x")]), 9_000);
        assert!(same.is_none());
        let (_, gone) = settle("r", &held, BTreeMap::new(), 9_000);
        assert_eq!(gone.expect("a clear").clear, ["a"]);
    }

    #[test_id(t3fosq8)]
    #[test]
    fn a_report_says_its_line_once_at_its_second_and_holds_nothing() {
        let change = report("r", "P1 gone", 7_900);
        assert_eq!(change.prefix, "watch/r");
        assert!(change.set.is_empty() && change.clear.is_empty());
        assert_eq!(change.event, Some(Report::new("P1 gone", 7)));
    }

    #[test_id(tq3n8cz)]
    #[test]
    fn a_lost_publish_is_said_again_only_for_what_is_still_held() {
        let (held, change) = settle(
            "r",
            &Published::new(),
            lines(&[("a", "x"), ("b", "y")]),
            1_000,
        );
        let lost = change.expect("a set");
        let mut moved = held.clone();
        moved.remove("b");
        let again = resend(&lost, &moved).expect("a is still held");
        assert_eq!(again.set.keys().collect::<Vec<_>>(), ["a"]);
        assert!(resend(&lost, &Published::new()).is_none());
    }
}
