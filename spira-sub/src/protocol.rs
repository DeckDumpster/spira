//! The control socket: one JSON request line, one JSON reply line. After a `follow`'s or a
//! `receive`'s reply the socket carries deliveries until either side closes it: as plain lines
//! to a `follow`, and to a `receive` as one [`Delivery`] a line, each answered with an `ack`.
//! A `channel` is a `receive` that is also greeted: its attach queues the delivery `hello` does.
//! A `follow` is an observer: only a `receive`'s or a `channel`'s ack spends anything.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "lowercase")]
pub enum Request {
    Add {
        filter: String,
        note: String,
        once: bool,
        batch_s: Option<u64>,
    },
    Drop {
        id: String,
    },
    Set {
        id: String,
        batch_s: Option<u64>,
    },
    List,
    Follow,
    /// `session` is the one the deliveries are for, when the reader knows it.
    Receive {
        #[serde(default)]
        session: Option<String>,
    },
    Channel {
        #[serde(default)]
        session: Option<String>,
    },
    /// Counts what `run` has delivered as given to `session`, which the record must name.
    Adopt {
        session: String,
    },
    /// Queues one "channel attached" delivery for the attached acking reader.
    Hello,
    /// Whether a session is reading: answered with a [`Reading`] as JSON.
    Reading,
    /// Said on the `receive` stream that carried the delivery.
    Ack {
        seq: u64,
    },
}

/// Whether the session behind the acking reader takes what it is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReadingState {
    Reading,
    /// A line has waited past its deadline for the attached reader's ack.
    Unconfirmed,
    /// No acking reader is attached.
    Gone,
}

impl ReadingState {
    pub fn name(self) -> &'static str {
        match self {
            ReadingState::Reading => "reading",
            ReadingState::Unconfirmed => "unconfirmed",
            ReadingState::Gone => "gone",
        }
    }
}

/// What `subscriber/<name>/reading` holds, and a `reading` request is answered with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reading {
    pub state: ReadingState,
    /// When `state` was entered.
    pub since_ms: u64,
    /// The latest ack this `run` took.
    pub last_ack_ms: Option<u64>,
    /// Lines waiting for an ack.
    pub unacked: usize,
}

/// The last line to an acking reader whose place a newer one took. One that came back would
/// take it again, and the two would evict each other for ever.
pub const SUPERSEDED: &str = r#"{"superseded":true}"#;

/// One delivery on a `receive` stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Delivery {
    /// Rises, and no later `run` uses it again; what an ack names.
    pub seq: u64,
    /// The subscriptions it carries something of.
    pub subs: Vec<String>,
    /// What `follow` would print: a batch's header and lines are joined by newlines.
    pub text: String,
}

impl Request {
    pub fn name(&self) -> &'static str {
        match self {
            Request::Add { .. } => "add",
            Request::Drop { .. } => "drop",
            Request::Set { .. } => "set",
            Request::List => "list",
            Request::Follow => "follow",
            Request::Receive { .. } => "receive",
            Request::Channel { .. } => "channel",
            Request::Adopt { .. } => "adopt",
            Request::Hello => "hello",
            Request::Reading => "reading",
            Request::Ack { .. } => "ack",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Reply {
    /// The command's output, and what the caller should know about it.
    Done {
        out: String,
        warning: Option<String>,
    },
    /// The request itself is wrong: asking again cannot help.
    Refused(String),
    Failed(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t0fihzd)]
    #[test]
    fn a_channel_request_naming_no_session_parses_as_none() {
        assert_eq!(
            serde_json::from_str::<Request>(r#"{"cmd":"channel"}"#).unwrap(),
            Request::Channel { session: None }
        );
    }
}
