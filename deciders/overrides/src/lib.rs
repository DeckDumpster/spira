//! OVERRIDES: `overrides.apply` holds every unlanded declared override in place and retires the
//! ones whose bead reached the landing ref. A turn asks for a pass; the turn after the land leg
//! ends (the only thing that moves the landing ref) asks for a journaled one, any other asks a
//! probe, so an idle wake writes no store row. A failed or timed-out pass is held on
//! `watch/overrides/all` until a pass succeeds.

use conditions::{carried, held_key, resend, Change, Watching};
use decider::{
    Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Row, Values, Watch,
};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "overrides";
pub const APPLY: &str = "overrides.apply";
pub const PUBLISH: &str = decider::PUBLISH;
pub const INTERVAL_KEY: &str = "SPIRA_RUNTIME_OVERRIDES_SECS";
pub const DIR_KEY: &str = "SPIRA_OVERRIDES";
pub const LANDING_RUN_UNIT: &str = "spira-run-landing_2dstart-landing.service";

const APPLY_DEADLINE_MS: u64 = 120_000;
const PUBLISH_DEADLINE_MS: u64 = 10_000;
const SUBJECT: &str = "all";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub watch: Watching,
    /// When the pass a probe asked for stops being waited on; held in memory only, as the probe is.
    #[serde(skip_serializing_if = "is_zero")]
    pub probing_until: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

pub struct Config {
    pub interval_ms: u64,
}

#[derive(Default)]
pub struct Decide;

pub fn land_leg_ended(delivered: &[String]) -> bool {
    let landing = format!("unit/{LANDING_RUN_UNIT}/ran");
    delivered
        .iter()
        .filter_map(|d| d.strip_prefix("topic:"))
        .filter_map(|body| serde_json::from_str::<serde_json::Value>(body).ok())
        .any(|v| v["topic"] == landing.as_str())
}

fn failed_line(why: &str) -> String {
    format!("overrides: apply pass failed: {why}")
}

fn request(key: String, name: &str, input: String, deadline_ms: u64) -> Request {
    Request {
        name: name.into(),
        key,
        input,
        deadline_ms,
    }
}

impl Decide {
    fn woke(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let (at, carry) = (input.now_ms, input.carried);
        let apply = |key: String| request(key, APPLY, String::new(), APPLY_DEADLINE_MS);
        let mut next = carry.clone();
        let mut effects = vec![];
        if land_leg_ended(input.delivered) {
            effects.push(Effect::Request(apply(format!("{NAME}:land:{at}"))));
        } else if at >= carry.probing_until {
            effects.push(Effect::Probe(apply(format!("{NAME}:apply:{at}"))));
            next.probing_until = at + APPLY_DEADLINE_MS;
            effects.push(Effect::CarryUnjournaled);
        }
        let held = carried(NAME, &carry.watch.published);
        if !held.is_empty() {
            effects.push(Effect::Request(request(
                held_key(NAME, at),
                PUBLISH,
                held,
                PUBLISH_DEADLINE_MS,
            )));
        }
        Decision {
            effects,
            carry: next,
            next_wake_ms: None,
        }
    }

    fn applied(&self, input: &Input<'_, Carry, Config>, outcome: &Outcome) -> Decision<Carry> {
        let carry = input.carried;
        let failure = match outcome {
            Outcome::Succeeded(_) => None,
            Outcome::Failed(why) => Some(why.trim().to_string()),
            Outcome::TimedOut {
                lost_at_restart: false,
            } => Some("timed out".to_string()),
            Outcome::TimedOut { .. } | Outcome::Shadowed => return unchanged(carry),
        };
        let held = failure
            .iter()
            .map(|why| {
                carry.watch.kept(&conditions::digest_id("failed/", why), SUBJECT, || {
                    failed_line(why)
                })
            })
            .collect();
        let mut next = Carry {
            probing_until: 0,
            ..carry.clone()
        };
        let change = next.watch.pass(NAME, held, input.now_ms);
        let mut effects: Vec<Effect> = change.map(Effect::Publish).into_iter().collect();
        if effects.is_empty() && next != *carry {
            effects.push(Effect::CarryUnjournaled);
        }
        Decision {
            effects,
            carry: next,
            next_wake_ms: None,
        }
    }

    fn published_again(&self, asked: &Asked, carry: &Carry) -> Decision<Carry> {
        let lost = serde_json::from_str::<Change>(&asked.input)
            .ok()
            .and_then(|lost| resend(&lost, &carry.watch.published));
        Decision {
            effects: lost.map(Effect::Publish).into_iter().collect(),
            carry: carry.clone(),
            next_wake_ms: None,
        }
    }
}

fn unchanged(carry: &Carry) -> Decision<Carry> {
    Decision {
        effects: vec![],
        carry: carry.clone(),
        next_wake_ms: None,
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;
    const ROWS: &'static [Row] = &[Row::Field("watch")];
    const WATCHES: &'static [Watch] = &[
        Watch::Path(DIR_KEY),
        Watch::ConfigLayers,
        Watch::ReleaseDirs,
    ];
    const TOPICS: &'static [&'static str] = &["ref/@land"];
    const UNITS: &'static [&'static str] = &[LANDING_RUN_UNIT];
    const UNITS_PAST_GAP: bool = true;

    fn min_gap_ms(config: &Config) -> u64 {
        config.interval_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            interval_ms: values.positive::<u64>(INTERVAL_KEY)? * 1000,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        match input.event {
            Event::Woke => self.woke(input),
            Event::Answered { asked, outcome } if asked.name == APPLY => {
                self.applied(input, outcome)
            }
            Event::Answered {
                asked,
                outcome:
                    Outcome::TimedOut {
                        lost_at_restart: true,
                    },
            } if asked.name == PUBLISH => self.published_again(asked, input.carried),
            _ => unchanged(input.carried),
        }
    }
}

#[cfg(test)]
mod tests;
