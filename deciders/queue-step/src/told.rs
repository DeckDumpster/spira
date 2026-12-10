//! The pull-request states a task tells on `pr/<repo>/<n>` and what it remembers of having told them.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use task_names::Act;

/// Topic to payload.
pub type Topics = BTreeMap<String, Value>;

pub const OPENED: &str = "OPENED";
pub const FAIL_RED: &str = "FAIL RED";
pub const GREEN: &str = "GREEN";
pub const MERGED: &str = "MERGED";
pub const CLOSED: &str = "CLOSED";

/// The state an open pull request is in, from the word its checks give.
pub fn open_state(check: &str) -> &'static str {
    match check {
        "red" => FAIL_RED,
        "green" => GREEN,
        _ => OPENED,
    }
}

pub fn topic_of(repo: &str, pr: u64) -> String {
    format!("pr/{repo}/{pr}")
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    pub state: String,
    /// The failing check names, empty unless `state` is `FAIL RED`.
    pub fail: String,
    /// When the state began.
    pub at: u64,
}

impl Held {
    fn payload(&self, sha: &str) -> Value {
        json!({ "state": self.state, "sha": sha, "at": self.at, "fail": self.fail })
    }

    fn terminal(&self) -> bool {
        self.state == MERGED || self.state == CLOSED
    }
}

/// How many finished pull requests a task remembers, so one told twice is told once.
const FINISHED_KEPT: usize = 16;

fn names(fail: &str) -> std::collections::BTreeSet<&str> {
    fail.split(',').collect()
}

/// What one task has published of one repository's pull requests.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Told(BTreeMap<u64, Held>);

impl Told {
    /// Notes that PR `pr` is now in `state` and answers the topic that says so, or `None` when
    /// it was already told: a red one is told again only when its set of failing checks changes.
    pub fn say(
        &mut self,
        repo: &str,
        pr: u64,
        state: &str,
        sha: &str,
        fail: &str,
        now: u64,
    ) -> Option<Topics> {
        let fail = if state == FAIL_RED { fail } else { "" };
        let held = self.0.get(&pr);
        let same = held.filter(|h| h.state == state);
        let renamed = state == FAIL_RED
            && same.is_some_and(|h| !fail.is_empty() && names(&h.fail) != names(fail));
        if same.is_some() && !renamed {
            return None;
        }
        let at = same.map_or(now, |h| h.at);
        let now_held = Held {
            state: state.into(),
            fail: fail.into(),
            at,
        };
        let topics: Topics = [(topic_of(repo, pr), now_held.payload(sha))].into();
        self.0.insert(pr, now_held);
        let mut finished: Vec<u64> = self
            .0
            .iter()
            .filter(|(_, h)| h.terminal())
            .map(|(n, _)| *n)
            .collect();
        while finished.len() > FINISHED_KEPT {
            self.0.remove(&finished.remove(0));
        }
        Some(topics)
    }

    /// Drops the open pull requests but `keep`: a record that names another has left them behind.
    pub fn forget_open_except(&mut self, keep: u64) {
        self.0.retain(|n, h| *n == keep || h.terminal());
    }

    /// The open pull requests, as a publisher that was restarted must say them again.
    pub fn open_topics(&self, repo: &str) -> Topics {
        self.0
            .iter()
            .filter(|(_, h)| !h.terminal())
            .map(|(n, h)| (topic_of(repo, *n), h.payload("")))
            .collect()
    }
}

/// The publish of `topics` by effect `effect`, the one a task's Act table names for itself.
pub fn act(effect: &str, topics: &Topics) -> Act {
    let input = serde_json::to_string(topics).unwrap_or_default();
    let first = topics.keys().next().map(String::as_str).unwrap_or_default();
    Act::new(
        effect,
        format!("{first}:{:016x}", super::fnv1a(&input)),
    )
    .with_input(input)
}

