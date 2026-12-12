//! What `incident.file` decides: whether the unfiled incident rows hold one a pass files now, and
//! when to look again. The rows are a declared fact; what lanes each refused row's repository
//! admits now is the answer to [`OBSERVE`], asked only while a row stands refused; the pass is a
//! request a program runs.

use std::collections::BTreeMap;

use decider::{Arg, Ask, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request, Values};
use incident_pure::file::{self, Phase};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const NAME: &str = "incident.file";
pub const STREAM: &str = "task.incident.file";
pub const TICK: &str = "incident.file.tick";
pub const STATE: &str = "incident.file.state";

pub const INCIDENTS: &str = "incidents";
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

/// What the decision is made from: every row that waits, with what its repository admits now.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub rows: Vec<Waiting>,
}

/// What [`OBSERVE`] is asked with: the pinned config and the refused rows as the store lists them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Look {
    pub config: BTreeMap<String, String>,
    pub rows: Vec<Value>,
}

/// What [`OBSERVE`] answers: the lanes each asked row's repository admits now, by the row's key; a
/// repository the map does not name has none.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lanes(pub BTreeMap<String, Option<String>>);

/// One row `incidents list` printed: its key, what it waits on and the row itself.
struct Listed {
    key: String,
    waiting: Waiting,
    row: Value,
}

fn listed(facts: Result<&Facts, &str>) -> Result<Vec<Listed>, String> {
    let printed = facts
        .map_err(|why| format!("facts unavailable ({why})"))?
        .read(INCIDENTS)?;
    let start = printed.find(['[', '{']).unwrap_or(printed.len());
    let Value::Array(rows) = serde_json::from_str::<Value>(&printed[start..])
        .map_err(|e| format!("incidents list: not JSON: {e}"))?
    else {
        return Err("incidents list: not an array".into());
    };
    let listed = rows
        .into_iter()
        .map(|row| Listed {
            key: row["key"].as_str().unwrap_or_default().to_string(),
            waiting: Waiting {
                state: row["state"].as_str().unwrap_or_default().to_string(),
                retry_at: row["retry_at"].as_i64(),
                claim_until: row["claim"]["until"].as_i64(),
                lanes: row["lanes"].as_str().map(str::to_string),
                lanes_now: None,
            },
            row,
        })
        .collect::<Vec<_>>();
    Ok(listed)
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

/// When to look again after a pass that answered `passed` at `now_ms`; `None` for one that took
/// nothing.
pub fn after_pass(passed: &Passed, now_ms: u64) -> Option<u64> {
    (passed.claimed > 0).then_some(now_ms + CADENCE_MS)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// The pinned config both requests are handed.
    pub pinned: BTreeMap<String, String>,
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![Ask::read(
                INCIDENTS,
                ["incidents", "list"].map(Arg::text).to_vec(),
            )],
        }
    }
}

fn input(config: &Config) -> String {
    serde_json::to_string(&config.pinned).unwrap_or_default()
}

/// The carry is the looks and passes that failed in a row.
fn quiet(next_wake_ms: Option<u64>) -> Decision<Option<u32>> {
    Decision {
        effects: vec![],
        carry: None,
        next_wake_ms,
    }
}

fn failed(carried: Option<u32>, now_ms: u64) -> Decision<Option<u32>> {
    let failures = carried.unwrap_or(0).saturating_add(1);
    Decision {
        effects: vec![],
        carry: Some(failures),
        next_wake_ms: decider::retry_at_ms(failures, now_ms),
    }
}

/// The turn that judges the rows `rows` stands for, `lanes` saying what each refused row's
/// repository admits now.
fn judged(
    config: &Config,
    rows: Vec<Listed>,
    lanes: &Lanes,
    carried: Option<u32>,
    now: u64,
) -> Decision<Option<u32>> {
    let rows = rows
        .into_iter()
        .map(|l| Waiting {
            lanes_now: lanes.0.get(&l.key).cloned().flatten(),
            ..l.waiting
        })
        .collect();
    match judge(&Snapshot { rows }, now) {
        Verdict::File => Decision {
            effects: vec![Effect::Request(Request {
                name: RUN.into(),
                key: NAME.into(),
                input: input(config),
                deadline_ms: RUN_DEADLINE_MS,
            })],
            carry: carried,
            next_wake_ms: None,
        },
        Verdict::Wait(at) => quiet(at),
    }
}

impl Decider for Decide {
    type State = Option<u32>;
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

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input_: &Input<'_, Option<u32>, Config>) -> Decision<Option<u32>> {
        let carried = *input_.carried;
        let now = input_.now_ms;
        let config = input_.config;
        match input_.event {
            Event::Woke => match listed(input_.facts) {
                Err(_) => failed(carried, now),
                Ok(rows) if rows.iter().any(|l| l.waiting.state == "refused") => Decision {
                    effects: vec![Effect::Probe(Request {
                        name: OBSERVE.into(),
                        key: OBSERVE.into(),
                        input: serde_json::to_string(&Look {
                            config: config.pinned.clone(),
                            rows: rows
                                .iter()
                                .filter(|l| l.waiting.state == "refused")
                                .map(|l| l.row.clone())
                                .collect(),
                        })
                        .unwrap_or_default(),
                        deadline_ms: OBSERVE_DEADLINE_MS,
                    })],
                    carry: carried,
                    next_wake_ms: None,
                },
                Ok(rows) => judged(config, rows, &Lanes::default(), carried, now),
            },
            Event::Answered {
                asked,
                outcome,
            } if outcome.failed() && (asked.name == OBSERVE || asked.name == RUN) => {
                failed(carried, now)
            }
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(body),
            } if asked.name == RUN => match serde_json::from_str::<Passed>(body) {
                Ok(passed) if passed.failed > 0 && passed.claimed == 0 => failed(carried, now),
                Ok(passed) => quiet(after_pass(&passed, now)),
                Err(_) => failed(carried, now),
            },
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(body),
            } if asked.name == OBSERVE => match (
                serde_json::from_str::<Lanes>(body),
                listed(input_.facts),
            ) {
                (Ok(lanes), Ok(rows)) => judged(config, rows, &lanes, carried, now),
                _ => failed(carried, now),
            },
            Event::Answered { .. } | Event::Heard { .. } => quiet(None),
        }
    }
}

#[cfg(test)]
mod tests;
