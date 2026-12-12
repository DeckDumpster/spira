//! Each firing alert as one retained value on `alarm/<key>`, held in the task's journaled carry
//! from the tick it first fired until the broker has taken its clear.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spira_pub::{topics, Class, Ended, PubError, Publisher};

use crate::classify::Firing;

/// Well inside the alarm effect's deadline.
const FLUSH: Duration = Duration::from_secs(5);

pub fn topic(key: &str) -> String {
    format!("alarm/{}", spira_pub::segment(key))
}

/// An alarm as first raised. A title carries ages, so it is frozen with `since`: a value that
/// moved every pass would wake every subscriber every pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Raised {
    pub since: i64,
    pub text: String,
    /// It stopped firing and its clear has not been delivered.
    #[serde(default)]
    pub clearing: bool,
}

/// By firing key.
pub type Alarms = BTreeMap<String, Raised>;

/// The alarms after a pass that found `firing`: a key that stopped is marked for clearing.
/// A standing key that `unread` names stands: its check did not run, so it has not passed.
pub fn step(before: &Alarms, firing: &[Firing], unread: impl Fn(&str) -> bool, now: i64) -> Alarms {
    let standing = |key: &str| before.get(key).filter(|r| !r.clearing).cloned();
    let mut next: Alarms = firing
        .iter()
        .map(|f| {
            (
                f.key.clone(),
                standing(&f.key).unwrap_or_else(|| Raised {
                    since: now,
                    text: f.title.clone(),
                    clearing: false,
                }),
            )
        })
        .collect();
    for (key, held) in before {
        if !next.contains_key(key) {
            let stands = !held.clearing && unread(key);
            next.insert(
                key.clone(),
                Raised {
                    clearing: !stands,
                    ..held.clone()
                },
            );
        }
    }
    next
}

/// A long-lived process's publisher: what it was last given goes out again whenever it
/// reconnects, whether or not another pass has run.
pub struct Announcer {
    publisher: Publisher,
    held: Arc<Mutex<Alarms>>,
}

fn lock(m: &Mutex<Alarms>) -> MutexGuard<'_, Alarms> {
    m.lock().unwrap_or_else(|e| e.into_inner()) // loop-safe: taken only by effects on the pool and the publisher thread
}

impl Announcer {
    pub fn new(publisher: Publisher) -> Announcer {
        publisher.ended_values(Ended::Clears, &[topics::ALARMS]);
        let held = Arc::new(Mutex::new(Alarms::new()));
        let latest = held.clone();
        publisher.on_connect(move |again| {
            for (topic, value) in messages(&lock(&latest)) {
                // A refusal is the publisher's to log; nothing here can mend it.
                let _ = match value {
                    Some(value) => again.publish(Class::State, &topic, &value),
                    None => again.clear(&topic),
                };
            }
        });
        Announcer { publisher, held }
    }

    /// [`send`], answering the keys whose clear the broker took. A failure is logged here or by
    /// the publisher, and takes none.
    pub fn deliver(&self, alarms: &Alarms) -> Vec<String> {
        // Released before the publish: the connect hook takes this lock while a publish waits.
        *lock(&self.held) = alarms.clone();
        match send(&self.publisher, alarms) {
            Ok(()) => alarms
                .iter()
                .filter(|(_, r)| r.clearing)
                .map(|(k, _)| k.clone())
                .collect(),
            Err(e) => {
                eprintln!("heimdall alarm topics: {e}");
                Vec::new()
            }
        }
    }
}

/// Forgets the clears [`Announcer::deliver`] answered. A key that has fired again since is kept.
pub fn delivered(alarms: &mut Alarms, cleared: &[String]) {
    alarms.retain(|k, r| !(r.clearing && cleared.contains(k)));
}

/// Each topic's value, or `None` to clear it. A topic two keys share is cleared only when
/// neither stands.
fn messages(alarms: &Alarms) -> Vec<(String, Option<Value>)> {
    let live: Vec<(String, Option<Value>)> = alarms
        .iter()
        .filter(|(_, r)| !r.clearing)
        .map(|(k, r)| {
            (
                topic(k),
                Some(json!({ "text": r.text, "since": r.since, "at": r.since })),
            )
        })
        .collect();
    let taken: BTreeSet<&String> = live.iter().map(|(t, _)| t).collect();
    let clears: Vec<(String, Option<Value>)> = alarms
        .iter()
        .filter(|(_, r)| r.clearing)
        .map(|(k, _)| topic(k))
        .filter(|t| !taken.contains(t))
        .map(|t| (t, None))
        .collect();
    live.into_iter().chain(clears).collect()
}

/// Stops at the first failure, so a broker that is not answering costs the pass one wait.
fn send(p: &Publisher, alarms: &Alarms) -> Result<(), PubError> {
    for (topic, value) in messages(alarms) {
        match value {
            Some(value) => p.publish(Class::State, &topic, &value)?,
            None => p.clear(&topic)?,
        }
    }
    p.flush(FLUSH)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t2k19mt)]
    #[test]
    fn a_key_is_one_topic_segment() {
        assert_eq!(
            topic("gate-red-streak/a+b#c"),
            "alarm/gate-red-streak-a-b-c"
        );
        assert_eq!(topic("builder-still:x"), "alarm/builder-still:x");
    }
}

#[cfg(test)]
mod declared {
    use super::*;

    #[test_id(tucgw3c)]
    #[test]
    fn heimdall_declares_alarms_cleared() {
        let publisher = spira_pub::Publisher::offline("heimdall").unwrap();
        let publisher = Announcer::new(publisher).publisher;
        assert_eq!(
            publisher.up_record()["ended"],
            serde_json::json!({"alarm/#": "clears"}),
        );
    }
}
