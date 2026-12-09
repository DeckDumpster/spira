//! The boundary between the scheduler and the source programs it hosts: one message out, one reply
//! back. The wall-clock host sends it over a local socket; the simulation answers it with a double.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::event::EffectSpec;

/// The declaration a program ships in its own directory.
pub const DECLARATION_FILE: &str = "program.json";

/// What a program ships: the facts it publishes, and the answer its simulation double gives to
/// each by default.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Declaration {
    pub program: String,
    pub facts: Vec<String>,
    #[serde(default)]
    pub default_answers: BTreeMap<String, String>,
}

/// The declarations in the directories directly under `root`, by program. A hidden directory and
/// `target` hold none.
pub fn declared(root: &Path) -> Result<Vec<Declaration>, String> {
    let mut found = vec![];
    for entry in std::fs::read_dir(root).map_err(|e| format!("{}: {e}", root.display()))? {
        let dir = entry.map_err(|e| e.to_string())?.path();
        let name = dir.file_name().map(|n| n.to_string_lossy().into_owned());
        if name.is_none_or(|n| n.starts_with('.') || n == "target") {
            continue;
        }
        let file = dir.join(DECLARATION_FILE);
        if !file.is_file() {
            continue;
        }
        let text =
            std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        found.push(serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?);
    }
    found.sort_by(|a: &Declaration, b| a.program.cmp(&b.program));
    Ok(found)
}

/// One message on a program's socket, a line of JSON. Its `input` and its answer are the program's
/// own to define; the scheduler carries them as text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    pub fact: String,
    pub input: String,
    /// Epoch milliseconds, as the scheduler's clock says when it sent the message.
    pub now_ms: u64,
    pub deadline_ms: u64,
}

/// The answer to the message of the same `id`: the fact, or why there is none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Response {
    pub id: u64,
    pub ok: Option<String>,
    pub err: Option<String>,
}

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
