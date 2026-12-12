//! What `lifecycle.section` decides: each wake asks the store to publish its `lifecycle` section,
//! and the answer says when to ask again. The publish is a store call the scheduler runs.

use decider::{Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Root, Row, Values, Watch};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "lifecycle.section";

pub const PUBLISH: &str = decider::STORE_CALL;
pub const PUBLISH_ARGV: &[&str] = &["publish-section", "lifecycle"];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_LIFECYCLE_SECTION_SECS";

pub const PUBLISH_DEADLINE_MS: u64 = 5_000;

/// A minute inside the store's `max_age` of 15 minutes: the section is republished before it reads stale.
pub const REPUBLISH_MS: u64 = 14 * 60_000;

/// The store's answer to `publish-section lifecycle`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub published: bool,
    pub reason: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Idle,
    Published,
}

/// `state × answer → state`: the only machine is the store's; the task records its first publish.
pub const TRANSITIONS: &[(Phase, &str, Phase)] = &[
    (Phase::Idle, "published:true", Phase::Published),
    (Phase::Published, "published:true", Phase::Published),
    (Phase::Published, "published:false", Phase::Published),
];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub phase: Phase,
    pub published_at: Option<u64>,
}

/// The cadence in milliseconds: the least time between two publishes asked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub cadence_ms: u64,
}

fn publish(now_ms: u64) -> Effect {
    Effect::Probe(Request::store_call(
        &format!("section/lifecycle@{}", now_ms / 60_000),
        PUBLISH_ARGV,
        PUBLISH_DEADLINE_MS,
    ))
}

/// How long ago the store says the section was published, when its reason names an age (`…, 300s old`).
fn age_ms(reason: &str) -> Option<u64> {
    reason
        .split_whitespace()
        .find_map(|w| w.strip_suffix('s').and_then(|n| n.parse::<u64>().ok()))
        .map(|secs| secs * 1000)
}

fn answered(carry: &Carry, snap: &Snapshot, cadence_ms: u64, now_ms: u64) -> Decision<Carry> {
    let first = snap.published && carry.phase == Phase::Idle;
    let next_wake_ms = if snap.published {
        Some(now_ms + REPUBLISH_MS)
    } else {
        Some(now_ms + age_ms(&snap.reason).map_or(cadence_ms, |age| REPUBLISH_MS.saturating_sub(age).max(cadence_ms)))
    };
    Decision {
        effects: vec![],
        carry: if first {
            Carry {
                phase: Phase::Published,
                published_at: None,
            }
        } else {
            carry.clone()
        },
        next_wake_ms,
    }
}

#[derive(Default)]
pub struct Decide;

impl Decider for Decide {
    type State = Carry;
    type Config = Config;
    const ROWS: &'static [Row] = &[Row::Field("phase"), Row::Field("published_at")];
    const WATCHES: &'static [Watch] = &[
        Watch::File(Root::Run, "tsd/cert-pass.jsonl"),
        Watch::File(Root::Run, "tsd/round-attribution.jsonl"),
    ];
    const TOPICS: &'static [&'static str] = &["world/state"];

    fn min_gap_ms(config: &Config) -> u64 {
        config.cadence_ms
    }

    fn period_ms(_: &Config) -> u64 {
        REPUBLISH_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            cadence_ms: values.positive::<u64>(CADENCE_KEY)? * 1000,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let (carry, now_ms, cadence_ms) = (input.carried, input.now_ms, input.config.cadence_ms);
        match input.event {
            Event::Woke => Decision {
                effects: vec![publish(now_ms)],
                carry: carry.clone(),
                next_wake_ms: None,
            },
            Event::Answered {
                asked: Asked { name, .. },
                outcome: Outcome::Succeeded(body),
            } if name == PUBLISH => match serde_json::from_str::<Snapshot>(body) {
                Ok(snap) => answered(carry, &snap, cadence_ms, now_ms),
                Err(_) => retry(carry, cadence_ms, now_ms),
            },
            Event::Answered { asked, .. } if asked.name == PUBLISH => retry(carry, cadence_ms, now_ms),
            Event::Answered { .. } | Event::Heard { .. } => Decision {
                effects: vec![],
                carry: carry.clone(),
                next_wake_ms: None,
            },
        }
    }
}

/// A publish that failed, was lost or answered nothing readable is asked again a cadence on.
fn retry(carry: &Carry, cadence_ms: u64, now_ms: u64) -> Decision<Carry> {
    Decision {
        effects: vec![],
        carry: carry.clone(),
        next_wake_ms: Some(now_ms + cadence_ms),
    }
}

#[cfg(test)]
mod tests;
