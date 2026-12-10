//! The publisher of `issue/<repo>/<n>`, built at its first use.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use runtime_host::dial::Dial;
use runtime_host::resident_topics::ResidentTopics;

pub struct Issues {
    dial: Dial,
    topics: OnceLock<Option<ResidentTopics>>,
    asked_to_connect: AtomicBool,
}

impl Issues {
    pub fn dialing(dial: Dial) -> Issues {
        Issues {
            dial,
            topics: OnceLock::new(),
            asked_to_connect: AtomicBool::new(false),
        }
    }

    fn topics(&self) -> Option<&ResidentTopics> {
        self.topics
            .get_or_init(|| {
                self.dial
                    .publisher("intake.gh")
                    .inspect_err(|e| eprintln!("intake.gh: nothing will be published: {e}"))
                    .ok()
                    .map(ResidentTopics::new)
            })
            .as_ref()
    }

    /// The first call connects, so `publisher/intake.gh` reads up before any issue moves; the
    /// publisher reconnects by itself after that. Asked once: a down broker must not make every
    /// observe wait out the connect deadline.
    pub fn connect(&self) {
        if let Some(topics) = self.topics() {
            if !self.asked_to_connect.swap(true, Ordering::SeqCst) {
                topics.connect();
            }
        }
    }

    pub fn publish(&self, input: &str) -> Result<String, String> {
        crate::intake_gh::run_publish(self.topics(), input)
    }
}
