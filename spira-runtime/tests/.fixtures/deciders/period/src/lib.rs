use decider::Values;

use super::{Plan, Recorded};

pub struct Periodic;

impl Plan for Periodic {
    const REARMS: bool = true;

    fn period_ms(config: &Values) -> u64 {
        config.positive("FIXTURE_PERIOD_MS").unwrap_or(0)
    }
}

pub type Decide = Recorded<Periodic>;
