//! JUNK ROW: a READY lifecycle row whose id is no bead in the store. The READY list and the
//! beads the store holds for the ids the previous turn saw arrive as facts; the step is the
//! `drop` of the first such row.

use std::collections::BTreeSet;

use decider::{Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Row, Values};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::row_hysteresis::{self as hysteresis, Keep, Limits, Reading};

pub const NAME: &str = "junk-row";
const READY: &str = "ready";
const KNOWN: &str = "known";
/// What stands for no id in the read of beads: an empty `--id` would ask for every bead.
const NO_ID: &str = "none";
const REASON: &str = "reconciler: READY lifecycle row whose id is no bead in the store";
const ACTOR: &str = "reconciler";
const ROW: hysteresis::Row = hysteresis::Row {
    name: NAME,
    resource: "ready-rows",
    verb: "drop-row",
    frees: false,
};

#[derive(Clone, Debug)]
pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![
                Ask::read(READY, ["list", "--state", "READY"].map(decider::Arg::text).to_vec()),
                Ask::read(
                    KNOWN,
                    ["content", "list", "--all", "--brief", "--json", "--limit", "0", "--id"]
                        .map(decider::Arg::text)
                        .into_iter()
                        .chain([decider::Arg::carried("/ids", NO_ID)]) // not a path: a JSON pointer into the carry
                        .collect(),
                ),
            ],
        }
    }
}

/// Carried between turns: the row's history, and the READY ids the next read of beads is for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub keep: Keep,
    pub ids: String,
}

impl Default for Carry {
    fn default() -> Self {
        Carry {
            keep: Keep::default(),
            ids: NO_ID.to_string(),
        }
    }
}

/// The ids of the READY rows `list` printed, in its order.
fn ready_ids(listed: &str) -> Result<Vec<String>, String> {
    let rows: Vec<Value> = serde_json::from_str(listed.trim())
        .map_err(|e| format!("spira-lc list: not JSON: {e}"))?;
    Ok(rows
        .iter()
        .filter(|r| r["state"].as_str() == Some("READY"))
        .filter_map(|r| r["bead_id"].as_str().filter(|id| !id.is_empty()))
        .map(str::to_string)
        .collect())
}

/// The ids the store holds a bead for among the `content list` it printed.
fn known_ids(listed: &str) -> Result<BTreeSet<String>, String> {
    let rows: Vec<Value> = serde_json::from_str(listed.trim())
        .map_err(|e| format!("content list: unparsable json: {e}"))?;
    Ok(rows
        .iter()
        .filter_map(|r| r["id"].as_str().map(str::to_string))
        .collect())
}

/// The READY ids with no bead, among those the read of beads was for.
fn junk(ready: &[String], asked: &str, known: &BTreeSet<String>) -> Result<Vec<String>, String> {
    let covered: BTreeSet<&str> = asked.split(',').filter(|id| *id != NO_ID).collect();
    if known.is_empty() && !covered.is_empty() {
        return Err(format!("the store knows none of {} READY ids", covered.len()));
    }
    Ok(ready
        .iter()
        .filter(|id| covered.contains(id.as_str()) && !known.contains(*id))
        .cloned()
        .collect())
}

fn joined(ready: &[String]) -> String {
    if ready.is_empty() {
        NO_ID.to_string()
    } else {
        ready.join(",")
    }
}

impl Decide {
    fn woke(&self, input: &Input<'_, Carry, Limits>) -> Decision<Carry> {
        let (now, limits) = (input.now_ms, input.config);
        let mut keep = input.carried.keep.clone();
        let mut ids = input.carried.ids.clone();
        let mut recheck = false;
        let mut first = None;
        let reading = match input.facts {
            Err(why) => Reading::Unreadable(why.to_string()),
            Ok(facts) => match facts
                .read(READY)
                .and_then(ready_ids)
                .and_then(|ready| {
                    let known = known_ids(facts.read(KNOWN)?)?;
                    let found = junk(&ready, &input.carried.ids, &known)?;
                    Ok((ready, found))
                }) {
                Ok((ready, found)) => {
                    ids = joined(&ready);
                    recheck = ids != input.carried.ids;
                    first = found.first().cloned();
                    keep.what = format!("READY junk rows: {}", hysteresis::named(&found));
                    Reading::Gap(found.len() as f64)
                }
                Err(why) => Reading::Unreadable(why),
            },
        };
        let (effects, due) = hysteresis::advance(&mut keep, now, reading, &ROW, limits, |_| {
            first.map(|id| {
                Effect::Request(Request::store_call(
                    &format!("{NAME}:{now}"),
                    &["drop", &id, REASON, ACTOR],
                    hysteresis::CALL_DEADLINE_MS,
                ))
            })
        });
        Decision {
            effects,
            carry: Carry { keep, ids },
            next_wake_ms: if recheck { Some(now) } else { due },
        }
    }

    fn answered(&self, asked: &Asked, outcome: &Outcome, carried: &Carry) -> Decision<Carry> {
        let mut keep = carried.keep.clone();
        if hysteresis::is_raise(&asked.input) && !matches!(outcome, Outcome::Succeeded(_)) {
            keep.handoff_refused();
        }
        Decision {
            effects: vec![],
            carry: Carry {
                keep,
                ids: carried.ids.clone(),
            },
            next_wake_ms: None,
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Limits;

    fn period_ms(config: &Limits) -> u64 {
        config.backstop_ms
    }
    const ROWS: &'static [Row] = &[];

    fn configure(values: &Values) -> Result<Limits, String> {
        Limits::configure(values)
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Limits>) -> Decision<Carry> {
        match input.event {
            Event::Woke => self.woke(input),
            Event::Answered { asked, outcome } => self.answered(asked, outcome, input.carried),
            Event::Heard { .. } => Decision {
                effects: vec![],
                carry: input.carried.clone(),
                next_wake_ms: None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use decider::Facts;

    use super::*;
    use crate::row_hysteresis::fixture::*;

    fn listed(ids: &[&str]) -> String {
        let rows: Vec<Value> = ids
            .iter()
            .map(|id| serde_json::json!({"bead_id": id, "state": "READY"}))
            .collect();
        serde_json::to_string(&rows).unwrap()
    }

    fn held(ids: &[&str]) -> String {
        let rows: Vec<Value> = ids.iter().map(|id| serde_json::json!({"id": id})).collect();
        serde_json::to_string(&rows).unwrap()
    }

    fn facts(ready: &[&str], known: &[&str]) -> Facts {
        Facts {
            reads: BTreeMap::from([(READY.into(), listed(ready)), (KNOWN.into(), held(known))]),
            ..Facts::default()
        }
    }

    fn carrying(ids: &str, keep: Keep) -> Carry {
        Carry {
            keep,
            ids: ids.to_string(),
        }
    }

    fn turn(now: u64, carried: &Carry, facts: Result<&Facts, &str>) -> Decision<Carry> {
        Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: now,
            facts,
            delivered: &[],
            carried,
            config: &limits(),
        })
    }

    /// Turns at each wake the row asks for, over a store that keeps the same junk row, until `last`.
    fn standing(until: u64) -> Vec<Decision<Carry>> {
        let f = facts(&["sp-a", "sp-b"], &["sp-a"]);
        let (mut carried, mut now, mut out) = (carrying("sp-a,sp-b", Keep::default()), 0, vec![]);
        while now <= until {
            let d = turn(now, &carried, Ok(&f));
            carried = d.carry.clone();
            now = d.next_wake_ms.unwrap_or(now + BACKSTOP_MS);
            out.push(d);
        }
        out
    }

    #[test_id(txacn0t)]
    #[test]
    fn a_ready_row_with_no_bead_is_dropped_by_the_actor_with_the_reason() {
        let f = facts(&["sp-a", "sp-b"], &["sp-a"]);
        let d = turn(5_000, &carrying("sp-a,sp-b", Keep::default()), Ok(&f));
        assert_eq!(
            calls(&d.effects),
            [[
                "drop",
                "sp-b",
                "reconciler: READY lifecycle row whose id is no bead in the store",
                "reconciler"
            ]]
        );
        assert_eq!(d.next_wake_ms, Some(5_000 + BACKSTOP_MS));
    }

    #[test_id(tkb2w7p)]
    #[test]
    fn only_the_first_of_two_junk_rows_is_dropped_in_a_turn() {
        let f = facts(&["sp-a", "sp-b", "sp-c"], &["sp-a"]);
        let d = turn(0, &carrying("sp-a,sp-b,sp-c", Keep::default()), Ok(&f));
        assert_eq!(calls(&d.effects).len(), 1);
        assert_eq!(calls(&d.effects)[0][1], "sp-b");
        assert_eq!(d.carry.keep.steps[0].gap_before, 2.0);
    }

    #[test_id(tiw3qge)]
    #[test]
    fn nothing_is_dropped_while_every_ready_row_has_a_bead() {
        let f = facts(&["sp-a", "sp-b"], &["sp-a", "sp-b"]);
        let d = turn(0, &carrying("sp-a,sp-b", Keep::default()), Ok(&f));
        assert!(d.effects.is_empty());
        assert_eq!(d.carry.keep, Keep::default());
    }

    #[test_id(t886fus)]
    #[test]
    fn a_row_that_turned_ready_since_the_last_turn_is_checked_by_the_turn_that_follows_at_once() {
        let f = facts(&["sp-new"], &[]);
        let d = turn(7_000, &Carry::default(), Ok(&f));
        assert!(d.effects.is_empty());
        assert_eq!(d.carry.ids, "sp-new");
        assert_eq!(d.next_wake_ms, Some(7_000));
        let known = facts(&["sp-new"], &[]);
        let next = turn(7_000, &d.carry, Ok(&known));
        assert!(next.effects.is_empty(), "the store knows none of the ids it was asked");
    }

    #[test_id(trye162)]
    #[test]
    fn the_read_of_beads_is_for_the_ids_the_last_turn_carried_and_names_no_id_before_any() {
        let asks = Decide::default();
        let Ask::Read { argv, .. } = &asks.declares()[1] else {
            panic!("the beads are a declared read")
        };
        assert_eq!(
            argv.last(),
            Some(&decider::Arg::carried("/ids", "none")), // not a path: a JSON pointer into the carry
            "{argv:?}"
        );
        let first = turn(0, &Carry::default(), Ok(&facts(&[], &[])));
        assert_eq!(first.carry.ids, "none", "an empty list never asks for every bead");
    }

    #[test_id(t9q7e5k)]
    #[test]
    fn a_store_that_knows_none_of_the_ids_asked_drops_nothing_and_is_unreadable() {
        let f = facts(&["sp-a", "sp-b"], &[]);
        let d = turn(0, &carrying("sp-a,sp-b", Keep::default()), Ok(&f));
        assert!(d.effects.is_empty());
        assert_eq!(d.carry.keep.unreadable, Some((0, false)));
    }

    #[test_id(tqbvkzj)]
    #[test]
    fn a_read_the_store_could_not_answer_drops_nothing() {
        let d = turn(0, &carrying("sp-a", Keep::default()), Err("store unavailable"));
        assert!(d.effects.is_empty());
        assert_eq!(d.carry.ids, "sp-a");
    }

    #[test_id(td1dyys)]
    #[test]
    fn a_read_unreadable_past_the_grace_is_handed_to_an_incident_once() {
        let carried = carrying("sp-a", Keep::default());
        let first = turn(0, &carried, Err("store unavailable"));
        let early = turn(GRACE_MS - 1, &first.carry, Err("store unavailable"));
        assert!(early.effects.is_empty());
        let late = turn(GRACE_MS, &early.carry, Err("store unavailable"));
        assert_eq!(
            incidents(&late.effects),
            [(
                "reconciler:junk-row".to_string(),
                "reconciler row junk-row: its reading has gone unanswered past grace".to_string()
            )]
        );
        assert!(turn(GRACE_MS + 1, &late.carry, Err("store unavailable")).effects.is_empty());
    }

    #[test_id(tmaigxc)]
    #[test]
    fn steps_that_do_not_close_the_gap_are_handed_to_an_incident_at_the_handoff_count() {
        let turns = standing(3_600_000);
        let steps = turns.iter().flat_map(|d| calls(&d.effects)).filter(|c| c[0] == "drop").count();
        let raised: Vec<_> = turns.iter().flat_map(|d| incidents(&d.effects)).collect();
        assert_eq!(steps, HANDOFF as usize);
        assert_eq!(
            raised,
            [(
                "reconciler:junk-row".to_string(),
                "reconciler row junk-row: READY junk rows: sp-b".to_string()
            )]
        );
    }

    #[test_id(tz6timy)]
    #[test]
    fn a_step_that_closed_the_gap_leaves_no_history_and_the_next_turn_takes_no_step() {
        let f = facts(&["sp-a", "sp-b"], &["sp-a"]);
        let stepped = turn(0, &carrying("sp-a,sp-b", Keep::default()), Ok(&f));
        let done = facts(&["sp-a"], &["sp-a"]);
        let next = turn(BACKSTOP_MS, &stepped.carry, Ok(&done));
        assert!(next.effects.is_empty());
        assert_eq!(next.carry.keep, Keep::default());
    }

    #[test_id(tnf2fxj)]
    #[test]
    fn an_incident_the_store_refused_is_raised_again_and_a_step_answer_changes_nothing() {
        let turns = standing(3_600_000);
        let handed = turns.last().unwrap().carry.clone();
        assert!(handed.keep.handed_off_ms.is_some());
        let answer = |name: &str, argv: &[&str], outcome: Outcome| {
            Decide::default().decide(&Input {
                event: &Event::Answered {
                    asked: Asked {
                        name: name.into(),
                        input: decider::Request::store_call("k", argv, 1).input,
                    },
                    outcome,
                    },
                now_ms: 0,
                facts: Ok(&Facts::default()),
                delivered: &[],
                carried: &handed,
                config: &limits(),
            })
        };
        let dropped = answer("store.call", &["drop", "sp-b", "r", "reconciler"], Outcome::Failed("no".into()));
        assert_eq!(dropped.carry, handed);
        let refused = answer("store.call", &["incidents", "raise", "{}"], Outcome::Failed("no".into()));
        assert_eq!(refused.carry.keep.handed_off_ms, None);
        let filed = answer("store.call", &["incidents", "raise", "{}"], Outcome::Succeeded(String::new()));
        assert_eq!(filed.carry, handed);
    }

    #[test_id(ttrelx9)]
    #[test]
    fn the_config_is_the_limits_every_row_reads_and_a_bad_one_is_refused_by_name() {
        assert_eq!(Decide::configure(&values(&[])), Ok(limits()));
        let why = Decide::configure(&values(&[(hysteresis::GRACE_KEY, "0")])).unwrap_err();
        assert!(why.contains(hysteresis::GRACE_KEY), "{why}");
    }
}
