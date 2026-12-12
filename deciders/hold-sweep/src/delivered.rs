//! Which question about an ask-held bead was delivered, to which mailbox and when: the one
//! judgement both sweeps read. An operator question is an open ask record; a Concierge question
//! has no record and is the mail the sweep's observe read.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::rule::AskMail;

/// A question this long before its hold is still the one the hold was placed for: the mail is
/// delivered first, and a hold that failed is retried.
pub const PLACED_WITHIN_SECS: u64 = 600;
pub const CONCIERGE: &str = "concierge";

/// One question about a bead in the Concierge's mail, read, unread or archived.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub bead: String,
    pub at: u64,
    pub answered_at: Option<u64>,
}

/// What an observe read of the Concierge's mail about the beads held on an ask.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Looked {
    pub questions: Vec<Question>,
    /// Why the mail could not be read; an empty list then says nothing.
    pub unreadable: Option<String>,
    /// When the read began: a hold placed since may have a question it did not see.
    pub at: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Known {
    operator: BTreeMap<String, AskMail>,
    concierge: Vec<Question>,
    unreadable: Option<String>,
    seen_to: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Delivery {
    Waiting(AskMail),
    /// The hold's question has its answer; the hold has not been lifted yet.
    Answered,
    /// The hold is newer than the read, so whether it was delivered is not yet known.
    Unseen,
    Nowhere,
}

impl Known {
    /// `asks` is the newest open operator ask per bead; `seen_to` is when the reads began.
    pub fn new(
        asks: Result<BTreeMap<String, AskMail>, String>,
        looked: &Looked,
        seen_to: Option<u64>,
    ) -> Known {
        let (operator, unreadable) = match asks {
            Ok(a) => (
                a,
                looked
                    .unreadable
                    .as_ref()
                    .map(|e| format!("concierge questions: {e}")),
            ),
            Err(e) => (BTreeMap::new(), Some(e)),
        };
        Known {
            operator,
            concierge: looked.questions.clone(),
            unreadable,
            seen_to,
        }
    }

    /// What was delivered for the ask hold on `bead` placed at `since`; `Err` when that cannot
    /// be told.
    pub fn delivery(&self, bead: &str, since: Option<u64>) -> Result<Delivery, &str> {
        if let Some(e) = &self.unreadable {
            return Err(e);
        }
        let for_this_hold = |at: Option<u64>| {
            since
                .zip(at)
                .is_none_or(|(s, at)| at.saturating_add(PLACED_WITHIN_SECS) >= s)
        };
        let mine = || {
            self.concierge.iter().filter(|q| {
                q.bead == bead
                    && for_this_hold(Some(q.at))
                    && q.answered_at.is_none_or(|a| since.is_some_and(|s| a >= s))
            })
        };
        let waiting = mine()
            .filter(|q| q.answered_at.is_none())
            .map(|q| AskMail {
                delivered_at: Some(q.at),
                mailbox: CONCIERGE.to_string(),
            })
            .chain(
                self.operator
                    .get(bead)
                    .filter(|m| for_this_hold(m.delivered_at))
                    .cloned(),
            )
            .max_by_key(|m| m.delivered_at);
        Ok(match waiting {
            Some(m) => Delivery::Waiting(m),
            None if mine().next().is_some() => Delivery::Answered,
            None if since.zip(self.seen_to).is_some_and(|(s, t)| s >= t) => Delivery::Unseen,
            None => Delivery::Nowhere,
        })
    }
}
