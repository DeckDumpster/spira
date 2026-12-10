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
