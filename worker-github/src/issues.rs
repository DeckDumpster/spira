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

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    /// A dial whose publishers never reach a broker, counting the connects each makes.
    fn counting(connects: &Arc<Mutex<usize>>) -> Dial {
        let (connects, socket) = (connects.clone(), std::path::PathBuf::from("no-broker"));
        Dial::new(move |name| {
            let counted = connects.clone();
            let mut options = spira_pub::Options::new(
                socket.clone(),
                Arc::new(runtime::ports::VirtualClock::new(0)),
                Box::new(ports::SeededRng::new(1)),
            );
            options.connect_deadline = std::time::Duration::from_millis(1);
            options.log = Arc::new(move |line| {
                if line.contains("(connect)") {
                    *counted.lock().unwrap() += 1;
                }
            });
            spira_pub::Publisher::with(name, options)
        })
    }

    fn no_broker() -> Dial {
        Dial::new(|_| Err(spira_pub::PubError::Config("no broker here".into())))
    }

    #[test_id(tn7cz4a)]
    #[test]
    fn the_publisher_connects_once_however_many_times_the_first_turn_asks() {
        let connects = Arc::new(Mutex::new(0usize));
        let issues = Issues::dialing(counting(&connects));
        issues.connect();
        issues.connect();
        assert_eq!(*connects.lock().unwrap(), 1);
    }

    #[test_id(tv2k8dp)]
    #[test]
    fn with_no_broker_configured_connecting_does_nothing_and_a_publish_succeeds_unpublished() {
        let issues = Issues::dialing(no_broker());
        issues.connect();
        assert_eq!(
            issues.publish("{}"),
            Ok("not published: no broker configured".into())
        );
    }

    #[test_id(tq5m1ws)]
    #[test]
    fn the_first_intake_observe_the_program_runs_connects_the_issue_publisher_whatever_it_answers()
    {
        let connects = Arc::new(Mutex::new(0usize));
        let root = testkit::TempDir::new("github-issues-connect");
        let mut env = crate::run::tests::env(root.path(), &Default::default());
        env.issues = Issues::dialing(counting(&connects));
        let _ = crate::run::run(&env, deciders::intake_gh::OBSERVE, "{}");
        let _ = crate::run::run(&env, deciders::intake_gh::OBSERVE, "{}");
        assert_eq!(*connects.lock().unwrap(), 1);
    }

    #[test_id(tr4h9lf)]
    #[test]
    fn the_first_intake_observe_with_no_broker_configured_is_still_answered_by_the_program() {
        let root = testkit::TempDir::new("github-issues-nobroker");
        let mut env = crate::run::tests::env(root.path(), &Default::default());
        env.issues = Issues::dialing(no_broker());
        let said = crate::run::run(&env, deciders::intake_gh::OBSERVE, "{}");
        assert!(
            said.as_ref()
                .err()
                .is_none_or(|e| !e.contains("runs no effect")),
            "{said:?}"
        );
    }
}
