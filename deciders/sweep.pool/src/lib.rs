//! What `sweep.pool` decides: each wake asks `worker-housekeeping` for one pass over the build
//! pool. One pass is in flight at a time; a wake during it asks for one more after it.

use decider::{Ask, Asked, Decider, Decision, Effect, Event, Input, Request, Values, Watch};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "sweep.pool";
pub const RUN: &str = "sweep.pool.run";
pub const BASE_KEY: &str = "SPIRA_DWARF_BUILD_BASE";
pub const STATE_DIR_KEY: &str = "SPIRA_ROUND_VM_STATE_DIR";
pub const DEADLINE_MS: u64 = 3_600_000;
/// The least time between two wakes.
const GAP_MS: u64 = 1_000;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub asked: Option<u64>,
    pub again: bool,
}

fn pass(now_ms: u64) -> Effect {
    Effect::Probe(Request {
        name: RUN.to_string(),
        key: format!("{RUN}/{now_ms}"),
        input: String::new(),
        deadline_ms: DEADLINE_MS,
    })
}

#[derive(Default)]
pub struct Decide;

impl Decider for Decide {
    type State = Carry;
    type Config = ();
    /// The service removes the markers it has read: a removal wakes nothing.
    const ARRIVALS: &'static [Watch] = &[Watch::EachPathUnder(BASE_KEY, ".released")];
    const WATCHES: &'static [Watch] = &[Watch::PathOrBelow {
        key: STATE_DIR_KEY,
        root: decider::Root::Run,
        under: "round-vm",
        below: &["host-round.lock"],
    }];

    fn min_gap_ms(_: &()) -> u64 {
        GAP_MS
    }

    fn configure(values: &Values) -> Result<(), String> {
        values.get(BASE_KEY).map(drop)
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, ()>) -> Decision<Carry> {
        let (carry, now_ms) = (input.carried, input.now_ms);
        let mut decision = Decision {
            effects: vec![],
            carry: carry.clone(),
            next_wake_ms: None,
        };
        let in_flight = carry
            .asked
            .is_some_and(|at| now_ms.saturating_sub(at) < DEADLINE_MS);
        match input.event {
            Event::Woke if in_flight => decision.carry.again = true,
            Event::Woke => {
                decision.carry = Carry {
                    asked: Some(now_ms),
                    again: false,
                };
                decision.effects.push(pass(now_ms));
            }
            Event::Answered {
                asked: Asked { name, .. },
                ..
            } if name == RUN => {
                decision.carry = Carry {
                    asked: carry.again.then_some(now_ms),
                    again: false,
                };
                if carry.again {
                    decision.effects.push(pass(now_ms));
                }
            }
            Event::Answered { .. } | Event::Heard { .. } => {}
        }
        if &decision.carry != carry {
            decision.effects.push(Effect::CarryUnjournaled);
        }
        decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use decider::Outcome;

    fn turn(now_ms: u64, carried: &Carry, event: &Event) -> Decision<Carry> {
        Decide.decide(&Input {
            event,
            now_ms,
            facts: Ok(&decider::Facts::default()),
            delivered: &[],
            carried,
            config: &(),
        })
    }

    #[test_id(tn6c8qy)]
    #[test]
    fn a_wake_during_a_pass_asks_for_one_more_after_it() {
        let first = turn(1, &Carry::default(), &Event::Woke);
        assert!(matches!(&first.effects[0], Effect::Probe(p) if p.name == RUN));
        let second = turn(2, &first.carry, &Event::Woke);
        assert!(!second.effects.iter().any(|e| matches!(e, Effect::Probe(_))));
        let answered = Event::Answered {
            asked: Asked {
                name: RUN.into(),
                input: String::new(),
            },
            outcome: Outcome::Succeeded(String::new()),
        };
        let third = turn(3, &second.carry, &answered);
        assert!(matches!(&third.effects[0], Effect::Probe(p) if p.name == RUN));
        assert!(!third.carry.again);
    }
}
