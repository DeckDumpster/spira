//! `steward machinery <kind>`: what Spira already has of one kind, read from the code of a
//! checkout and, for topics and tasks, from the running system. No list is kept for it.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod live;
pub mod scan;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::Path;

pub const KINDS: [&str; 5] = ["tables", "topics", "tasks", "verbs", "keys"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Tables,
    Topics,
    Tasks,
    Verbs,
    Keys,
}

impl std::str::FromStr for Kind {
    type Err = String;
    fn from_str(s: &str) -> Result<Kind, String> {
        match s {
            "tables" => Ok(Kind::Tables),
            "topics" => Ok(Kind::Topics),
            "tasks" => Ok(Kind::Tasks),
            "verbs" => Ok(Kind::Verbs),
            "keys" => Ok(Kind::Keys),
            other => Err(format!(
                "{other:?} is not a kind of machinery: the kinds are {}",
                KINDS.join(", ")
            )),
        }
    }
}

/// One thing Spira has: its name and what is known of it, each fact saying where it was read.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Entry {
    pub name: String,
    pub facts: BTreeMap<String, Vec<String>>,
}

impl Entry {
    pub fn new(name: impl Into<String>) -> Entry {
        Entry {
            name: name.into(),
            facts: BTreeMap::new(),
        }
    }

    pub fn add(&mut self, fact: &str, value: impl Into<String>) {
        let values = self.facts.entry(fact.to_string()).or_default();
        let value = value.into();
        if !values.contains(&value) {
            values.push(value);
        }
    }
}

/// How the running system answered, for a kind that asks it.
#[derive(Debug, Clone, PartialEq)]
pub enum Running {
    NotAsked,
    Answered,
    Unreachable(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    pub kind: Kind,
    pub entries: Vec<Entry>,
    pub running: Running,
}

impl Answer {
    /// The answer as lines for a reader; the running system's part is said to be missing when it is.
    pub fn render(&self, checkout: &Path) -> String {
        let mut out = format!(
            "machinery {:?} of {}\n",
            format!("{:?}", self.kind).to_lowercase(),
            checkout.display()
        );
        match &self.running {
            Running::NotAsked => {}
            Running::Answered => out.push_str("running system: read\n"),
            Running::Unreachable(why) => out.push_str(&format!(
                "running system: unreachable ({why}); this answer is from the code only\n"
            )),
        }
        for e in &self.entries {
            out.push_str(&e.name);
            for (fact, values) in &e.facts {
                out.push_str(&format!("\n    {fact}: {}", values.join(", ")));
            }
            out.push('\n');
        }
        out
    }
}

/// Answers `kind` from `checkout`'s code and, for topics and tasks, from `live`.
/// An answer with no entry at all is a fault: a scan that cannot find what must exist is broken.
pub fn machinery(kind: Kind, checkout: &Path, live: &dyn live::Running) -> Result<Answer, String> {
    let answer = match kind {
        Kind::Tables => Answer {
            kind,
            entries: scan::tables(checkout)?,
            running: Running::NotAsked,
        },
        Kind::Verbs => Answer {
            kind,
            entries: scan::verbs(checkout)?,
            running: Running::NotAsked,
        },
        Kind::Keys => Answer {
            kind,
            entries: scan::keys(checkout)?,
            running: Running::NotAsked,
        },
        Kind::Topics => scan::topics(checkout, live)?,
        Kind::Tasks => scan::tasks(checkout, live)?,
    };
    if answer.entries.is_empty() {
        return Err(format!(
            "no {} found in {}: the scan is at fault, not the system empty",
            format!("{kind:?}").to_lowercase(),
            checkout.display()
        ));
    }
    Ok(answer)
}
