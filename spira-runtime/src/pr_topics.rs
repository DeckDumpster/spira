//! pr-notify's publisher: the effects that put `pr/<repo>/<n>` on the broker, off the loop.
//! What it would republish to a broker that comes back is the carry of the latest observe,
//! with every publish since on top.

use std::sync::atomic::{AtomicBool, Ordering};

use spira_pub::Publisher;

use crate::resident_topics::ResidentTopics;
use crate::watchers::pr_notify::{carried_topics, Carry};

pub struct PrTopics {
    topics: ResidentTopics,
    asked_to_connect: AtomicBool,
}

impl PrTopics {
    pub fn new(publisher: Publisher) -> PrTopics {
        PrTopics { topics: ResidentTopics::new(publisher), asked_to_connect: AtomicBool::new(false) }
    }

    /// Takes the carried state an observe was asked with. The first call that has any connects,
    /// so a restarted process republishes it; the publisher reconnects by itself after that.
    pub fn track(&self, carry: &str) {
        let Ok(carry) = serde_json::from_str::<Carry>(carry) else { return };
        let tracked = carried_topics(&carry);
        let any = !tracked.is_empty();
        self.topics.hold(tracked);
        if any && !self.asked_to_connect.swap(true, Ordering::SeqCst) {
            self.topics.connect();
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
