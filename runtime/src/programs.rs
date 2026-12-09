//! The boundary between the scheduler and the source programs it hosts: one message out, one reply
//! back. The wall-clock host sends it over a local socket; the simulation answers it with a double.

use crate::event::EffectSpec;

/// The longest a message may wait for its reply (`law-calls-have-deadlines`).
pub const DEADLINE_MAX_MS: u64 = 5_000;

/// The name of the effect that asks `program` for `fact`.
pub fn effect_name(program: &str, fact: &str) -> String {
    format!("{program}.{fact}")
}

/// One message to a source program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub program: String,
    pub fact: String,
    pub input: String,
    /// Epoch milliseconds, as the scheduler's clock says.
    pub now_ms: u64,
    pub deadline_ms: u64,
}

impl Message {
    /// The message the effect `spec` is, when `program` is one that publishes the fact it names.
    pub fn of(spec: &EffectSpec, program: &str, now_ms: u64) -> Option<Message> {
        let fact = spec.name.strip_prefix(program)?.strip_prefix('.')?;
        Some(Message {
            program: program.into(),
            fact: fact.into(),
            input: spec.input.clone(),
            now_ms,
            deadline_ms: spec.deadline_ms.min(DEADLINE_MAX_MS),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    Answered(String),
    /// The program exited, did not answer by the deadline, or could not be started: the error names
    /// the program and what happened.
    Failed(String),
    /// No reply yet. Only a double returns it, to hold virtual time where it is.
    Withheld,
}

pub trait Programs: Send + Sync {
    /// The programs it hosts, by name.
    fn names(&self) -> Vec<String>;

    /// Sends `message` and waits for its reply, under its deadline.
    fn ask(&self, message: &Message) -> Reply;
}

/// `link` over the message `spec` is, if one of its programs publishes what `spec` names.
pub fn route(link: &dyn Programs, spec: &EffectSpec, now_ms: u64) -> Option<Message> {
    link.names()
        .iter()
        .find_map(|program| Message::of(spec, program, now_ms))
}
