//! DWARF USAGE: a period on which `worker-host` is asked to sample every live dwarf unit's
//! control-group counters and push them to the metrics store. Nothing here decides on a sample.

use decider::{Ask, Decider, Decision, Effect, Event, Input, Request, Values};

pub const NAME: &str = "watch.dwarf_usage";
pub const SAMPLE: &str = "watch.dwarf_usage.sample";
const PERIOD_KEY: &str = "SPIRA_RUNTIME_DWARF_USAGE_SECS";
const DEADLINE_MS: u64 = 30_000;

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

impl Decider for Decide {
    type State = ();
    type Config = u64;

    fn min_gap_ms(period_ms: &u64) -> u64 {
        *period_ms
    }

    fn period_ms(period_ms: &u64) -> u64 {
        *period_ms
    }

    fn configure(values: &Values) -> Result<u64, String> {
        Ok(values.positive::<u64>(PERIOD_KEY)? * 1000)
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, (), u64>) -> Decision<()> {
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
            next_wake_ms: woke.then(|| input.now_ms + input.config),
        }
    }
}

#[cfg(test)]
mod tests;
