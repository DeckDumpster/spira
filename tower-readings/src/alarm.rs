//! What the sweep's deciders share: when they wake, how they ask the outside for something and how
//! they read the fact they were given.

use decider::{Effect, Facts, Request, Root, Watch};

use crate::data::SweepData;

/// The least time between two sweeps.
pub const CADENCE_MS: u64 = 30 * 60_000;
const REQUEST_DEADLINE_MS: u64 = 5_000;

/// A halted or draining world changes what is read.
pub const WORLD: [Watch; 2] = [
    Watch::File(Root::Run, "world.halted"),
    Watch::File(Root::Run, "world.draining"),
];

pub fn request(name: &str, key: String, input: String) -> Effect {
    Effect::Request(Request {
        name: name.to_string(),
        key,
        input,
        deadline_ms: REQUEST_DEADLINE_MS,
    })
}

/// When the verdict next changes with no write, in epoch milliseconds: a reading the source says
/// crosses a threshold.
pub fn next_wake_ms(d: &SweepData, now_ms: u64) -> Option<u64> {
    d.due_at
        .iter()
        .filter_map(|due| u64::try_from(due.at).ok())
        .map(|s| s.saturating_mul(1000))
        .filter(|at| *at > now_ms)
        .min()
}

/// The readings of the fact a turn was given: none when the source is down or sent nothing it can read.
pub fn read_fact(facts: &Result<&Facts, &str>, fact: &str) -> Option<SweepData> {
    facts.as_ref().ok()?.published::<SweepData>(fact).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;

    #[test_id(tmegv3p)]
    #[test]
    fn the_next_wake_is_the_nearest_reading_that_crosses_with_no_write() {
        let mut d = readings(NOW_MS);
        assert_eq!(next_wake_ms(&d, NOW_MS), None);
        d.due_at = vec![
            crate::Due {
                at: (NOW_MS / 1000) as i64 + 600,
                reading: "drain minutes".into(),
            },
            crate::Due {
                at: (NOW_MS / 1000) as i64 + 60,
                reading: "snapshot age".into(),
            },
            crate::Due {
                at: (NOW_MS / 1000) as i64 - 60,
                reading: "past".into(),
            },
        ];
        assert_eq!(next_wake_ms(&d, NOW_MS), Some(NOW_MS + 60_000));
    }
}
