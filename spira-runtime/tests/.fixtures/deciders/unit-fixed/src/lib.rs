use decider::Values;

use super::{Plan, Recorded};

pub struct Named;

impl Plan for Named {
    const UNITS: &'static [&'static str] = &["fixture-fixed.service"];

    fn gap_ms(config: &Values) -> u64 {
        config.positive("FIXTURE_GAP_MS").unwrap_or(0)
    }
}

pub type Decide = Recorded<Named>;
