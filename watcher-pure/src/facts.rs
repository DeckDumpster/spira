//! What the watcher source program publishes, and what a decider asks it to run. The names are
//! the effect names `<program>.<fact>` the scheduler routes to the program.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const PROGRAM: &str = "source-watchers";
pub const ROWS: &str = "source-watchers.rows";
pub const HEALTH: &str = "source-watchers.health";
pub const MAIL: &str = "source-watchers.mail";
pub const ASK: &str = "source-watchers.ask";
pub const SOP_MATCH: &str = "source-watchers.sop_match";
pub const SOP_RESULT: &str = "source-watchers.sop_result";
pub const MAIL_CHECK: &str = "source-watchers.mail_check";

/// The longest a message to the program may wait: the most the scheduler allows.
pub const DEADLINE_MS: u64 = 5_000;
/// The least time between two turns of a watcher decider.
pub const CADENCE_MS: u64 = 300_000;

pub const BACKLOG_DECIDER: &str = "inbox-backlog";
pub const HEALTH_DECIDER: &str = "inbox-health";
pub const MAIL_DECIDER: &str = "inbox-mail";
pub const SOP_DECIDER: &str = "inbox-sop";
pub const LEFTOVER_DECIDER: &str = "session-leftover-check";
/// The event a decider hands the SOP match its candidates with.
pub const OFFER_TAG: &str = "inbox-sop.offer";

/// One active row of the manifest and its overlays, as its log and cursor stand.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowFacts {
    pub name: String,
    pub kind: String,
    pub lines: u64,
    pub cursor: u64,
    /// The unread chunk past the cursor.
    pub unread: Vec<String>,
    /// Which of `unread` match the actionable pattern, as indexes in ascending order.
    pub actionable: Vec<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rows {
    pub rows: Vec<RowFacts>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Health {
    Ok,
    Degraded(String),
}

/// What an `extern` row's unit and health assertion showed, and whether the world is halted.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthFacts {
    pub halted: bool,
    /// unit → (ActiveState, NRestarts).
    pub units: BTreeMap<String, (String, u64)>,
    pub health: BTreeMap<String, Health>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailInputs {
    pub fingerprint: String,
    /// Epoch seconds, one per unread mailbox, ascending.
    pub due: Vec<u64>,
}

/// `inputs` is `None` when the mail check's configuration did not resolve: the check is asked,
/// and says why.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailFacts {
    pub inputs: Option<MailInputs>,
}

/// The mail check's input, and the carry once that check succeeded: what it saw, and when it was
/// asked (epoch seconds), so a due time at or before `at` is not asked about again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailCheck {
    pub fingerprint: String,
    pub at: u64,
}

/// Who offered a candidate: one of the two asks, or the leftover check, which asks nothing and
/// wants to be told what was run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AskKind {
    Backlog,
    Health,
    Leftover,
}

impl AskKind {
    pub fn decider(self) -> &'static str {
        match self {
            AskKind::Backlog => BACKLOG_DECIDER,
            AskKind::Health => HEALTH_DECIDER,
            AskKind::Leftover => LEFTOVER_DECIDER,
        }
    }

    /// The stream of the decider that made the offer, where the verdicts are handed back.
    pub fn stream(self) -> String {
        format!("watch.{}", self.decider())
    }

    /// The event the decider hears the verdicts as.
    pub fn verdicts_tag(self) -> String {
        format!("{}.verdicts", self.decider())
    }
}

/// One row that is stale or degraded past `SPIRA_NOTIFY_AGE`, offered to a SOP before it is
/// asked: `key` names the incident across passes, `payload` is what `sop match` reads, and
/// `evidence` is the row's block of the ask.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub kind: AskKind,
    pub row: String,
    pub key: String,
    pub payload: String,
    pub evidence: String,
}

/// The SOP match's input: the candidates of one half, and which half made the offer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    pub from: AskKind,
    pub candidates: Vec<Candidate>,
}

/// The attempt's verdict for one candidate, in offer order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tried {
    pub handled: bool,
    pub note: Option<String>,
}

/// The answer to `sop_match`: the attempt was started under this id, and runs on after the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Started {
    pub id: u64,
}

/// The answer to `sop_result`, which asks how the attempt of an id stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Attempt {
    Pending,
    /// The verdicts, in offer order.
    Done(Vec<Tried>),
    /// The program has no such attempt: it was started again since, or the result was taken.
    Unknown,
}

/// What the SOP match hands back to the decider that offered: the offer and a verdict for each
/// candidate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdicts {
    pub offer: Offer,
    pub tried: Vec<Tried>,
}

/// The operator question, and the fingerprint the carry is stamped with once it is accepted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ask {
    pub kind: AskKind,
    pub fingerprint: String,
    pub subject: String,
    pub default: String,
    pub body: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tvj7qtj)]
    #[test]
    fn each_message_is_named_for_the_program_that_runs_it() {
        for name in [ROWS, HEALTH, MAIL, ASK, SOP_MATCH, SOP_RESULT, MAIL_CHECK] {
            assert!(name.starts_with(&format!("{PROGRAM}.")), "{name}");
        }
    }

    #[test_id(tidpji3)]
    #[test]
    fn the_verdicts_go_back_to_the_stream_and_event_of_the_half_that_offered() {
        assert_eq!(AskKind::Backlog.stream(), "watch.inbox-backlog");
        assert_eq!(AskKind::Health.verdicts_tag(), "inbox-health.verdicts");
    }
}
