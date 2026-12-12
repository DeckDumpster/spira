//! What `roundvm.section` decides: each wake asks the program that owns the pool for the hour's
//! reading, and publishes it as the `VmPool/pool` section. A reading unlike the last one
//! published is a journaled request; an unchanged one is published in memory only, so the store
//! hears the pool is still observed and commits nothing.

use decider::{Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Root, Values, Watch};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "roundvm.section";
pub const OBSERVE: &str = "roundvm.section.observe";
pub const PUBLISH: &str = "roundvm.section.publish";

pub const STATE_DIR_KEY: &str = "SPIRA_ROUND_VM_STATE_DIR";
pub const SECTION_KEY: &str = "VmPool/pool";
pub const OBSERVE_DEADLINE_MS: u64 = 10_000;
pub const PUBLISH_DEADLINE_MS: u64 = 30_000;

/// The shortest time between two of its wakes.
pub const CADENCE_MS: u64 = 300_000;
/// The age at which the store treats the section as stale (`round_vm::section::MAX_AGE_SECS`).
pub const MAX_AGE_SECS: u64 = 30 * 60;
/// A publish is republished this long before the section's `max_age` lapses for its readers.
pub const REFRESH_MS: u64 = MAX_AGE_SECS * 1000 - CADENCE_MS;

/// The hour's reading of the pool, as the program answers it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    pub passes: u64,
    pub infra_incomplete_share: f64,
    pub over_cap_share: f64,
    pub slots_in_use: Vec<(String, u64)>,
    /// Seconds until the oldest row in the window leaves it, when the reading next changes of itself.
    #[serde(default)]
    pub oldest_leaves_in: Option<u64>,
}

/// The reading last published.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub published: Option<Reading>,
}

fn request(name: &str, key: &str, deadline_ms: u64) -> Request {
    Request {
        name: name.to_string(),
        key: key.to_string(),
        input: String::new(),
        deadline_ms,
    }
}

#[derive(Default)]
pub struct Decide;

impl Decider for Decide {
    type State = Carry;
    type Config = ();
    const ROWS: &'static [decider::Row] = &[decider::Row::Field("published")];
    const WATCHES: &'static [Watch] = &[
        Watch::File(Root::Run, "tsd/cert-pass.jsonl"),
        Watch::PathOrBelow {
            key: STATE_DIR_KEY,
            root: Root::Run,
            under: "round-vm",
            below: &["pool.json"],
        },
    ];

    fn min_gap_ms(_: &()) -> u64 {
        CADENCE_MS
    }

    fn period_ms(_: &()) -> u64 {
        REFRESH_MS
    }

    fn configure(values: &Values) -> Result<(), String> {
        values.get(STATE_DIR_KEY)?;
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    /// The carry moves only on a publish that succeeded, so a refused write (a section that moved
    /// under `--expect-rev`) is asked again on the next wake.
    fn decide(&self, input: &Input<'_, Carry, ()>) -> Decision<Carry> {
        let carry = input.carried;
        let mut decision = Decision {
            effects: vec![],
            carry: carry.clone(),
            next_wake_ms: None,
        };
        match input.event {
            Event::Woke => decision
                .effects
                .push(Effect::Probe(request(OBSERVE, OBSERVE, OBSERVE_DEADLINE_MS))),
            Event::Answered {
                asked: Asked { name, .. },
                outcome: Outcome::Succeeded(body),
            } if name == OBSERVE => {
                let Ok(reading) = serde_json::from_str::<Reading>(body) else {
                    return decision;
                };
                let publish = request(PUBLISH, SECTION_KEY, PUBLISH_DEADLINE_MS);
                decision.effects.push(if carry.published.as_ref() == Some(&reading) {
                    Effect::Quiet(publish)
                } else {
                    Effect::Request(publish)
                });
                decision.next_wake_ms = reading.oldest_leaves_in.map(|secs| input.now_ms + secs * 1000);
            }
            Event::Answered {
                asked: Asked { name, .. },
                outcome: Outcome::Succeeded(body),
            } if name == PUBLISH => {
                if let Ok(reading) = serde_json::from_str::<Reading>(body) {
                    decision.carry = Carry {
                        published: Some(reading),
                    };
                    decision.next_wake_ms = Some(input.now_ms + REFRESH_MS);
                }
            }
            Event::Answered { .. } | Event::Heard { .. } => {}
        }
        decision
    }
}

#[cfg(test)]
mod tests;
