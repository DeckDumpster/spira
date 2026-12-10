//! UNIT USAGE: a period on which `worker-host` is asked to sample every unit's control-group
//! counters and push the totals per unit class to the metrics store. Nothing here decides on a
//! sample.

use decider::{Ask, Decider, Decision, Effect, Event, Input, Request, Values};

pub const NAME: &str = "watch.unit_usage";
pub const SAMPLE: &str = "watch.unit_usage.sample";
pub const PERIOD_MS: u64 = 60_000;
const DEADLINE_MS: u64 = 30_000;

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

impl Decider for Decide {
    type State = ();
    type Config = ();

    fn min_gap_ms(_: &()) -> u64 {
        PERIOD_MS
    }

    fn period_ms(_: &()) -> u64 {
        PERIOD_MS
    }

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, (), ()>) -> Decision<()> {
        let woke = matches!(input.event, Event::Woke);
        Decision {
            effects: woke
                .then(|| {
                    Effect::Probe(Request {
                        name: SAMPLE.into(),
                        key: SAMPLE.into(),
                        input: String::new(),
                        deadline_ms: DEADLINE_MS,
                    })
                })
                .into_iter()
                .collect(),
            carry: (),
            next_wake_ms: woke.then(|| input.now_ms + PERIOD_MS),
        }
    }
}

#[cfg(test)]
mod tests;
