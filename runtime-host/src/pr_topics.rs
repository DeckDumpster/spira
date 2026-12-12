//! The `pr/<repo>/<n>` topics of the pull requests the harness opened, published by the task that
//! read each pull request's state on the forge, right after its own read. A task remembers what
//! it published in its own carry ([`Told`]), publishes a change only, and hands the open ones to
//! its publisher at each observe, so a broker that kept nothing gets them again.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use spira_pub::{topics, Publisher};

use crate::resident_topics::ResidentTopics;

pub use task_kernel::pr_told::*;

/// The name every `pr/#`, `host/pressure`, `issue/#` and `run/#` publish goes out under: the one resident
/// source of those families, connected for the life of the process.
pub const SOURCE: &str = "spira-runtime";

const FAMILIES: &[&str] = &["pr/+/+", "host/pressure", "issue/+/+", "run/+/+"];

/// A publisher under `SOURCE`. Every one is built here: they share one presence record, so each
/// must announce the same families.
pub fn source_publisher(dial: &crate::dial::Dial) -> Result<Publisher, spira_pub::PubError> {
    let publisher = dial.publisher(SOURCE)?;
    publisher.resident_for(FAMILIES);
    declare(&publisher);
    Ok(publisher)
}

fn declare(publisher: &Publisher) {
    publisher.ended_values(
        spira_pub::Ended::Keeps,
        &[topics::PRS, topics::ISSUES, topics::RUNS],
    );
}

/// The task an observe is of and the open topics its input hands the publisher, when it carries
/// them as `tracked`: the observe runs in a program, and the publisher lives here.
pub fn tracked_in(spec: &runtime::event::EffectSpec) -> Option<(&str, Topics)> {
    #[derive(serde::Deserialize)]
    struct Carried {
        tracked: Topics,
    }
    let task = spec.name.strip_suffix(".observe")?;
    let carried: Carried = serde_json::from_str(&spec.input).ok()?;
    Some((task, carried.tracked))
}

/// The task a pull-request topic publish is of, when `spec` is one: the scheduler's publisher
/// holds the connection, so the publish is made here, whichever task asks.
pub fn topic_of(spec: &runtime::event::EffectSpec) -> Option<&str> {
    spec.name.strip_suffix(".pr_topic")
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
    dial: crate::dial::Dial,
    source: Mutex<Option<Option<Arc<PrTopics>>>>,
}

impl PrPublishers {
    pub fn dialing(dial: crate::dial::Dial) -> PrPublishers {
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

#[cfg(test)]
mod tests {
    use runtime::event::EffectSpec;

    use super::*;

    fn spec(name: &str, input: &str) -> EffectSpec {
        EffectSpec::keyed(name, name, input, 1_000)
    }

    #[test_id(tjvhm14)]
    #[test]
    fn an_observe_carrying_tracked_topics_hands_them_over_under_its_task_and_nothing_else_does() {
        let open = r#"{"read":true,"repos":{},"tracked":{"pr/r/9":{"state":"OPENED"}}}"#;
        let step = spec("queue.step.observe", open);
        let (task, topics) = tracked_in(&step).unwrap();
        assert_eq!(task, "queue.step");
        assert_eq!(topics["pr/r/9"]["state"], "OPENED");
        assert_eq!(
            tracked_in(&spec("publish.observe", open)).unwrap().0,
            "publish"
        );
        assert!(tracked_in(&spec("publish.settle", open)).is_none());
        assert!(tracked_in(&spec("publish.observe", r#"{"repos":{}}"#)).is_none());
        assert!(tracked_in(&spec("sift.observe", "sp-one")).is_none());
    }
}

#[cfg(test)]
mod declared {
    use super::*;

    #[test_id(t2i9tx4)]
    #[test]
    fn the_source_declares_pull_requests_issues_and_runs_kept() {
        let publisher = spira_pub::Publisher::offline("spira-runtime").unwrap();
        declare(&publisher);
        assert_eq!(
            publisher.up_record()["ended"],
            serde_json::json!({"pr/+/+": "keeps", "issue/+/+": "keeps", "run/+/+": "keeps"}),
        );
    }
}
