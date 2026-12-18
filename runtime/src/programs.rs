//! The boundary between the scheduler and the source programs it hosts: one message out, one reply
//! back. The wall-clock host sends it over a local socket; the simulation answers it with a double.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::event::EffectSpec;

/// The declaration a program ships in its own directory.
pub const DECLARATION_FILE: &str = "program.json";

/// What a program ships: the facts it publishes and the effects it runs, and the answer its
/// simulation double gives to each fact or effect by default.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Declaration {
    pub program: String,
    #[serde(default)]
    pub facts: Vec<String>,
    /// Effects a task requests by their own names, which the program runs.
    #[serde(default)]
    pub effects: Vec<String>,
    #[serde(default)]
    pub default_answers: BTreeMap<String, String>,
    /// A program that stays running: the host holds one instance, starts it again when it ends,
    /// and sends it this fact after each start. It may say things the scheduler did not ask for
    /// ([`Published`]).
    #[serde(default)]
    pub resident: Option<String>,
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
    /// What asked for the run, for the program's store calls to name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub because: Option<String>,
}

/// The answer to the message of the same `id`: the fact, or why there is none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Response {
    pub id: u64,
    pub ok: Option<String>,
    pub err: Option<String>,
    /// The store numbers the run's calls made and the highest they reached, where it said
    /// what asked and the store told it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub made: Option<(Vec<u64>, u64)>,
}

impl Response {
    /// The answer to `request`: `run` under what asked for it, with what its store calls made.
    pub fn to(request: &Request, run: impl FnOnce() -> Result<String, String>) -> Response {
        let ask = request.because.as_deref().map(ports::asker::Ask::new);
        let said = ports::asker::within(ask.clone(), run);
        Response {
            id: request.id,
            ok: said.as_ref().ok().cloned(),
            err: said.err(),
            made: ask
                .and_then(|a| a.answered())
                .map(|a| (a.revs.into_iter().collect(), a.seen)),
        }
    }
}

/// A line a resident program writes without being asked: an event for the scheduler to journal.
/// The program is told whether it was journaled by a [`Journaled`] line of the same `event`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Published {
    pub event: u64,
    pub id: String,
    pub stream: String,
    pub tag: String,
    pub body: String,
    /// Whether the program waits to hear the event journaled.
    pub wait: bool,
}

/// The scheduler's line back for a [`Published`] that asked to wait.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Journaled {
    pub event: u64,
    pub err: Option<String>,
}

/// The variable a host names its own life in to every program it starts: one value until the host
/// restarts, whatever it does with the program meanwhile.
pub const LIFE_ENV: &str = "SCHEDULER_LIFE";

/// The life a started program is in. One run by hand has no host to name it, and is its own.
pub fn host_life() -> String {
    std::env::var(LIFE_ENV).unwrap_or_else(|_| format!("hand-{}", std::process::id()))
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
    /// The message the effect `spec` is, when `program` runs the effect by its own name. It keeps
    /// the deadline the effect has: a run is not a read.
    pub fn run_of(spec: &EffectSpec, program: &str, now_ms: u64) -> Message {
        Message {
            program: program.into(),
            fact: spec.name.clone(),
            input: spec.input.clone(),
            now_ms,
            deadline_ms: spec.deadline_ms,
        }
    }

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

    /// Whether `program` runs the effect `name` by its own name.
    fn runs(&self, _program: &str, _name: &str) -> bool {
        false
    }

    /// Sends `message` and waits for its reply, under its deadline.
    fn ask(&self, message: &Message) -> Reply;

    /// The earliest virtual time a double has an event to publish; a real host publishes as its
    /// programs say, and has none.
    fn published_at(&self) -> Option<u64> {
        None
    }

    /// The events a double publishes at or before `now_ms`, in order.
    fn take_published(&self, _now_ms: u64) -> Vec<(u64, Published)> {
        vec![]
    }
}

/// `link` over the message `spec` is, if one of its programs runs the effect or publishes what
/// `spec` names.
pub fn route(link: &dyn Programs, spec: &EffectSpec, now_ms: u64) -> Option<Message> {
    let names = link.names();
    names
        .iter()
        .find(|program| link.runs(program, &spec.name))
        .map(|program| Message::run_of(spec, program, now_ms))
        .or_else(|| {
            names
                .iter()
                .find_map(|program| Message::of(spec, program, now_ms))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, dir: &str, file: &str, text: &str) {
        std::fs::create_dir_all(root.join(dir)).unwrap();
        std::fs::write(root.join(dir).join(file), text).unwrap();
    }

    #[test_id(tw3p8cj)]
    #[test]
    fn a_program_runs_a_request_under_what_asked_and_answers_with_what_its_store_calls_made() {
        let request = |because: Option<&str>| Request {
            id: 4,
            fact: "f".into(),
            input: String::new(),
            now_ms: 1,
            deadline_ms: 2,
            because: because.map(String::from),
        };
        let said = Response::to(&request(Some("ev-1")), || {
            let ask = ports::asker::current().expect("the run is asked for");
            assert_eq!(ask.because(), "ev-1");
            ask.hear([5, 6], 6);
            Ok("done".into())
        });
        assert_eq!(said.ok.as_deref(), Some("done"));
        assert_eq!(said.made, Some((vec![5, 6], 6)));
        let alone = Response::to(&request(None), || {
            assert!(ports::asker::current().is_none());
            Err("no".into())
        });
        assert_eq!((alone.err.as_deref(), alone.made), (Some("no"), None));
        let wire = serde_json::to_string(&request(None)).unwrap();
        assert!(
            !wire.contains("because"),
            "a program that predates it reads {wire}"
        );
        let old: Request = serde_json::from_str(&wire).unwrap();
        assert_eq!(old.because, None);
    }

    const B: &str = r#"{"program":"b","facts":["x"],"default_answers":{"x":"1"}}"#;
    const A: &str = r#"{"program":"a","facts":[]}"#;

    #[test_id(tp1pooe)]
    #[test]
    fn declarations_are_read_by_program_from_directories_that_ship_one_and_no_other() {
        let root = testkit::TempDir::new("declared-programs");
        write(root.path(), "z", DECLARATION_FILE, B);
        write(root.path(), "m", DECLARATION_FILE, A);
        write(root.path(), "plain", "Cargo.toml", "");
        write(
            root.path(),
            ".hidden",
            DECLARATION_FILE,
            r#"{"program":"h","facts":[]}"#,
        );
        write(
            root.path(),
            "target",
            DECLARATION_FILE,
            r#"{"program":"t","facts":[]}"#,
        );
        let found = declared(root.path()).unwrap();
        let names: Vec<_> = found.iter().map(|d| d.program.as_str()).collect();
        assert_eq!(names, ["a", "b"]);
        assert_eq!(found[1].default_answers["x"], "1");
    }

    #[test_id(tnca57e)]
    #[test]
    fn a_declaration_with_a_field_it_does_not_know_is_refused_naming_its_file() {
        let root = testkit::TempDir::new("declared-unknown");
        write(
            root.path(),
            "p",
            DECLARATION_FILE,
            r#"{"program":"p","facts":[],"fact":[]}"#,
        );
        let why = declared(root.path()).unwrap_err();
        assert!(
            why.contains("program.json") && why.contains("unknown field"),
            "{why}"
        );
    }
}
