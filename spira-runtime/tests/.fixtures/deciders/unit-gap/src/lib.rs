use decider::Values;

use super::{Plan, Recorded};

pub struct Prompt;

impl Plan for Prompt {
    const UNIT_KEYS: &'static [&'static str] = &["FIXTURE_UNIT"];
    const UNITS_PAST_GAP: bool = true;

    fn gap_ms(config: &Values) -> u64 {
        config.positive("FIXTURE_GAP_MS").unwrap_or(0)
    }
}

pub type Decide = Recorded<Prompt>;
