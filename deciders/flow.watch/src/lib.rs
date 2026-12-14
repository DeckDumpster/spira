//! FLOW WATCH: the reconciler's flow pass. A woken turn asks the row's observe to bring the
//! `bead-stage` family up to the lifecycle log and record the backlog; it judges nothing, so the
//! series are read by whoever graphs them.
//!
//! Besides its wakes and its backstop it looks again when a parked hold falls due, which changes
//! the backlog with nothing written.

use decider::{Ask, Decider, Decision, Effect, Event, Input, Outcome, Request, Root, Values, Watch};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "flow.watch";
pub const STREAM: &str = "watch.flow.watch";
pub const TICK: &str = "flow.watch.tick";
pub const STATE: &str = "flow.watch.state";
pub const HEARD: &str = "flow.watch.heard";
pub const OBSERVE: &str = "flow.watch.observe";

pub const LOOK_GAP_KEY: &str = "SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS";
pub const BASELINE_KEY: &str = "SPIRA_FLOW_BASELINE_HOURS";
/// The `bead-stage` exporter's checkpoint and the slots samples, under the run directory.
const CHECKPOINT: &str = "tsd/.bead-stage-checkpoint-lifecycle.json";
const SLOTS_FAMILY: &str = "tsd/slots.jsonl";
/// The topic of the world's halt and drain.
pub const WORLD_STATE_TOPIC: &str = "world/state";

const OBSERVE_DEADLINE_MS: u64 = 120_000;

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// The shortest time between two looks.
    pub look_gap_ms: u64,
    /// A backlog that holds still is sampled again after half of this.
    pub baseline_hours: f64,
}

/// What the world is asked to read.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Params {
    pub now: u64,
    pub baseline_hours: f64,
}

/// What the look wrote, each part its own `Result`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FlowSnapshot {
    pub now: u64,
    pub halted: bool,
    pub export: Result<(), String>,
    pub backlog: Result<u64, String>,
    /// The first instant the backlog can differ with nothing new written.
    pub next_change: Option<u64>,
}

impl FlowSnapshot {
    pub fn halted(now: u64) -> FlowSnapshot {
        let halted = || "world is halted".to_string();
        FlowSnapshot {
            now,
            halted: true,
            export: Err(halted()),
            backlog: Err(halted()),
            next_change: None,
        }
    }
}

fn hours(values: &Values, key: &str) -> Result<f64, String> {
    values
        .get(key)?
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|h| h.is_finite() && *h > 0.0)
        .ok_or_else(|| format!("{key} must be a positive number of hours"))
}

#[derive(Default)]
pub struct Decide;

impl Decider for Decide {
    type State = ();
    type Config = Config;

    fn period_ms(config: &Config) -> u64 {
        config.look_gap_ms
    }

    const WATCHES: &'static [Watch] = &[
        Watch::File(Root::Run, CHECKPOINT),
        Watch::File(Root::Run, SLOTS_FAMILY),
    ];
    const TOPICS: &'static [&'static str] = &[WORLD_STATE_TOPIC];

    fn min_gap_ms(config: &Config) -> u64 {
        config.look_gap_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            look_gap_ms: values.positive::<u64>(LOOK_GAP_KEY)? * 1000,
            baseline_hours: hours(values, BASELINE_KEY)?,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, (), Config>) -> Decision<()> {
        let quiet = |next_wake_ms| Decision {
            effects: vec![],
            carry: (),
            next_wake_ms,
        };
        let Event::Answered { asked, outcome } = input.event else {
            let params = Params {
                now: input.now_ms / 1000,
                baseline_hours: input.config.baseline_hours,
            };
            return Decision {
                effects: vec![Effect::Probe(Request {
                    name: OBSERVE.into(),
                    key: OBSERVE.into(),
                    input: serde_json::to_string(&params).unwrap_or_default(),
                    deadline_ms: OBSERVE_DEADLINE_MS,
                })],
                ..quiet(None)
            };
        };
        if asked.name != OBSERVE {
            return quiet(None);
        }
        let soonest = input.now_ms.saturating_add(input.config.look_gap_ms);
        match outcome {
            Outcome::Succeeded(body) => quiet(
                serde_json::from_str::<FlowSnapshot>(body)
                    .ok()
                    .filter(|snap| !snap.halted)
                    .and_then(|snap| snap.next_change)
                    .map(|secs| secs.saturating_mul(1000).max(soonest)),
            ),
            // The lost look spent whatever deadline asked for it, and a quiet system gives no other cause.
            Outcome::Failed(_) | Outcome::TimedOut { .. } | Outcome::Shadowed => {
                quiet(Some(soonest))
            }
        }
    }
}

#[cfg(test)]
mod tests;
