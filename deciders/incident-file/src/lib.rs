//! What `incident.file` decides: whether the unfiled incident rows the look found hold one a pass
//! files now, and when to look again. The look is the answer to [`OBSERVE`]; the pass is a request
//! the store worker runs.

use std::collections::BTreeMap;

use decider::{Decider, Decision, Effect, Event, Input, Outcome, Request, Values};
use incident_pure::file::{self, Phase};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "incident.file";
pub const STREAM: &str = "task.incident.file";
pub const TICK: &str = "incident.file.tick";
pub const STATE: &str = "incident.file.state";

pub const OBSERVE: &str = "incident.file.observe";
pub const RUN: &str = "incident.file.run";
pub const EFFECTS: &[&str] = &[OBSERVE, RUN];

pub const MAP_KEY: &str = "SPIRA_REPO_MAP";
pub const BATCH_KEY: &str = "SPIRA_INCIDENT_DRAIN_BATCH";
pub const KEYS: &[&str] = &[MAP_KEY, BATCH_KEY];

/// The shortest time between two looks.
pub const CADENCE_MS: u64 = 1_000;
pub const OBSERVE_DEADLINE_MS: u64 = 30_000;
pub const RUN_DEADLINE_MS: u64 = 600_000;
pub const AFTER_FAILURE_MS: u64 = 60_000;

/// One unfiled row: what it waits on, with what its repository admits now.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Waiting {
    /// `pending`, `filing`, `refused` or `unread`.
    pub state: String,
    pub retry_at: Option<i64>,
    pub claim_until: Option<i64>,
    /// The lanes a refusal was judged against.
    pub lanes: Option<String>,
    pub lanes_now: Option<String>,
}

impl Waiting {
    fn phase(&self) -> Option<Phase<'_>> {
        Some(match self.state.as_str() {
            "pending" => Phase::Pending,
            "filing" => Phase::Filing {
                claim_until: self.claim_until,
            },
            "refused" => Phase::Refused {
                lanes: self.lanes.as_deref(),
            },
            "unread" => Phase::Unread {
                retry_at: self.retry_at,
            },
            _ => return None,
        })
    }
}

/// What [`OBSERVE`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub rows: Vec<Waiting>,
}

/// What [`RUN`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Passed {
    pub line: String,
    /// Rows the pass took: each has moved, so another look is worth its cost.
    pub claimed: usize,
    /// Rows it tried to take or file and left unfiled.
    pub failed: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    File,
    /// Nothing to file; look again at this time (ms), if any row's cause moves with the clock.
    Wait(Option<u64>),
}

/// The decision over one snapshot at `now_ms`.
pub fn judge(snap: &Snapshot, now_ms: u64) -> Verdict {
    let now = (now_ms / 1_000) as i64;
    let phases: Vec<(Phase<'_>, Option<&str>)> = snap
        .rows
        .iter()
        .filter_map(|w| Some((w.phase()?, w.lanes_now.as_deref())))
        .collect();
    if phases
        .iter()
        .any(|(phase, lanes_now)| file::eligible(*phase, *lanes_now, now))
    {
        return Verdict::File;
    }
    let due = phases.iter().filter_map(|(phase, _)| file::due(*phase));
    Verdict::Wait(due.min().map(|at| at.max(0) as u64 * 1_000))
}

/// When to look again after a pass that answered `passed` at `now_ms`; `None` for one that found
/// nothing to take.
pub fn after_pass(passed: &Passed, now_ms: u64) -> Option<u64> {
    if passed.claimed > 0 {
        Some(now_ms + CADENCE_MS)
    } else {
        (passed.failed > 0).then_some(now_ms + AFTER_FAILURE_MS)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// The pinned config both requests are handed.
    pub pinned: BTreeMap<String, String>,
}

#[derive(Default)]
pub struct Decide;

fn input(config: &Config) -> String {
    serde_json::to_string(&config.pinned).unwrap_or_default()
}

fn quiet(next_wake_ms: Option<u64>) -> Decision<()> {
    Decision {
        effects: vec![],
        carry: (),
        next_wake_ms,
    }
}

impl Decider for Decide {
    type State = ();
    type Config = Config;

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let mut pinned = BTreeMap::new();
        for key in KEYS {
            pinned.insert(key.to_string(), values.get(key)?.to_string());
        }
        Ok(Config { pinned })
    }

    fn declares(&self) -> &[decider::Ask] {
        &[]
    }

    fn decide(&self, input_: &Input<'_, (), Config>) -> Decision<()> {
        let now = input_.now_ms;
        match input_.event {
            Event::Woke => Decision {
                effects: vec![Effect::Probe(Request {
                    name: OBSERVE.into(),
                    key: OBSERVE.into(),
                    input: input(input_.config),
                    deadline_ms: OBSERVE_DEADLINE_MS,
                })],
                carry: (),
                next_wake_ms: None,
            },
            Event::Answered {
                asked,
                outcome: Outcome::Failed(_),
            } if asked.name == OBSERVE || asked.name == RUN => quiet(Some(now + AFTER_FAILURE_MS)),
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(body),
            } if asked.name == RUN => match serde_json::from_str::<Passed>(body) {
                Ok(passed) => quiet(after_pass(&passed, now)),
                Err(_) => quiet(None),
            },
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(body),
            } if asked.name == OBSERVE => match serde_json::from_str::<Snapshot>(body) {
                Ok(snap) => match judge(&snap, now) {
                    Verdict::File => Decision {
                        effects: vec![Effect::Request(Request {
                            name: RUN.into(),
                            key: NAME.into(),
                            input: input(input_.config),
                            deadline_ms: RUN_DEADLINE_MS,
                        })],
                        carry: (),
                        next_wake_ms: None,
                    },
                    Verdict::Wait(at) => quiet(at),
                },
                Err(_) => quiet(None),
            },
            Event::Answered { .. } | Event::Heard { .. } => quiet(None),
        }
    }
}

#[cfg(test)]
mod tests;
