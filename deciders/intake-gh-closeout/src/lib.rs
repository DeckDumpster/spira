//! What `intake.gh_closeout` decides: drain the store's pending close-outs, unless the world is
//! halted. The pending rows are a declared fact; whether the world is halted is the answer to
//! [`OBSERVE`]; the drain is a request the GitHub worker runs.

use std::collections::BTreeMap;

use decider::{Arg, Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Values};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "intake.gh_closeout";
pub const STREAM: &str = "task.intake.gh_closeout";
pub const TICK: &str = "intake.gh_closeout.tick";
pub const STATE: &str = "intake.gh_closeout.state";

pub const OBSERVE: &str = "intake.gh_closeout.observe";
pub const DRAIN: &str = "intake.gh_closeout.drain";
pub const EFFECTS: &[&str] = &[OBSERVE, DRAIN];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_GH_CLOSEOUT_SECS";
pub const KEYS: &[&str] = &[CADENCE_KEY, "SPIRA_MAIL_BIN", "SPIRA_SKULD_LABEL"];

/// The fact the store's pending close-outs arrive as.
pub const PENDING: &str = "pending";

pub const OBSERVE_DEADLINE_MS: u64 = 30_000;
pub const DRAIN_DEADLINE_MS: u64 = 600_000;

/// What [`OBSERVE`] answers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Halt {
    pub halted: bool,
}

/// The decider keeps nothing between turns.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub cadence_ms: u64,
    /// The pinned config a drain is asked with.
    pub pinned: BTreeMap<String, String>,
}

/// The pending rows as `bead:attempts`, sorted and joined: it moves when a row is added, settled
/// or tried. `None` when the store's answer is no list of rows.
pub fn revision(printed: &str) -> Option<String> {
    let rows: serde_json::Value = serde_json::from_str(printed).ok()?;
    let mut parts: Vec<String> = rows
        .as_array()?
        .iter()
        .map(|r| {
            format!(
                "{}:{}",
                r["bead_id"].as_str().unwrap_or_default(),
                r["attempts"].as_u64().unwrap_or(0)
            )
        })
        .collect();
    parts.sort();
    Some(parts.join(","))
}

/// The idempotency key of a drain over the rows `rev` names.
pub fn drain_key(rev: &str) -> String {
    format!("gh-closeout/{rev}")
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![Ask::read(
                PENDING,
                vec![Arg::text("gh-closeout"), Arg::text("pending")],
            )],
        }
    }
}

fn again(input: &Input<'_, Carry, Config>, effects: Vec<Effect>) -> Decision<Carry> {
    Decision {
        effects,
        carry: Carry {},
        next_wake_ms: Some(input.now_ms + input.config.cadence_ms),
    }
}

fn drained(input: &Input<'_, Carry, Config>, halt: Halt) -> Vec<Effect> {
    if halt.halted {
        return vec![];
    }
    let Some(rev) = input
        .facts
        .ok()
        .and_then(|f| f.read(PENDING).ok())
        .and_then(revision)
        .filter(|rev| !rev.is_empty())
    else {
        return vec![];
    };
    vec![Effect::Request(Request {
        name: DRAIN.into(),
        key: drain_key(&rev),
        input: serde_json::to_string(&input.config.pinned).unwrap_or_default(),
        deadline_ms: DRAIN_DEADLINE_MS,
    })]
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const TOPICS: &'static [&'static str] = &["world/state"];

    fn min_gap_ms(config: &Config) -> u64 {
        config.cadence_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let mut pinned = BTreeMap::new();
        for key in KEYS {
            pinned.insert(key.to_string(), values.get(key)?.to_string());
        }
        Ok(Config {
            cadence_ms: values.positive::<u64>(CADENCE_KEY)? * 1000,
            pinned,
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        match input.event {
            Event::Woke => again(
                input,
                vec![Effect::Probe(Request {
                    name: OBSERVE.into(),
                    key: OBSERVE.into(),
                    input: String::new(),
                    deadline_ms: OBSERVE_DEADLINE_MS,
                })],
            ),
            Event::Answered {
                asked: Asked { name, .. },
                outcome: Outcome::Succeeded(body),
            } if name == OBSERVE => match serde_json::from_str::<Halt>(body) {
                Ok(halt) => Decision {
                    effects: drained(input, halt),
                    carry: Carry {},
                    next_wake_ms: None,
                },
                Err(_) => Decision {
                    effects: vec![],
                    carry: Carry {},
                    next_wake_ms: None,
                },
            },
            Event::Answered {
                asked: Asked { name, .. },
                outcome: Outcome::Succeeded(_),
            } if name == DRAIN => again(input, vec![]),
            Event::Answered { .. } | Event::Heard { .. } => Decision {
                effects: vec![],
                carry: Carry {},
                next_wake_ms: None,
            },
        }
    }
}

#[cfg(test)]
mod tests;
