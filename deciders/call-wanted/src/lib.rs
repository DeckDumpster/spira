//! CALL WANTED: plan beads are ready, so the builder is wanted. The count of the plan's claimable
//! beads is handed to `sentinel-call` on its own stream as a `call.wanted`.

use decider::{Arg, Ask, Decider, Decision, Effect, Event, Input, Values};

use crate::sentinel_call::{CALL_WANTED, STREAM};
use crate::sentinel_pure::{plan_labels, plan_ready};
use crate::sentinel_wire::EVERY_MS;

pub const NAME: &str = "call-wanted";
const CLAIMABLE: &str = "claimable";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub scope: String,
    pub no_loop: String,
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![Ask::read(CLAIMABLE, vec![Arg::text("claimable")])],
        }
    }
}

impl Decider for Decide {
    type State = ();
    type Config = Config;

    fn min_gap_ms(_: &Config) -> u64 {
        EVERY_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            scope: values.get("SPIRA_SCOPE_LABEL")?.to_string(),
            no_loop: values.get("SPIRA_NO_LOOP_LABEL")?.to_string(),
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, (), Config>) -> Decision<()> {
        let ready = match (input.event, input.facts) {
            (Event::Woke, Ok(facts)) => facts
                .read(CLAIMABLE)
                .and_then(|view| {
                    plan_ready(view, &plan_labels(&input.config.scope), &input.config.no_loop)
                })
                .ok()
                .filter(|n| *n > 0),
            _ => None,
        };
        Decision {
            effects: ready
                .map(|n| Effect::Emit {
                    stream: STREAM.into(),
                    tag: CALL_WANTED.into(),
                    body: serde_json::json!({ "plan_ready": n }).to_string(),
                })
                .into_iter()
                .collect(),
            carry: (),
            next_wake_ms: Some(input.now_ms + EVERY_MS),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use decider::Facts;

    const NOW_MS: u64 = 1_000_000;

    fn config() -> Config {
        Config {
            scope: "spira".into(),
            no_loop: "skip-plan".into(),
        }
    }

    fn turn(claimable: &str) -> Decision<()> {
        let facts = Facts {
            reads: [(CLAIMABLE.to_string(), claimable.to_string())].into(),
            ..Facts::default()
        };
        Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_MS,
            facts: Ok(&facts),
            delivered: &[],
            carried: &(),
            config: &config(),
        })
    }

    const TWO_READY: &str = r#"{"content_error":null,"beads":[
        {"bead_id":"sp-a","verdict":"claimable","content":{"labels":["spira","plan"]}},
        {"bead_id":"sp-b","verdict":"claimable","content":{"labels":["spira","plan"]}},
        {"bead_id":"sp-c","verdict":"claimable","content":{"labels":["spira"]}},
        {"bead_id":"sp-d","verdict":"blocked","content":{"labels":["spira","plan"]}}]}"#;

    #[test_id(t3o14c3)]
    #[test]
    fn plan_beads_ready_wake_the_call_on_its_own_stream_with_the_count() {
        let d = turn(TWO_READY);
        assert_eq!(
            d.effects,
            [Effect::Emit {
                stream: STREAM.into(),
                tag: CALL_WANTED.into(),
                body: r#"{"plan_ready":2}"#.into(),
            }]
        );
    }

    #[test_id(t1uc9cx)]
    #[test]
    fn no_plan_bead_ready_or_a_view_that_could_not_be_read_wakes_no_one() {
        assert!(turn(r#"{"content_error":null,"beads":[]}"#).effects.is_empty());
        assert!(turn(r#"{"content_error":"down","beads":[]}"#).effects.is_empty());
        assert!(turn("not json").effects.is_empty());
        let down = Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_MS,
            facts: Err("store down"),
            delivered: &[],
            carried: &(),
            config: &config(),
        });
        assert!(down.effects.is_empty());
        assert_eq!(down.next_wake_ms, Some(NOW_MS + EVERY_MS));
    }
}
