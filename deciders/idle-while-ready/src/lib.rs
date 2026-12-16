//! IDLE WHILE READY: takes the idle reading on each wake, which pushes each rune's ready work left
//! idle for the rule that reads it.

use decider::{Ask, Decider, Decision, Event, Input, Root, Values, Watch};
use tower_readings::alarm::{self, CADENCE_MS, WORLD};
use tower_readings::fact;

pub const NAME: &str = "idle-while-ready";
/// A rune found idle is read again this soon with no write, so its series does not age out.
const REREAD_MS: u64 = 86_400_000;

#[derive(Default)]
pub struct Decide;

impl Decider for Decide {
    type State = ();
    type Config = ();
    const WATCHES: &'static [Watch] = &[
        Watch::File(Root::Run, "dwarf-ledger.log"),
        WORLD[0],
        WORLD[1],
    ];

    fn min_gap_ms(_: &()) -> u64 {
        CADENCE_MS
    }

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &[Ask::Published { fact: fact::IDLE }]
    }

    fn decide(&self, input: &Input<'_, (), ()>) -> Decision<()> {
        let idle = matches!(input.event, Event::Woke)
            && alarm::read_fact(&input.facts, fact::IDLE)
                .is_some_and(|d| !d.halted() && !d.idle_while_ready.is_empty());
        Decision {
            effects: vec![],
            carry: (),
            next_wake_ms: idle.then(|| input.now_ms + REREAD_MS),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tower_readings::testing::*;
    use tower_readings::SweepData;

    fn asks<D: Decider + Default>() -> Vec<Ask> {
        D::default().declares().to_vec()
    }

    fn next_wake<D: Decider + Default>(d: &SweepData) -> Option<u64> {
        let config = D::configure(&values()).expect("the test values are complete");
        wake(
            &D::default(),
            Ok(&facts_of(fact::IDLE, d)),
            &D::State::default(),
            NOW_MS,
            &config,
        )
        .next_wake_ms
    }

    #[test_id(tcj2f62)]
    #[test]
    fn every_wake_asks_for_the_idle_reading() {
        assert_eq!(asks::<Decide>(), [Ask::Published { fact: fact::IDLE }]);
    }

    #[test_id(ty5sjnn)]
    #[test]
    fn a_rune_found_idle_is_read_again_within_a_day_with_no_write() {
        let d = SweepData {
            idle_read: true,
            idle_while_ready: vec![("rune-a".into(), 2, "idle".into())],
            ..readings(NOW_MS)
        };
        assert_eq!(next_wake::<Decide>(&d), Some(NOW_MS + 86_400_000));
    }
}
