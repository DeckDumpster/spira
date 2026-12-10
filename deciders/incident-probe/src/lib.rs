//! What `incident.probe` decides: one test note through the alarm path each tick, keyed by the tick.
//! The look at the last attempt is the answer to [`OBSERVE`]; the send is a request the mail worker
//! runs.

use decider::{Decider, Decision, Effect, Event, Input, Outcome, Request, Values};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "incident.probe";
pub const STREAM: &str = "task.incident.probe";
pub const TICK: &str = "incident.probe.tick";
pub const STATE: &str = "incident.probe.state";

pub const OBSERVE: &str = "incident.probe.observe";
pub const SEND: &str = "incident.probe.send";
pub const EFFECTS: &[&str] = &[OBSERVE, SEND];
pub const KEYS: &[&str] = &["SPIRA_RUN"];

pub const CADENCE_MS: u64 = 3_600_000;
pub const OBSERVE_DEADLINE_MS: u64 = 5_000;
pub const SEND_DEADLINE_MS: u64 = 30_000;

pub const MAILBOX: &str = "alarms-probe";
pub const SUBJECT: &str = "alarms probe of the primary delivery path";
pub const BODY: &str =
    "## Note\nThe alarms component's hourly probe: the primary path delivered this.\n";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Attempt {
    Delivered { id: String },
    Failed { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Probe {
    pub at: u64,
    pub outcome: Attempt,
}

/// What [`OBSERVE`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub last_probe: Option<Probe>,
}

/// What [`SEND`] is asked: the note, under the tick's key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Send {
    pub key: String,
    pub mailbox: String,
    pub subject: String,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub run: String,
    pub mailbox: String,
}

impl Config {
    /// Refuses a mailbox other than the probe's own: the probe proves the primary path to it alone.
    pub fn new(run: &str, mailbox: &str) -> Result<Config, String> {
        if mailbox != MAILBOX {
            return Err(format!("{NAME}: mailbox {mailbox} is not {MAILBOX}"));
        }
        Ok(Config {
            run: run.to_string(),
            mailbox: mailbox.to_string(),
        })
    }
}

#[derive(Default)]
pub struct Decide;

fn quiet() -> Decision<()> {
    Decision {
        effects: vec![],
        carry: (),
        next_wake_ms: None,
    }
}

impl Decider for Decide {
    type State = ();
    type Config = Config;

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Config::new(values.get("SPIRA_RUN")?, MAILBOX)
    }

    fn declares(&self) -> &[decider::Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, (), Config>) -> Decision<()> {
        match input.event {
            Event::Woke => Decision {
                effects: vec![Effect::Probe(Request {
                    name: OBSERVE.into(),
                    key: OBSERVE.into(),
                    input: input.now_ms.to_string(),
                    deadline_ms: OBSERVE_DEADLINE_MS,
                })],
                carry: (),
                next_wake_ms: Some(input.now_ms + CADENCE_MS),
            },
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(body),
            } if asked.name == OBSERVE && serde_json::from_str::<Snapshot>(body).is_ok() => {
                let key = format!("incident_probe/{}", asked.input);
                let send = Send {
                    key: key.clone(),
                    mailbox: input.config.mailbox.clone(),
                    subject: SUBJECT.into(),
                    body: BODY.into(),
                };
                Decision {
                    effects: vec![Effect::Request(Request {
                        name: SEND.into(),
                        key,
                        input: serde_json::to_string(&send).unwrap_or_default(),
                        deadline_ms: SEND_DEADLINE_MS,
                    })],
                    carry: (),
                    next_wake_ms: None,
                }
            }
            _ => quiet(),
        }
    }
}

#[cfg(test)]
mod tests;
