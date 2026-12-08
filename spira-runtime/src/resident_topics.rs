//! A resident publisher of retained state topics: what it has published is what it publishes
//! again to a broker that comes back.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::Value;
use spira_pub::{Class, PubError, Publisher};

/// Topic to payload.
pub type Topics = BTreeMap<String, Value>;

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
        let mut held = lock(&self.held);
        let unsaid = topics
            .iter()
            .filter(|(t, _)| !held.contains_key(*t))
            .map(|(t, v)| (t.clone(), v.clone()))
            .collect();
        *held = topics;
        unsaid
    }

    pub fn connect(&self) {
        // A failure is logged by the publisher.
        let _ = self.publisher.connect();
    }

    /// Publishes the topics in `input`. A broker that cannot be reached is logged by the
    /// publisher and is not the effect's failure: the state goes out on reconnect.
    pub fn publish(&self, input: &str) -> Result<String, String> {
        let topics: Topics = serde_json::from_str(input).map_err(|e| e.to_string())?;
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
