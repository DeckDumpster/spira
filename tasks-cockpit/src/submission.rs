//! The event shapes of the `submission` source: the operator's mail client submitted a message
//! over SMTP. The listener is the host's (`spira-runtime`'s `sources::submission`).

use std::time::Duration;

use runtime::event::{EventKind, EventKindTag};
use serde::{Deserialize, Serialize};

/// The source's registered name.
pub const NAME: &str = "submission";
/// The stream every submission event lands on.
pub const STREAM: &str = "submission";
pub const ACCEPTED: EventKindTag = "submission.accepted";
pub const REFUSED: EventKindTag = "submission.refused";
/// What the real source reads.
pub const BACKEND: &str = "smtp-submission";

pub const KEYS: &[&str] = &[
    "SPIRA_SUBMISSION_ADDR",
    "SPIRA_SUBMISSION_PORT",
    "SPIRA_SUBMISSION_CERT",
    "SPIRA_SUBMISSION_KEY",
    "SPIRA_SUBMISSION_PASSWORD_FILE",
    "SPIRA_SUBMISSION_USER",
    "SPIRA_SUBMISSION_FROM",
    "SPIRA_SUBMISSION_RCPT_DOMAIN",
    "SPIRA_METRICS_ENDPOINT",
];

/// The body of [`ACCEPTED`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Accepted {
    pub peer: String,
    pub user: String,
    pub from: String,
    pub to: Vec<String>,
    pub message_id: String,
    pub in_reply_to: Option<String>,
}

/// The body of [`REFUSED`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refused {
    pub peer: String,
    pub user: String,
    pub from: String,
    pub reason: String,
}

/// `submission/<message_id>`, or `submission/<peer>+<ts>` for a session with no message id.
pub fn submit_id(message_id: Option<&str>, peer: &str, ts: u64) -> String {
    match message_id {
        Some(m) if !m.is_empty() => format!("submission/{m}"),
        _ => format!("submission/{peer}+{ts}"),
    }
}

impl Accepted {
    pub fn event_kind(&self) -> EventKind {
        EventKind::new(ACCEPTED, &serde_json::to_string(self).unwrap_or_default())
    }
}

impl Refused {
    pub fn event_kind(&self) -> EventKind {
        EventKind::new(REFUSED, &serde_json::to_string(self).unwrap_or_default())
    }
}

/// How often a dormant source reads its config anew on its own, so a first configuration
/// written from outside the scheduler is picked up too.
pub const DORMANT_RECHECK: Duration = Duration::from_secs(60);
