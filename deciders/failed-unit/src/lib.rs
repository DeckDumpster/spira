//! Clears the held alarms that have ended with no detector to say so: a failed unit's once the
//! unit is no longer listed, any alarm the sweep found ended, and one whose detector is now a
//! Grafana rule.

use decider::{Ask, Decider, Decision, Event, Input, Values};
use tower_readings::alarm::{self, CADENCE_MS};
use tower_readings::escalate::failed_unit_ended;
use tower_readings::{fact, SweepData};

pub const NAME: &str = "failed-unit";

/// References nothing raises any more, so a held one has no other way to clear.
const RETIRED: [&str; 3] = [
    "incident:oom-killed-",
    "incident:release-stale-",
    "incident:pr-stall-unopened:",
];

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

fn pass(d: &SweepData, now_ms: u64) -> Decision<()> {
    let effects = d
        .held
        .iter()
        .filter(|r| {
            failed_unit_ended(d, r)
                || d.ended.contains(r)
                || RETIRED.iter().any(|p| r.starts_with(p))
        })
        .map(|reference| {
            alarm::request(
                tower_readings::request::CLEAR,
                format!("{NAME}:clear:{reference}:{now_ms}"),
                reference.clone(),
            )
        })
        .collect();
    Decision {
        effects,
        carry: (),
        next_wake_ms: alarm::next_wake_ms(&alarm::Carry::default(), d, now_ms, &[]),
    }
}

impl Decider for Decide {
    type State = ();
    type Config = ();

    const UNITS: &'static [&'static str] = &["*"];
    /// The alarm state file too, so a newly held alarm arms the wake that judges its end.
    const WATCHES: &'static [decider::Watch] = &[
        alarm::WORLD[0],
        alarm::WORLD[1],
        decider::Watch::File(decider::Root::Run, "incident-alarms.tsv"),
    ];

    fn min_gap_ms(_: &()) -> u64 {
        CADENCE_MS
    }

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &[Ask::Published {
            fact: fact::FAILED_UNITS,
        }]
    }

    fn decide(&self, input: &Input<'_, (), ()>) -> Decision<()> {
        let quiet = || Decision {
            effects: vec![],
            carry: (),
            next_wake_ms: None,
        };
        match input.event {
            Event::Woke => match alarm::read_fact(&input.facts, fact::FAILED_UNITS) {
                Some(d) if !d.halted() => pass(&d, input.now_ms),
                _ => quiet(),
            },
            Event::Answered { .. } | Event::Heard { .. } => quiet(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tower_readings::testing::*;

    fn wake_of(d: &SweepData) -> Decision<()> {
        decider::Decider::decide(
            &Decide,
            &Input {
                event: &Event::Woke,
                now_ms: NOW_MS,
                facts: Ok(&facts_of(fact::FAILED_UNITS, d)),
                delivered: &[],
                carried: &(),
                config: &(),
            },
        )
    }

    fn held(refs: &[&str], failed: Option<&[&str]>) -> SweepData {
        SweepData {
            failed_units: failed.map(|f| f.iter().map(|u| u.to_string()).collect()),
            held: refs.iter().map(|r| r.to_string()).collect(),
            ..readings(NOW_MS)
        }
    }

    #[test_id(tzfd4ky)]
    #[test]
    fn a_held_alarm_that_has_ended_or_that_nothing_raises_is_cleared_and_no_other() {
        let mut d = held(
            &[
                "incident:failed-unit-u.service",
                "incident:failed-unit-v.service",
                "incident:oom-killed-w.service",
                "incident:release-stale-w.service",
                "incident:swept",
                "incident:other",
            ],
            Some(&["v.service"]),
        );
        d.ended = vec!["incident:swept".into()];
        assert_eq!(
            clears(&wake_of(&d)),
            [
                "incident:failed-unit-u.service",
                "incident:oom-killed-w.service",
                "incident:release-stale-w.service",
                "incident:swept",
            ]
        );
    }

    #[test_id(tyrsb0x)]
    #[test]
    fn a_unit_list_that_could_not_be_read_clears_no_failed_unit() {
        let got = wake_of(&held(&["incident:failed-unit-u.service"], None));
        assert!(got.effects.is_empty(), "{:?}", got.effects);
    }
}
