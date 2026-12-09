//! A decider for the test of composing a row from a declaration alone: each wake it asks for one
//! `fixture.say` whose input is the value of its config key.

use decider::{Ask, Decider, Decision, Effect, Event, Input, Request, Values};

const WORD: &str = "FIXTURE_ECHO_WORD";

#[derive(Default)]
pub struct Decide;

impl Decider for Decide {
    type State = ();
    type Config = String;

    fn min_gap_ms(_: &String) -> u64 {
        7_000
    }

    fn configure(values: &Values) -> Result<String, String> {
        values.get(WORD).map(str::to_string)
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, (), String>) -> Decision<()> {
        let say = Request {
            name: "fixture.say".into(),
            key: format!("say/{}", input.now_ms),
            input: input.config.clone(),
            deadline_ms: 1_000,
        };
        Decision {
            effects: match input.event {
                Event::Woke => vec![Effect::Request(say)],
                Event::Answered { .. } | Event::Heard { .. } => vec![],
            },
            carry: (),
            next_wake_ms: None,
        }
    }
}
