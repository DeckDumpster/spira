//! One report of a single act, as chatter on `watch/<writer>/event`, and which broker a writer
//! publishes on.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ports::{SeededRng, WallClock};

use crate::{Class, Ended, Options, PubError, Publisher};

/// A broker named by its socket reads no configured deadline, and a loaded host can take
/// longer than the configured default to accept; a socket with nothing listening still fails at once.
pub const NAMED_SOCKET_CONNECT_DEADLINE: Duration = Duration::from_secs(5);

/// Which broker a writer publishes on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Bus {
    /// The one the configuration names.
    #[default]
    Configured,
    /// The one on this socket, given up to [`NAMED_SOCKET_CONNECT_DEADLINE`] to answer.
    At(PathBuf),
    /// None: nothing is published.
    Off,
}

impl Bus {
    /// A publisher called `name`.
    pub fn publisher(&self, name: &str) -> Result<Publisher, PubError> {
        match self {
            Bus::Configured => Publisher::new(name),
            Bus::At(socket) => {
                let seed = ports::os_seed().map_err(PubError::Config)?;
                let mut options =
                    Options::new(socket, Arc::new(WallClock), Box::new(SeededRng::new(seed)));
                options.connect_deadline = NAMED_SOCKET_CONNECT_DEADLINE;
                Publisher::with(name, options)
            }
            Bus::Off => Err(PubError::Config(
                "this writer publishes on no broker".into(),
            )),
        }
    }
}

/// How long a writer that is about to exit gives the broker to take what it published.
pub const FLUSH: Duration = Duration::from_secs(2);

pub use conditions::{level, Report};

/// One writer of reports: where it publishes and the name it publishes as.
#[derive(Debug, Clone)]
pub struct Reporter {
    pub bus: Bus,
    pub name: String,
}

impl Reporter {
    /// `name` on the configured broker.
    pub fn new(name: &str) -> Reporter {
        Reporter {
            bus: Bus::Configured,
            name: name.to_string(),
        }
    }

    /// A publisher under this writer's name declaring that the retained values of `family` are
    /// of `kind`.
    pub fn publisher_ended(&self, kind: Ended, family: &str) -> Result<Publisher, PubError> {
        let publisher = self.bus.publisher(&self.name)?;
        publisher.ended_values(kind, &[family]);
        Ok(publisher)
    }

    /// `value` retained on `topic`, or with none the topic's value forgotten; `Ok` once the
    /// broker has taken it.
    pub fn retain(&self, topic: &str, value: Option<&serde_json::Value>) -> Result<(), PubError> {
        retain_on(&self.bus.publisher(&self.name)?, topic, value)
    }

    /// [`Reporter::retain`] for a writer whose file is authoritative: a publish that fails is
    /// logged and changes nothing, and a writer on no broker says nothing.
    pub fn say(&self, topic: &str, value: Option<&serde_json::Value>) {
        if self.bus == Bus::Off {
            return;
        }
        if let Err(e) = self.retain(topic, value) {
            eprintln!("{}: {topic} not delivered: {e}", self.name);
        }
    }

    /// One report as chatter on `watch/<name>/event`. `Err` is a report the broker did not take;
    /// it is already logged.
    pub fn report(&self, text: &str, at: u64) -> Result<(), String> {
        let topic = format!("watch/{}/event", self.name);
        let sent = self.bus.publisher(&self.name).and_then(|p| {
            p.publish(
                Class::Chatter,
                &topic,
                &serde_json::json!(Report::new(text, at)),
            )?;
            p.flush(FLUSH)
        });
        sent.map_err(|e| {
            let why = format!("{topic} not delivered: {e}");
            eprintln!("{why}");
            why
        })
    }
}

/// [`Reporter::retain`] over a publisher the caller dialled.
pub fn retain_on(
    publisher: &Publisher,
    topic: &str,
    value: Option<&serde_json::Value>,
) -> Result<(), PubError> {
    retain_within(
        publisher,
        topic,
        value,
        flush_for(publisher.connect_deadline()),
    )
}

/// A broker allowed longer than [`FLUSH`] to answer is allowed as long to take a value.
fn flush_for(connect_deadline: Duration) -> Duration {
    FLUSH.max(connect_deadline)
}

/// [`retain_on`] giving the broker `flush` to take the value.
pub fn retain_within(
    publisher: &Publisher,
    topic: &str,
    value: Option<&serde_json::Value>,
    flush: Duration,
) -> Result<(), PubError> {
    match value {
        Some(value) => publisher.publish(Class::State, topic, value)?,
        None => publisher.clear(topic)?,
    }
    publisher.flush(flush)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tsakaiy)]
    #[test]
    fn a_report_takes_the_most_urgent_priority_word_in_its_text() {
        assert_eq!(level("P2 stall, then P0 outage"), "P0");
        assert_eq!(level("no priority here, P9 neither"), "P2");
    }

    #[test_id(tmj3xq0)]
    #[test]
    fn a_writer_gives_the_broker_as_long_to_take_a_value_as_to_answer() {
        let patient = Duration::from_secs(60);
        assert_eq!(flush_for(patient), patient);
        assert_eq!(flush_for(crate::CONNECT_DEADLINE), FLUSH);
    }

    #[test_id(txvinh0)]
    #[test]
    fn a_writer_on_no_broker_says_its_report_went_nowhere() {
        let off = Reporter {
            bus: Bus::Off,
            name: "w".into(),
        };
        assert!(off
            .report("text", 1)
            .unwrap_err()
            .starts_with("watch/w/event not delivered"));
    }
}
