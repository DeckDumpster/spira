//! INCONSISTENT ROWS: rows whose holder and state disagree. Detect only: the finding is carried,
//! and a carry that changed is journaled.

use decider::{Arg, Ask, Decider, Decision, Event, Input, Values};
use serde::{Deserialize, Serialize};

use crate::sentinel_rows::{parse_rows, LcRow};
use crate::sentinel_wire::EVERY_MS;

pub const NAME: &str = "inconsistent-rows";
const ROWS: &str = "rows";

/// What is carried: the findings of the last turn, one line for each row.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub inconsistent: Vec<String>,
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

/// States that give the holder up; SUBMITTED, CERTIFIED and IN_DELIVERY keep it for branch affinity.
fn holder_forbidden(state: &str) -> bool {
    matches!(
        state,
        "OPEN" | "READY" | "REWORK" | "LANDED" | "SUPERSEDED" | "DROPPED" | "DONE"
    )
}

pub fn inconsistent(rows: &[LcRow]) -> Vec<String> {
    rows.iter()
        .filter_map(|r| {
            if r.state == "WORKING" && r.holder.is_none() {
                Some(format!("INCONSISTENT\t{}\tWORKING with no holder", r.bead_id))
            } else if holder_forbidden(&r.state) && r.holder.is_some() {
                Some(format!(
                    "INCONSISTENT\t{}\t{} with a holder still set",
                    r.bead_id, r.state
                ))
            } else {
                None
            }
        })
        .collect()
}

impl Decider for Decide {
    type State = Carry;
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

    fn decide(&self, input: &Input<'_, Carry, ()>) -> Decision<Carry> {
        let found = match (input.event, input.facts) {
            (Event::Woke, Ok(facts)) => facts
                .read(ROWS)
                .and_then(parse_rows)
                .map(|rows| Carry {
                    inconsistent: inconsistent(&rows),
                })
                .ok(),
            _ => None,
        };
        Decision {
            effects: vec![],
            carry: found.unwrap_or_else(|| input.carried.clone()),
            next_wake_ms: Some(input.now_ms + EVERY_MS),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use decider::Facts;

    const NOW_MS: u64 = 1_000_000;

    fn turn(rows: &str, carried: &Carry) -> Decision<Carry> {
        let facts = Facts {
            reads: [(ROWS.to_string(), rows.to_string())].into(),
            ..Facts::default()
        };
        Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_MS,
            facts: Ok(&facts),
            delivered: &[],
            carried,
            config: &(),
        })
    }

    #[test_id(tyugycm)]
    #[test]
    fn a_working_row_with_no_holder_and_an_idle_row_with_one_are_each_a_finding() {
        let d = turn(
            r#"[{"bead_id":"sp-a","state":"WORKING"},
                {"bead_id":"sp-b","state":"READY","holder":"dwarf-1"},
                {"bead_id":"sp-c","state":"WORKING","holder":"dwarf-2"},
                {"bead_id":"sp-d","state":"SUBMITTED","holder":"dwarf-3"}]"#,
            &Carry::default(),
        );
        assert_eq!(
            d.carry.inconsistent,
            [
                "INCONSISTENT\tsp-a\tWORKING with no holder",
                "INCONSISTENT\tsp-b\tREADY with a holder still set"
            ]
        );
        assert!(d.effects.is_empty());
    }

    #[test_id(tazycbt)]
    #[test]
    fn a_row_mended_is_dropped_from_what_is_carried_and_a_clean_set_carries_none() {
        let first = turn(r#"[{"bead_id":"sp-a","state":"WORKING"}]"#, &Carry::default());
        let mended = turn(
            r#"[{"bead_id":"sp-a","state":"WORKING","holder":"dwarf-1"}]"#,
            &first.carry,
        );
        assert!(mended.carry.inconsistent.is_empty());
    }

    #[test_id(tt9sikm)]
    #[test]
    fn rows_that_could_not_be_read_leave_the_findings_carried_and_the_next_look_is_one_cadence_on() {
        let carried = Carry {
            inconsistent: vec!["INCONSISTENT\tsp-a\tWORKING with no holder".into()],
        };
        let down = Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_MS,
            facts: Err("store down"),
            delivered: &[],
            carried: &carried,
            config: &(),
        });
        assert_eq!(down.carry, carried);
        assert_eq!(down.next_wake_ms, Some(NOW_MS + EVERY_MS));
        assert_eq!(turn("not json", &carried).carry, carried);
    }
}
