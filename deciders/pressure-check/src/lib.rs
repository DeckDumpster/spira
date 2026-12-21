//! PRESSURE: each pass has the alert series pushed and the pressure band and host section published.

use decider::{Ask, Decider, Decision, Event, Input, Values};

use crate::host_checks_wire::{request, Carry, HOST_SECTION};
use crate::sentinel_wire::{read, EVERY_MS};

pub const NAME: &str = "pressure-check";
/// The message that has the alert series pushed.
pub const PUSH: &str = "source-disk.series.push";

#[derive(Clone, Debug, Default)]
pub struct Decide;

impl Decider for Decide {
    /// Nothing is kept; a `Value` so that what an earlier release journaled here still decodes.
    type State = Carry<serde_json::Value>;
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

    fn decide(
        &self,
        input: &Input<'_, Carry<serde_json::Value>, ()>,
    ) -> Decision<Carry<serde_json::Value>> {
        let mut d = Decision {
            effects: vec![],
            carry: input.carried.clone(),
            next_wake_ms: None,
        };
        if matches!(input.event, Event::Woke) {
            d.next_wake_ms = Some(input.now_ms + EVERY_MS);
            d.effects = vec![
                read(PUSH, &()),
                request(HOST_SECTION, "publish", &(), input.now_ms),
            ];
        }
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use decider::{Effect, Event};

    type State = Carry<serde_json::Value>;

    fn at(now_s: u64, event: &Event) -> Decision<State> {
        Decide.decide(&Input {
            event,
            now_ms: now_s * 1000,
            facts: Ok(&decider::Facts::default()),
            delivered: &[],
            carried: &State::default(),
            config: &(),
        })
    }

    #[test_id(tdv8uft)]
    #[test]
    fn a_wake_pushes_the_series_publishes_the_host_section_and_wakes_again_a_pass_later() {
        let d = at(1_000, &Event::Woke);
        let [Effect::Probe(push), Effect::Request(r)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(push.name, PUSH);
        assert_eq!(r.name, HOST_SECTION);
        assert_eq!(d.next_wake_ms, Some(1_000_000 + EVERY_MS));
    }

    #[test_id(tv36w7t)]
    #[test]
    fn an_answer_changes_nothing() {
        let answered = Event::Answered {
            asked: decider::Asked {
                name: HOST_SECTION.into(),
                input: String::new(),
            },
            outcome: decider::Outcome::Succeeded("published".into()),
        };
        let d = at(1_000, &answered);
        assert!(d.effects.is_empty());
        assert_eq!(d.next_wake_ms, None);
    }
}
