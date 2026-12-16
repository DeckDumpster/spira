//! DRAIN: takes the drain reading on each wake and, while the world is draining, runs the drain
//! check, which pushes the drain's start time again for the rule that reads it.

use decider::{Ask, Decider, Decision, Effect, Event, Input, Values, Watch};
use tower_readings::alarm::{self, Carry, CADENCE_MS, WORLD};
use tower_readings::{fact, request};

pub const NAME: &str = "drain";
/// A standing drain is read again this soon with no write, so its series does not age out.
const REREAD_MS: u64 = 86_400_000;

#[derive(Default)]
pub struct Decide;

impl Decider for Decide {
    type State = ();
    type Config = ();
    const WATCHES: &'static [Watch] = &WORLD;

    fn min_gap_ms(_: &()) -> u64 {
        CADENCE_MS
    }

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &[Ask::Published { fact: fact::DRAIN }]
    }

    fn decide(&self, input: &Input<'_, (), ()>) -> Decision<()> {
        let read = match input.event {
            Event::Woke => alarm::read_fact(&input.facts, fact::DRAIN).filter(|d| !d.halted()),
            Event::Answered { .. } | Event::Heard { .. } => None,
        };
        let Some(d) = read else {
            return Decision {
                effects: vec![],
                carry: (),
                next_wake_ms: None,
            };
        };
        let check = d.draining().then(|| {
            alarm::request(
                request::DRAIN_CHECK,
                format!("{NAME}:drain-check:{}", input.now_ms),
                String::new(),
            )
        });
        Decision {
            effects: check.into_iter().collect::<Vec<Effect>>(),
            carry: (),
            next_wake_ms: [
                alarm::next_wake_ms(&Carry::default(), &d, input.now_ms, &[]),
                d.draining().then(|| input.now_ms + REREAD_MS),
            ]
            .into_iter()
            .flatten()
            .min(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tower_readings::testing::*;
    use tower_readings::{Drain, Halt, SweepData};

    fn draining(mins: i64) -> SweepData {
        SweepData {
            drain: Drain::Draining {
                since: "since".into(),
                mins: Some(mins),
            },
            ..readings(NOW_MS)
        }
    }

    /// The drain checks one wake asks for, and when it asks to be woken again.
    fn woken<D: Decider + Default>(facts: Result<&SweepData, &str>) -> (usize, Option<u64>) {
        let config = D::configure(&values()).expect("the test values are complete");
        let published = facts.map(|d| facts_of(fact::DRAIN, d));
        let got = wake(
            &D::default(),
            published.as_ref().map_err(|e| *e),
            &D::State::default(),
            NOW_MS,
            &config,
        );
        let checks = got
            .effects
            .iter()
            .filter(|e| matches!(e, Effect::Request(r) if r.name == request::DRAIN_CHECK))
            .count();
        (checks, got.next_wake_ms)
    }

    fn asks<D: Decider + Default>() -> Vec<Ask> {
        D::default().declares().to_vec()
    }

    #[test_id(tl413ry)]
    #[test]
    fn a_wake_that_finds_the_world_draining_asks_for_the_drain_reading_and_the_drain_check() {
        assert_eq!(asks::<Decide>(), [Ask::Published { fact: fact::DRAIN }]);
        assert_eq!(woken::<Decide>(Ok(&draining(1))).0, 1);
    }

    #[test_id(tc4qg2h)]
    #[test]
    fn a_wake_that_finds_the_world_not_draining_asks_for_the_drain_reading_and_no_drain_check() {
        assert_eq!(asks::<Decide>(), [Ask::Published { fact: fact::DRAIN }]);
        assert_eq!(woken::<Decide>(Ok(&readings(NOW_MS))).0, 0);
    }

    #[test_id(ti6v4o6)]
    #[test]
    fn a_standing_drain_is_read_again_within_a_day_with_no_write() {
        let at = woken::<Decide>(Ok(&draining(20))).1;
        assert_eq!(at, Some(NOW_MS + 86_400_000));
    }

    #[test_id(tt5ok64)]
    #[test]
    fn a_halted_world_asks_for_no_drain_check() {
        let d = SweepData {
            halt: Some(Halt::default()),
            ..draining(1)
        };
        assert_eq!(woken::<Decide>(Ok(&d)).0, 0);
    }

    #[test_id(t4z9zp0)]
    #[test]
    fn a_source_reported_down_asks_for_no_drain_check() {
        assert_eq!(woken::<Decide>(Err("source-tower exited")), (0, None));
    }
}
