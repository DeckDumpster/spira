//! A saga is the record of one session: one entry per line, appended while the session runs.
//! An adapter writes it; everything that reads a session reads it and nothing else.
//!
//! A saga file holds one saga per attempt, each headed by the attempt's mark line. There is one
//! version, and a reader given another refuses it by name ([`Refusal`]).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

mod attempt;
mod call;
pub mod make;
pub mod time;
pub use attempt::{
    attempt_bytes, check_output, drop_unterminated, entries, read_attempt, read_ran, read_tail,
    read_tail_ran, Refusal,
};
pub use call::Call;

/// The one version. `spira/saga-version` carries it in a release, so an activation can tell.
pub const VERSION: u32 = 1;

/// The tool and model that ran, as a commit's trailer, the item's fact and every view say it.
pub fn ran(tool: &str, model: Option<&str>) -> String {
    format!("{tool} {}", model.unwrap_or("untold"))
}

/// The saga beside a session's raw log `<run>/<bead>.log`.
pub fn saga_path(log: &Path) -> PathBuf {
    log.with_extension("saga")
}

/// How much a tool told of a fact it may or may not report. What is untold is never guessed.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "told", content = "value", rename_all = "snake_case")]
pub enum Told<T> {
    Full(T),
    Part(T),
    #[default]
    Not,
}

impl<T> Told<T> {
    /// The fact as far as it was told; `None` when untold.
    pub fn value(&self) -> Option<&T> {
        match self {
            Told::Full(v) | Told::Part(v) => Some(v),
            Told::Not => None,
        }
    }

    /// Told in full when there is one, untold when there is none.
    pub fn of(v: Option<T>) -> Told<T> {
        v.map_or(Told::Not, Told::Full)
    }
}

/// How a call or a turn ended: one set at every level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Done,
    Failed,
    Refused,
    Stopped,
    TimedOut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Speaker {
    Spira,
    Agent,
    SubAgent,
}

/// The kind of a call, as the Agent Client Protocol names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Fetch,
    Think,
    Other,
}

/// What a message is: words said, thinking or a plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sort {
    #[default]
    Said,
    Thinking,
    Plan,
}

/// Who is busy behind a `still working` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Busy {
    Model,
    Command,
}

/// What Spira told the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Told2Agent {
    Mail,
    Amendment,
    Refusal,
}

/// Why a turn ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    Finished,
    AccountRefused { resets_at: Told<i64> },
    ApiError { status: Told<i64> },
    Cancelled,
    Limit,
    Error,
}

/// What a turn spent, as the tool reported it. `*_total` figures are the session's running
/// total; the rest are this turn's own.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Spent {
    pub duration_ms: Told<f64>,
    pub api_ms_total: Told<f64>,
    pub model_turns: Told<f64>,
    pub input_tokens: Told<f64>,
    pub cache_read_tokens: Told<f64>,
    pub output_tokens: Told<f64>,
    pub thinking_tokens: Told<f64>,
    pub cost_usd_total: Told<f64>,
}

/// What a tool says it can do. Spira decides from this, never from the tool's name.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Declares {
    /// The kinds of call it asks about before running them.
    pub asks_about: Vec<Kind>,
    pub refusal_carries_reason: bool,
    /// How a message reaches it mid-session.
    pub mid_session_messages: String,
    pub resumes: bool,
    pub exit_codes: bool,
    /// It does not ask before every call, or its own hook lets a call through when it crashes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_box: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "entry", rename_all = "snake_case")]
pub enum Body {
    SessionOpened {
        version: u32,
        tool: String,
        model: Told<String>,
        session: Told<String>,
        declares: Declares,
    },
    Message {
        speaker: Speaker,
        #[serde(default)]
        sort: Sort,
        text: String,
    },
    CallStarted {
        id: String,
        kind: Kind,
        /// The tool's own name for it.
        name: String,
        input: serde_json::Value,
        background: Told<bool>,
        speaker: Speaker,
    },
    CallEnded {
        id: String,
        outcome: Outcome,
        exit: Told<i64>,
        output: Told<String>,
    },
    StillWorking {
        busy: Busy,
        /// False for a sign of life that carries no progress: a clock ticking beside a command.
        moved: bool,
        /// The model request the agent is busy on.
        request: Told<String>,
        context_tokens: Told<i64>,
    },
    FromSpira {
        kind: Told2Agent,
        text: String,
    },
    TurnEnded {
        outcome: Outcome,
        why: Why,
        /// The tool's own word for how the turn ended.
        label: Told<String>,
        /// The tool's final words on the turn: its answer, or its refusal.
        detail: Told<String>,
        /// Absent for a refusal announced before the tool reported the turn's end.
        spent: Option<Spent>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// When it happened, in milliseconds since the epoch.
    pub at: i64,
    #[serde(flatten)]
    pub body: Body,
}

impl Entry {
    pub fn new(at: i64, body: Body) -> Entry {
        Entry { at, body }
    }

    /// The entry as it lies in a saga, newline included.
    pub fn line(&self) -> String {
        let mut l = serde_json::to_string(self).expect("an entry is plain data");
        l.push('\n');
        l
    }

    /// One line of a saga; `Err` says why it cannot be read.
    pub fn parse(line: &str) -> Result<Entry, String> {
        let v: serde_json::Value =
            serde_json::from_str(line).map_err(|e| format!("unreadable entry: {e}"))?;
        if v.get("entry").and_then(|e| e.as_str()) == Some("session_opened") {
            let version = v.get("version").and_then(serde_json::Value::as_u64);
            if version != Some(u64::from(VERSION)) {
                let got = version.map_or("untold".to_string(), |v| v.to_string());
                return Err(format!(
                    "saga version {got}, and this reader reads version {VERSION}"
                ));
            }
        }
        serde_json::from_value(v).map_err(|e| format!("unreadable entry: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    #[test_id(tys0gs7)]
    #[test]
    fn the_version_a_release_ships_is_the_one_its_readers_read() {
        let shipped = include_str!("../../spira/saga-version");
        assert_eq!(shipped.trim(), VERSION.to_string());
    }

    fn opened(version: u32) -> Entry {
        Entry::new(
            1,
            Body::SessionOpened {
                version,
                tool: "t".into(),
                model: Told::Not,
                session: Told::Full("s".into()),
                declares: Declares::default(),
            },
        )
    }

    #[test_id(tshnrnu)]
    #[test]
    fn an_entry_reads_back_as_it_was_written() {
        let e = opened(VERSION);
        assert_eq!(Entry::parse(e.line().trim_end()), Ok(e));
    }

    #[test_id(tlg9apl)]
    #[test]
    fn another_version_and_a_broken_line_are_refused_by_name() {
        let why = Entry::parse(opened(VERSION + 1).line().trim_end()).unwrap_err();
        assert!(why.contains("saga version 2"), "{why}");
        let why = Entry::parse(r#"{"type":"system"}"#).unwrap_err();
        assert!(why.contains("unreadable entry"), "{why}");
    }
}
