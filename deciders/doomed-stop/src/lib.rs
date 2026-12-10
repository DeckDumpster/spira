//! DOOMED STOP: a builder working stacked on a prerequisite at a tip a round or gate found red is
//! doomed to be sent back with it. It is asked to stop, its branch kept. One request for each
//! (bead, prerequisite, tip); the runner re-reads both rows and leaves a stop already pending.

use decider::{Arg, Ask, Decider, Decision, Effect, Event, Input, Request, Values};
use serde::Serialize;

use crate::sentinel_rows::{doomed, parse_rows};
use crate::sentinel_wire::EVERY_MS;

pub const NAME: &str = "doomed-stop";
const ROWS: &str = "rows";
const STOP: &str = "sentinel-pass.stop_doomed";
const DEADLINE_MS: u64 = 5_000;

/// What the stop's runner is handed: the doomed bead, the red prerequisite and the tip.
#[derive(Serialize)]
struct Stop<'a> {
    id: &'a str,
    label: &'a str,
    cause: &'a str,
    text: String,
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![Ask::read(ROWS, ["list", "--live"].map(Arg::text).to_vec())],
        }
    }
}

impl Decider for Decide {
    type State = ();
    type Config = ();

    fn min_gap_ms(_: &()) -> u64 {
        EVERY_MS
    }

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, (), ()>) -> Decision<()> {
        let effects = match (input.event, input.facts) {
            (Event::Woke, Ok(facts)) => facts
                .read(ROWS)
                .and_then(parse_rows)
                .map(|rows| {
                    doomed(&rows)
                        .into_iter()
                        .map(|(id, prereq, tip)| {
                            Effect::Request(Request {
                                name: STOP.into(),
                                key: format!("{id}:{prereq}:{tip}"),
                                input: serde_json::to_string(&Stop {
                                    id: &id,
                                    label: &prereq,
                                    cause: &tip,
                                    text: format!(
                                        "stopped: stacked on {prereq} at {tip}, which a round or gate found red"
                                    ),
                                })
                                .unwrap_or_default(),
                                deadline_ms: DEADLINE_MS,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default(),
            _ => vec![],
        };
        Decision {
            effects,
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

    fn turn(rows: &str) -> Decision<()> {
        let facts = Facts {
            reads: [(ROWS.to_string(), rows.to_string())].into(),
            ..Facts::default()
        };
        Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_MS,
            facts: Ok(&facts),
            delivered: &[],
            carried: &(),
            config: &(),
        })
    }

    fn stops(d: &Decision<()>) -> Vec<(String, serde_json::Value)> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == STOP => {
                    Some((r.key.clone(), serde_json::from_str(&r.input).unwrap()))
                }
                _ => None,
            })
            .collect()
    }

    const RED_PREREQ: &str = r#"[
        {"bead_id":"sp-a","state":"WORKING","stack":{"sp-p":"tip1"}},
        {"bead_id":"sp-p","state":"SUBMITTED","tip":"tip1","known_red":"1"}]"#;

    #[test_id(tq5mf0c)]
    #[test]
    fn a_working_row_stacked_on_a_red_tip_is_asked_to_stop_once_for_that_stack() {
        let d = turn(RED_PREREQ);
        let got = stops(&d);
        assert_eq!(got.len(), 1, "{:?}", d.effects);
        assert_eq!(got[0].0, "sp-a:sp-p:tip1");
        assert_eq!(
            got[0].1,
            serde_json::json!({
                "id": "sp-a", "label": "sp-p", "cause": "tip1",
                "text": "stopped: stacked on sp-p at tip1, which a round or gate found red"
            })
        );
    }

    #[test_id(trz4u1h)]
    #[test]
    fn nothing_is_stopped_when_the_prerequisite_moved_is_not_red_or_the_row_is_not_working() {
        for rows in [
            r#"[{"bead_id":"sp-a","state":"WORKING","stack":{"sp-p":"old"}},
                {"bead_id":"sp-p","state":"SUBMITTED","tip":"new","known_red":"1"}]"#,
            r#"[{"bead_id":"sp-a","state":"WORKING","stack":{"sp-p":"tip1"}},
                {"bead_id":"sp-p","state":"SUBMITTED","tip":"tip1","known_red":"0"}]"#,
            r#"[{"bead_id":"sp-a","state":"REWORK","stack":{"sp-p":"tip1"}},
                {"bead_id":"sp-p","state":"SUBMITTED","tip":"tip1","known_red":"1"}]"#,
        ] {
            assert!(stops(&turn(rows)).is_empty(), "{rows}");
        }
    }

    #[test_id(tbn7w3k)]
    #[test]
    fn a_stack_held_as_a_string_and_a_known_red_flag_that_is_true_read_the_same() {
        let rows = r#"[
            {"bead_id":"sp-a","state":"WORKING","stack":"{\"sp-p\":\"tip1\"}"},
            {"bead_id":"sp-p","state":"CERTIFIED","tip":"tip1","known_red":true}]"#;
        assert_eq!(stops(&turn(rows)).len(), 1);
    }

    #[test_id(t8d2q6s)]
    #[test]
    fn rows_that_could_not_be_read_stop_nothing_and_the_next_look_is_one_cadence_on() {
        let d = Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_MS,
            facts: Err("store down"),
            delivered: &[],
            carried: &(),
            config: &(),
        });
        assert!(d.effects.is_empty());
        assert_eq!(d.next_wake_ms, Some(NOW_MS + EVERY_MS));
        assert!(stops(&turn("not json")).is_empty());
    }
}
