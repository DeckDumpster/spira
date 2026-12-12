//! EPIC EDGES: a `blocks` edge onto an open epic can never clear, because an epic closes only when
//! its children do. The open epics and the edges that depend on the epics the previous turn saw
//! arrive as facts; the step rewrites the first such edge as parent-child.

use std::collections::BTreeSet;

use decider::{Arg, Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Row, Values};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::row_hysteresis::{self as hysteresis, Keep, Limits, Reading};

pub const NAME: &str = "epic-edges";
const EPICS: &str = "epics";
const EDGES: &str = "edges";
/// What stands for no id in the read of edges: an empty `--ids` would name no epic.
const NO_ID: &str = "none";
const ROW: hysteresis::Row = hysteresis::Row {
    name: NAME,
    resource: "epic-edges",
    verb: "convert-edge",
};

#[derive(Clone, Debug)]
pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![
                Ask::read(
                    EPICS,
                    ["plan", "items", "--type", "epic", "--open"].map(Arg::text).to_vec(),
                ),
                Ask::read(
                    EDGES,
                    vec![
                        Arg::text("plan"),
                        Arg::text("edges"),
                        Arg::text("--ids"),
                        Arg::carried("/epics", NO_ID), // not a path: a JSON pointer into the carry
                        Arg::text("--dependents"),
                    ],
                ),
            ],
        }
    }
}

/// Carried between turns: the row's history, and the open epics the next read of edges is for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub keep: Keep,
    pub epics: String,
    /// The `[child, epic]` of an edge removed whose parent-child replacement is not yet in.
    pub restore: Option<[String; 2]>,
}

impl Default for Carry {
    fn default() -> Self {
        Carry {
            keep: Keep::default(),
            epics: NO_ID.to_string(),
            restore: None,
        }
    }
}

/// The JSON object a `plan` verb printed, skipping any notice lines before it.
fn plan_json(out: &str) -> Result<Value, String> {
    out.char_indices()
        .filter(|&(i, c)| c == '{' && (i == 0 || out.as_bytes()[i - 1] == b'\n'))
        .find_map(|(i, _)| serde_json::from_str(&out[i..]).ok())
        .ok_or_else(|| {
            format!(
                "plan: no JSON in {:?}",
                out.chars().take(120).collect::<String>()
            )
        })
}

fn open_epics(printed: &str) -> Result<Vec<String>, String> {
    Ok(plan_json(printed)?["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| i["id"].as_str().map(str::to_string))
        .collect())
}

/// `(child, epic)` for each `blocks` edge the printed edges hold, in order.
fn blocks_edges(printed: &str) -> Result<Vec<(String, String)>, String> {
    let edges = plan_json(printed)?;
    let edges = edges["edges"]
        .as_array()
        .ok_or_else(|| "plan edges: no edges list".to_string())?;
    Ok(edges
        .iter()
        .filter(|e| e["type"].as_str() == Some("blocks"))
        .filter_map(|e| {
            Some((
                e["issue_id"].as_str()?.to_string(),
                e["depends_on_id"].as_str()?.to_string(),
            ))
        })
        .collect())
}

fn joined(epics: &[String]) -> String {
    if epics.is_empty() {
        NO_ID.to_string()
    } else {
        epics.join(",")
    }
}

fn call(key: String, argv: &[&str]) -> Effect {
    Effect::Request(Request::store_call(&key, argv, hysteresis::CALL_DEADLINE_MS))
}

fn remove(now: u64, child: &str, epic: &str) -> Effect {
    call(format!("{NAME}:{now}"), &["content", "dep", "remove", child, epic])
}

fn add(now: u64, child: &str, epic: &str) -> Effect {
    call(
        format!("{NAME}:{now}:add"),
        &["content", "dep", "add", child, epic, "--type", "parent-child"],
    )
}

impl Decide {
    fn woke(&self, input: &Input<'_, Carry, Limits>) -> Decision<Carry> {
        let (now, limits) = (input.now_ms, input.config);
        if let Some([child, epic]) = &input.carried.restore {
            return Decision {
                effects: vec![add(now, child, epic)],
                carry: input.carried.clone(),
                next_wake_ms: Some(now + limits.backstop_ms),
            };
        }
        let mut keep = input.carried.keep.clone();
        let mut epics = input.carried.epics.clone();
        let mut recheck = false;
        let mut first = None;
        let reading = match input.facts {
            Err(why) => Reading::Unreadable(why.to_string()),
            Ok(facts) => match facts.read(EPICS).and_then(open_epics).and_then(|open| {
                let covered: BTreeSet<&str> = input
                    .carried
                    .epics
                    .split(',')
                    .filter(|e| *e != NO_ID)
                    .collect();
                let edges = blocks_edges(facts.read(EDGES)?)?;
                let found: Vec<_> = edges
                    .into_iter()
                    .filter(|(_, epic)| covered.contains(epic.as_str()) && open.contains(epic))
                    .collect();
                Ok((open, found))
            }) {
                Ok((open, found)) => {
                    epics = joined(&open);
                    recheck = epics != input.carried.epics;
                    first = found.first().cloned();
                    Reading::Gap(found.len() as f64)
                }
                Err(why) => Reading::Unreadable(why),
            },
        };
        let (effects, due) = hysteresis::advance(&mut keep, now, reading, &ROW, limits, |_| {
            first.map(|(child, epic)| remove(now, &child, &epic))
        });
        Decision {
            effects,
            carry: Carry {
                keep,
                epics,
                restore: None,
            },
            next_wake_ms: Some(if recheck { now } else { due }),
        }
    }

    fn answered(
        &self,
        now: u64,
        asked: &Asked,
        outcome: &Outcome,
        carried: &Carry,
    ) -> Decision<Carry> {
        let mut keep = carried.keep.clone();
        let mut effects = vec![];
        let mut restore = carried.restore.clone();
        let argv = decider::store_argv(&asked.input).unwrap_or_default();
        let words: Vec<&str> = argv.iter().map(String::as_str).collect();
        match (&words[..], outcome) {
            (["incidents", "raise", ..], Outcome::Succeeded(_)) => {}
            (["incidents", "raise", ..], _) => keep.handoff_refused(),
            (["content", "dep", "remove", child, epic], Outcome::Succeeded(_)) => {
                restore = Some([child.to_string(), epic.to_string()]);
                effects.push(add(now, child, epic));
            }
            (["content", "dep", "add", ..], Outcome::Succeeded(_)) => restore = None,
            _ => {}
        }
        Decision {
            effects,
            carry: Carry {
                keep,
                epics: carried.epics.clone(),
                restore,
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
            Event::Answered { asked, outcome } => {
                self.answered(input.now_ms, asked, outcome, input.carried)
            }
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

    fn epics(ids: &[&str]) -> String {
        let items: Vec<Value> = ids.iter().map(|id| serde_json::json!({"id": id})).collect();
        format!("notice\n{}", serde_json::json!({"items": items}))
    }

    fn edges(pairs: &[(&str, &str, &str)]) -> String {
        let edges: Vec<Value> = pairs
            .iter()
            .map(|(child, epic, kind)| {
                serde_json::json!({"issue_id": child, "depends_on_id": epic, "type": kind})
            })
            .collect();
        serde_json::json!({"edges": edges}).to_string()
    }

    fn facts(open: &[&str], pairs: &[(&str, &str, &str)]) -> Facts {
        Facts {
            reads: BTreeMap::from([(EPICS.into(), epics(open)), (EDGES.into(), edges(pairs))]),
            ..Facts::default()
        }
    }

    fn carrying(epics: &str, keep: Keep) -> Carry {
        Carry {
            epics: epics.to_string(),
            keep,
            restore: None,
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

    fn answered(now: u64, argv: &[&str], outcome: Outcome, carried: &Carry) -> Decision<Carry> {
        Decide::default().decide(&Input {
            event: &Event::Answered {
                asked: Asked {
                    name: decider::STORE_CALL.into(),
                    input: Request::store_call("k", argv, 1).input,
                },
                outcome,
            },
            now_ms: now,
            facts: Ok(&Facts::default()),
            delivered: &[],
            carried,
            config: &limits(),
        })
    }

    #[test_id(tqp2lou)]
    #[test]
    fn an_edge_removed_whose_replacement_failed_is_added_again_at_the_next_wake_until_it_is_in() {
        let removed = answered(
            1,
            &["content", "dep", "remove", "sp-c", "sp-e"],
            Outcome::Succeeded(String::new()),
            &carrying("sp-e", Keep::default()),
        );
        let add_argv = ["content", "dep", "add", "sp-c", "sp-e", "--type", "parent-child"];
        let failed = answered(2, &add_argv, Outcome::Failed("no".into()), &removed.carry);
        assert!(failed.carry.restore.is_some());
        let f = facts(&["sp-e"], &[]);
        let again = turn(60_000, &failed.carry, Ok(&f));
        assert_eq!(calls(&again.effects), [add_argv]);
        let done = answered(61_000, &add_argv, Outcome::Succeeded(String::new()), &again.carry);
        assert_eq!(done.carry.restore, None);
        assert!(calls(&turn(120_000, &done.carry, Ok(&f)).effects).is_empty());
    }

    #[test_id(tznreqf)]
    #[test]
    fn a_blocks_edge_onto_an_open_epic_is_converted_by_removing_it_first() {
        let f = facts(&["sp-e"], &[("sp-c", "sp-e", "blocks")]);
        let d = turn(9_000, &carrying("sp-e", Keep::default()), Ok(&f));
        assert_eq!(calls(&d.effects), [["content", "dep", "remove", "sp-c", "sp-e"]]);
        assert_eq!(d.next_wake_ms, Some(9_000 + BACKSTOP_MS));
    }

    #[test_id(t6x4zcx)]
    #[test]
    fn the_parent_child_edge_is_added_once_the_blocks_edge_is_removed_and_not_before() {
        let held = carrying("sp-e", Keep::default());
        let removed = answered(
            2_000,
            &["content", "dep", "remove", "sp-c", "sp-e"],
            Outcome::Succeeded(String::new()),
            &held,
        );
        assert_eq!(
            calls(&removed.effects),
            [["content", "dep", "add", "sp-c", "sp-e", "--type", "parent-child"]]
        );
        let refused = answered(
            2_000,
            &["content", "dep", "remove", "sp-c", "sp-e"],
            Outcome::Failed("refused".into()),
            &held,
        );
        assert!(refused.effects.is_empty());
    }

    #[test_id(ts1pah3)]
    #[test]
    fn only_the_first_of_two_edges_is_converted_in_a_turn_and_the_gap_counts_both() {
        let f = facts(
            &["sp-e", "sp-f"],
            &[("sp-c", "sp-e", "blocks"), ("sp-d", "sp-f", "blocks")],
        );
        let d = turn(0, &carrying("sp-e,sp-f", Keep::default()), Ok(&f));
        assert_eq!(calls(&d.effects).len(), 1);
        assert_eq!(d.carry.keep.steps[0].gap_before, 2.0);
    }

    #[test_id(tfjsgbh)]
    #[test]
    fn an_edge_of_another_kind_or_onto_an_epic_that_is_no_longer_open_is_left_alone() {
        let f = facts(&["sp-e"], &[("sp-c", "sp-e", "parent-child"), ("sp-d", "sp-old", "blocks")]);
        let d = turn(0, &carrying("sp-e,sp-old", Keep::default()), Ok(&f));
        assert!(d.effects.is_empty());
        assert_eq!(d.carry.keep, Keep::default());
    }

    #[test_id(tz4lr4v)]
    #[test]
    fn an_epic_opened_since_the_last_turn_is_read_for_edges_by_the_turn_that_follows_at_once() {
        let f = facts(&["sp-e"], &[]);
        let d = turn(4_000, &Carry::default(), Ok(&f));
        assert!(d.effects.is_empty());
        assert_eq!((d.carry.epics.as_str(), d.next_wake_ms), ("sp-e", Some(4_000)));
        let asks = Decide::default();
        let Ask::Read { argv, .. } = &asks.declares()[1] else {
            panic!("the edges are a declared read")
        };
        assert!(argv.contains(&Arg::carried("/epics", "none")), "{argv:?}"); // not a path: a JSON pointer into the carry
    }

    #[test_id(ts0kayb)]
    #[test]
    fn a_reading_that_is_not_json_is_unreadable_and_converts_nothing() {
        let broken = Facts {
            reads: BTreeMap::from([(EPICS.into(), "no json".into()), (EDGES.into(), "{}".into())]),
            ..Facts::default()
        };
        let d = turn(0, &carrying("sp-e", Keep::default()), Ok(&broken));
        assert!(d.effects.is_empty());
        assert_eq!(d.carry.keep.unreadable, Some((0, false)));
    }

    #[test_id(tt9bmqv)]
    #[test]
    fn a_read_unreadable_past_the_grace_is_handed_to_an_incident_once() {
        let carried = carrying("sp-e", Keep::default());
        let first = turn(0, &carried, Err("store unavailable"));
        assert!(turn(GRACE_MS - 1, &first.carry, Err("store unavailable")).effects.is_empty());
        let late = turn(GRACE_MS, &first.carry, Err("store unavailable"));
        assert_eq!(
            incidents(&late.effects),
            [(
                "reconciler:epic-edges".to_string(),
                "reconciler row epic-edges: its reading has gone unanswered past grace".to_string()
            )]
        );
        assert!(turn(GRACE_MS + 1, &late.carry, Err("store unavailable")).effects.is_empty());
    }

    #[test_id(t6500yd)]
    #[test]
    fn steps_that_do_not_close_the_gap_are_handed_to_an_incident_at_the_handoff_count() {
        let f = facts(&["sp-e"], &[("sp-c", "sp-e", "blocks")]);
        let (mut carried, mut now) = (carrying("sp-e", Keep::default()), 0);
        let (mut steps, mut raised) = (0, vec![]);
        for _ in 0..40 {
            let d = turn(now, &carried, Ok(&f));
            steps += calls(&d.effects).iter().filter(|c| c[0] == "content").count();
            raised.extend(incidents(&d.effects));
            (carried, now) = (d.carry, d.next_wake_ms.unwrap());
        }
        assert_eq!(steps, HANDOFF as usize);
        assert_eq!(
            raised,
            [(
                "reconciler:epic-edges".to_string(),
                "reconciler row epic-edges: its steps do not close the gap".to_string()
            )]
        );
    }

    #[test_id(tj69cg8)]
    #[test]
    fn a_converted_edge_closes_the_gap_and_the_next_turn_takes_no_step() {
        let f = facts(&["sp-e"], &[("sp-c", "sp-e", "blocks")]);
        let stepped = turn(0, &carrying("sp-e", Keep::default()), Ok(&f));
        let done = facts(&["sp-e"], &[("sp-c", "sp-e", "parent-child")]);
        let next = turn(BACKSTOP_MS, &stepped.carry, Ok(&done));
        assert!(next.effects.is_empty());
        assert_eq!(next.carry.keep, Keep::default());
    }

    #[test_id(t1t41sn)]
    #[test]
    fn an_incident_the_store_refused_is_raised_again() {
        let keep = Keep {
            handed_off_ms: Some(1),
            ..Keep::default()
        };
        let held = carrying("sp-e", keep);
        let refused = answered(0, &["incidents", "raise", "{}"], Outcome::Failed("no".into()), &held);
        assert_eq!(refused.carry.keep.handed_off_ms, None);
        let filed = answered(0, &["incidents", "raise", "{}"], Outcome::Succeeded(String::new()), &held);
        assert_eq!(filed.carry, held);
    }

    #[test_id(tm0v3bq)]
    #[test]
    fn the_config_is_the_limits_every_row_reads_and_a_bad_one_is_refused_by_name() {
        assert_eq!(Decide::configure(&values(&[])), Ok(limits()));
        let why = Decide::configure(&values(&[(hysteresis::HANDOFF_KEY, "0")])).unwrap_err();
        assert!(why.contains(hysteresis::HANDOFF_KEY), "{why}");
    }
}
