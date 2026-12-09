//! A resident publisher of retained state topics: what it has published is what it publishes
//! again to a broker that comes back.

use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::Value;
use spira_pub::{Class, PubError, Publisher};

/// Topic to payload.
pub use task_kernel::pr_told::Topics;

fn replace(held: &mut Topics, topics: Topics) -> Topics {
    let unsaid = topics
        .iter()
        .filter(|(t, _)| !held.contains_key(*t))
        .map(|(t, v)| (t.clone(), v.clone()))
        .collect();
    *held = topics;
    unsaid
}

fn parse(input: &str) -> Result<Topics, String> {
    serde_json::from_str(input).map_err(|e| e.to_string())
}

pub struct ResidentTopics {
    publisher: Publisher,
    held: Arc<Mutex<Topics>>,
}

fn lock(m: &Mutex<Topics>) -> MutexGuard<'_, Topics> {
    m.lock().unwrap_or_else(|e| e.into_inner()) // loop-safe: taken only by effects on the pool and the publisher thread
}

impl ResidentTopics {
    pub fn new(publisher: Publisher) -> ResidentTopics {
        let held = Arc::new(Mutex::new(Topics::new()));
        let republish = held.clone();
        publisher.resident();
        publisher.on_connect(move |again| {
            for (topic, payload) in lock(&republish).iter() {
                // A refusal is the publisher's to log; nothing here can mend it.
                let _ = again.publish(Class::State, topic, payload);
            }
        });
        ResidentTopics { publisher, held }
    }

    /// Replaces what a reconnect republishes, without publishing it, and answers the topics it
    /// names that were not held before.
    pub fn hold(&self, topics: Topics) -> Topics {
        replace(&mut lock(&self.held), topics)
    }

    pub fn connect(&self) {
        // A failure is logged by the publisher.
        let _ = self.publisher.connect();
    }

    /// Publishes the topics in `input`. A broker that cannot be reached is logged by the
    /// publisher and is not the effect's failure: the state goes out on reconnect.
    pub fn publish(&self, input: &str) -> Result<String, String> {
        let topics = parse(input)?;
        let sent = topics
            .iter()
            .filter(|(topic, payload)| self.publisher.publish(Class::State, topic, payload).is_ok())
            .count();
        let total = topics.len();
        // Held only after the publishes: the connect hook takes this lock while they wait.
        lock(&self.held).extend(topics);
        Ok(format!("published {sent} of {total} topic(s)"))
    }

    /// Publishes one topic. A broker that cannot be reached is handed it on reconnect; a message
    /// that will never go is the caller's failure, and is not held.
    pub fn publish_one(&self, topic: &str, payload: &Value) -> Result<(), String> {
        match self.publisher.publish(Class::State, topic, payload) {
            Ok(()) | Err(PubError::Unreachable { .. } | PubError::Timeout) => {
                lock(&self.held).insert(topic.to_string(), payload.clone());
                Ok(())
            }
            Err(e) => Err(e.to_string()),
        }
    }

    /// Waits for the broker to take what is queued.
    pub fn flush(&self, deadline: std::time::Duration) -> Result<(), String> {
        self.publisher.flush(deadline).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn topics(pairs: &[(&str, Value)]) -> Topics {
        pairs
            .iter()
            .map(|(t, v)| (t.to_string(), v.clone()))
            .collect()
    }

    #[test_id(twgap4g)]
    #[test]
    fn holding_answers_only_the_topics_not_held_before() {
        let mut held = topics(&[("a", json!(1))]);
        let unsaid = replace(&mut held, topics(&[("a", json!(2)), ("b", json!(3))]));
        assert_eq!(unsaid, topics(&[("b", json!(3))]));
    }

    #[test_id(tckm1re)]
    #[test]
    fn holding_replaces_what_was_held_so_a_dropped_topic_is_not_republished() {
        let mut held = topics(&[("a", json!(1)), ("b", json!(2))]);
        replace(&mut held, topics(&[("b", json!(5))]));
        assert_eq!(held, topics(&[("b", json!(5))]));
    }

    #[test_id(t9x1v6d)]
    #[test]
    fn a_topic_held_again_with_a_new_payload_is_not_unsaid() {
        let mut held = topics(&[("a", json!(1))]);
        assert!(replace(&mut held, topics(&[("a", json!(9))])).is_empty());
    }

    #[test_id(tj940km)]
    #[test]
    fn publish_input_is_a_json_object_of_topic_to_payload() {
        assert_eq!(
            parse(r#"{"t":{"k":1}}"#).unwrap(),
            topics(&[("t", json!({"k": 1}))])
        );
    }

    #[test_id(tggn6qz)]
    #[test]
    fn publish_input_that_is_not_that_object_is_refused() {
        assert!(parse("[1]").is_err());
    }
}
