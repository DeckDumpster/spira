//! The `pr/<repo>/<n>` topics of the pull requests the harness opened, published by the task that
//! read each pull request's state on the forge, right after its own read. A task remembers what
//! it published in its own carry ([`Told`]), publishes a change only, and hands the open ones to
//! its publisher at each observe, so a broker that kept nothing gets them again.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spira_pub::Publisher;

use crate::resident_topics::{ResidentTopics, Topics};
use crate::tasks::a::kit::Act;

pub const OPENED: &str = "OPENED";
pub const FAIL_RED: &str = "FAIL RED";
pub const GREEN: &str = "GREEN";
pub const MERGED: &str = "MERGED";
pub const CLOSED: &str = "CLOSED";

/// The state an open pull request is in, from the word its checks give.
pub fn open_state(check: &str) -> &'static str {
    match check {
        "red" => FAIL_RED,
        "green" => GREEN,
        _ => OPENED,
    }
}

pub fn topic_of(repo: &str, pr: u64) -> String {
    format!("pr/{repo}/{pr}")
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    pub state: String,
    /// The failing check names, empty unless `state` is `FAIL RED`.
    pub fail: String,
    /// When the state began.
    pub at: u64,
}

impl Held {
    fn payload(&self, sha: &str) -> Value {
        json!({ "state": self.state, "sha": sha, "at": self.at, "fail": self.fail })
    }

    fn terminal(&self) -> bool {
        self.state == MERGED || self.state == CLOSED
    }
}

/// How many finished pull requests a task remembers, so one told twice is told once.
const FINISHED_KEPT: usize = 16;

fn names(fail: &str) -> std::collections::BTreeSet<&str> {
    fail.split(',').collect()
}

/// What one task has published of one repository's pull requests.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Told(BTreeMap<u64, Held>);

impl Told {
    /// Notes that PR `pr` is now in `state` and answers the topic that says so, or `None` when
    /// it was already told: a red one is told again only when its set of failing checks changes.
    pub fn say(
        &mut self,
        repo: &str,
        pr: u64,
        state: &str,
        sha: &str,
        fail: &str,
        now: u64,
    ) -> Option<Topics> {
        let fail = if state == FAIL_RED { fail } else { "" };
        let held = self.0.get(&pr);
        let same = held.filter(|h| h.state == state);
        let renamed = state == FAIL_RED
            && same.is_some_and(|h| !fail.is_empty() && names(&h.fail) != names(fail));
        if same.is_some() && !renamed {
            return None;
        }
        let at = same.map_or(now, |h| h.at);
        let now_held = Held {
            state: state.into(),
            fail: fail.into(),
            at,
        };
        let topics: Topics = [(topic_of(repo, pr), now_held.payload(sha))].into();
        self.0.insert(pr, now_held);
        let mut finished: Vec<u64> = self
            .0
            .iter()
            .filter(|(_, h)| h.terminal())
            .map(|(n, _)| *n)
            .collect();
        while finished.len() > FINISHED_KEPT {
            self.0.remove(&finished.remove(0));
        }
        Some(topics)
    }

    /// Drops the open pull requests but `keep`: a record that names another has left them behind.
    pub fn forget_open_except(&mut self, keep: u64) {
        self.0.retain(|n, h| *n == keep || h.terminal());
    }

    /// The open pull requests, as a publisher that was restarted must say them again.
    pub fn open_topics(&self, repo: &str) -> Topics {
        self.0
            .iter()
            .filter(|(_, h)| !h.terminal())
            .map(|(n, h)| (topic_of(repo, *n), h.payload("")))
            .collect()
    }
}

/// The publish of `topics` by effect `effect`, the one a task's Act table names for itself.
pub fn act(effect: &str, topics: &Topics) -> Act {
    let input = serde_json::to_string(topics).unwrap_or_default();
    let first = topics.keys().next().map(String::as_str).unwrap_or_default();
    Act::new(
        effect,
        format!("{first}:{:016x}", runtime::event::fnv1a(&input)),
    )
    .with_input(input)
}

/// The name every task's pr/# publishes go out under: the one resident source of the family,
/// connected for the life of the process.
pub const SOURCE: &str = "spira-runtime";

const FAMILIES: &[&str] = &["pr/+/+"];

/// A publisher under `SOURCE`. Every one is built here: they share one presence record, so each
/// must announce the same families.
pub fn source_publisher(dial: &crate::compose::Dial) -> Result<Publisher, spira_pub::PubError> {
    let publisher = dial.publisher(SOURCE)?;
    publisher.resident_for(FAMILIES);
    Ok(publisher)
}

/// The publisher of every task's pr/# topics: the topics each task holds open are what a
/// reconnect says again.
pub struct PrTopics {
    topics: ResidentTopics,
    open: Mutex<BTreeMap<String, Topics>>,
}

impl PrTopics {
    pub fn new(publisher: Publisher) -> PrTopics {
        let topics = ResidentTopics::new(publisher);
        topics.connect();
        PrTopics {
            topics,
            open: Mutex::new(BTreeMap::new()),
        }
    }

    /// Takes the open topics `task`'s observe was asked with, holds every task's, and says those
    /// not held before: the publisher is connected already, so a reconnect is not what says them.
    pub fn track(&self, task: &str, tracked: Topics) {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner()); // loop-safe: taken only by effects on the pool
        open.insert(task.into(), tracked);
        let unsaid = self.topics.hold(
            open.values()
                .flatten()
                .map(|(t, v)| (t.clone(), v.clone()))
                .collect(),
        );
        drop(open);
        if !unsaid.is_empty() {
            let _ = self
                .topics
                .publish(&serde_json::to_string(&unsaid).unwrap_or_default()); // a refusal is logged by the publisher
        }
    }

    /// As [`ResidentTopics::publish`].
    pub fn publish(&self, input: &str) -> Result<String, String> {
        self.topics.publish(input)
    }

    /// Waits for the broker to take what is queued.
    pub fn flush(&self, deadline: std::time::Duration) -> Result<(), String> {
        self.topics.flush(deadline)
    }
}

/// The one publisher, built at first use; with no broker configured nothing is published.
#[derive(Default)]
pub struct PrPublishers {
    dial: crate::compose::Dial,
    source: Mutex<Option<Option<Arc<PrTopics>>>>,
}

impl PrPublishers {
    pub fn dialing(dial: crate::compose::Dial) -> PrPublishers {
        PrPublishers {
            dial,
            source: Mutex::default(),
        }
    }

    /// The publisher, in place of the one built from the configured broker.
    pub fn install(&self, topics: PrTopics) -> Arc<PrTopics> {
        let topics = Arc::new(topics);
        *self.source.lock().unwrap_or_else(|e| e.into_inner()) = Some(Some(topics.clone())); // loop-safe: taken only by effects on the pool
        topics
    }

    fn get(&self) -> Option<Arc<PrTopics>> {
        let mut held = self.source.lock().unwrap_or_else(|e| e.into_inner()); // loop-safe: taken only by effects on the pool
        let build = || {
            source_publisher(&self.dial)
                .inspect_err(|e| eprintln!("{SOURCE}: nothing will be published: {e}"))
                .ok()
                .map(|p| Arc::new(PrTopics::new(p)))
        };
        held.get_or_insert_with(build).clone()
    }

    pub fn track(&self, task: &str, tracked: Topics) {
        if let Some(topics) = self.get() {
            topics.track(task, tracked);
        }
    }

    pub fn publish(&self, _task: &str, input: &str) -> Result<String, String> {
        self.get().map_or_else(
            || Ok("not published: no broker configured".into()),
            |t| t.publish(input),
        )
    }
}

/// Each task that reads a pull request publishes `pr/<repo>/<n>` to the broker.
pub fn declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{Declared, Delivery};
    use crate::tasks::a::{publish, queue_step};
    vec![
        Declared {
            delivers: Delivery::Topic {
                family: "pr/<repo>/<n>",
                sample: "pr/probe/1",
            },
            drive: |h, _| crate::compose::publish_topic(h, queue_step::PR_TOPIC, "pr/probe/1"),
        },
        Declared {
            delivers: Delivery::Topic {
                family: "pr/<repo>/<n>",
                sample: "pr/probe/2",
            },
            drive: |h, _| crate::compose::publish_topic(h, publish::PR_TOPIC, "pr/probe/2"),
        },
    ]
}

