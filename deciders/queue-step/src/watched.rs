//! The held row's conditions as the carry holds them: what the row stands on, each with the line
//! it was first said with, and the change that takes the broker there.

use std::collections::BTreeMap;

use conditions::{settle, Change, Published};
use serde::{Deserialize, Serialize};
use task_names::Act;

use super::{fnv1a, WATCH_PUBLISH};

/// One of the conditions a row holds, with the line it was first said with: a line rebuilt each
/// pass would move with its ages, and the value with it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Standing {
    pub id: String,
    pub subject: String,
    pub line: String,
}

/// A condition row's topics, carried beside its own state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Watched {
    pub held: Vec<Standing>,
    pub published: Published,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub seeded: bool,
}

impl Watched {
    /// The condition `id` on `subject`: with the line it is already held with, else `line`.
    pub fn kept(&self, id: &str, subject: &str, line: impl FnOnce() -> String) -> Standing {
        self.held
            .iter()
            .find(|h| h.id == id && h.subject == subject)
            .cloned()
            .unwrap_or_else(|| Standing {
                id: id.into(),
                subject: subject.into(),
                line: line(),
            })
    }

    /// The pass at `now_ms` over everything that holds, bounded; the publish that takes the
    /// broker there, if anything changed.
    pub fn pass(&mut self, row: &str, held: Vec<Standing>, now_ms: u64) -> Option<Act> {
        self.held = bounded(held);
        let mut lines: BTreeMap<String, String> = BTreeMap::new();
        for c in &self.held {
            lines
                .entry(c.subject.clone())
                .and_modify(|text| *text = format!("{text}; {}", c.line))
                .or_insert_with(|| c.line.clone());
        }
        let (next, change) = settle(row, &self.published, lines, now_ms);
        self.published = next;
        change.map(|c| publish(&c, now_ms))
    }
}

/// The act that publishes `change`, keyed by what it says.
pub fn publish(change: &Change, now_ms: u64) -> Act {
    let input = serde_json::to_string(change).unwrap_or_default();
    let key = format!("{}/{now_ms}/{:016x}", change.prefix, fnv1a(&input));
    Act::new(WATCH_PUBLISH, key).with_input(input)
}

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

