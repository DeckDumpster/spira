//! DRIFT: asks for the unit drift probe each pass, which pushes the count of installed units and
//! drop-ins that differ from what the active release ships. It raises no alarm: the Grafana rule
//! `spira-unit-drift` reads the series.

use decider::{Ask, Decider, Decision, Input, Values};
use serde::{Deserialize, Serialize};

use crate::sentinel_wire::{heard, read, Heard, EVERY_MS};

pub const NAME: &str = "drift-check";
/// The message that asks for the unit drift probe's verdict.
pub const READ: &str = "source-disk.drift.read";

/// One probe's verdict.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Probed {
    Clean,
    Drift(String),
    Unreadable,
    /// The probe ran from a release that is not the one in force: it gives no verdict.
    Outgoing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub units: Probed,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

impl Decider for Decide {
    type State = ();
    type Config = ();

    fn min_gap_ms(_: &()) -> u64 {
        EVERY_MS
    }

    fn period_ms(_: &()) -> u64 {
        EVERY_MS
    }

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, (), ()>) -> Decision<()> {
        let mut decision = Decision {
            effects: vec![],
            carry: (),
            next_wake_ms: None,
        };
        if let Heard::Wake = heard(input.event, READ) {
            decision.next_wake_ms = Some(input.now_ms + EVERY_MS);
            decision.effects = vec![read(READ, &())];
        }
        decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use decider::{Effect, Event};

    #[test_id(tnc2wkv)]
    #[test]
    fn a_wake_asks_the_source_and_wakes_again() {
        let d = Decide.decide(&Input {
            event: &Event::Woke,
            now_ms: 1_000_000,
            facts: Ok(&decider::Facts::default()),
            delivered: &[],
            carried: &(),
            config: &(),
        });
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, READ);
        assert_eq!(d.next_wake_ms, Some(1_000_000 + EVERY_MS));
    }
}
