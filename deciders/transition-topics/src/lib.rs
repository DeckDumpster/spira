//! TRANSITION TOPICS: a recorded transition whose retained `bead/<id>/state` value is not its
//! message is published again by the store's own publisher, one transition a step. The records
//! arrive as store reads, the retained values from `source-reconciler`. The store stays the record;
//! the row writes nothing to it. Unlike the duty rows it is not held by a halt.

use std::collections::{BTreeMap, BTreeSet};

use decider::{
    Arg, Ask, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request, Row, Values,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::host_wire::read;
use crate::reconciler_wire::{self as wire, Said, StatesSeen};
use crate::row_hysteresis::{self as hysteresis, Keep, Limits, Reading, CALL_DEADLINE_MS};

pub const NAME: &str = "transition-topics";
/// The `spira-lc` verb that has the store's publisher say one record's state again.
pub const REPUBLISH_VERB: &str = "republish-state";
const LIVE: &str = "live";
const ENDED: &str = "ended";
/// What stands for no id in the read of ended records: an empty `--ids` would ask for every record.
const NO_ID: &str = "none";
/// A commit wakes the row as its own publish is still on the way: it is not lost until this old.
const IN_FLIGHT_SECS: i64 = 2;
/// How long a republished value has to be heard back before the step is judged.
const HEARD_WITHIN_MS: u64 = 5_000;
const LABEL: &str = "republish ";
const ROW: hysteresis::Row = hysteresis::Row {
    name: NAME,
    resource: NAME,
    verb: NAME,
    frees: false,
};

/// Carried between turns: the gap's history, when the values awaited were asked for, the records
/// followed (live, and ended ones still owed their message), the last one stepped on, and the ended
/// ids the next turn reads.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub keep: Keep,
    pub asked_ms: u64,
    pub followed: BTreeSet<String>,
    pub stepped: String,
    pub ended: String,
}

impl Default for Carry {
    fn default() -> Self {
        Carry {
            keep: Keep::default(),
            asked_ms: 0,
            followed: BTreeSet::new(),
            stepped: String::new(),
            ended: NO_ID.to_string(),
        }
    }
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![
                Ask::read(LIVE, ["list", "--live"].map(Arg::text).to_vec()),
                Ask::read(
                    ENDED,
                    vec![
                        Arg::text("list"),
                        Arg::text("--ids"),
                        Arg::carried("/ended", NO_ID), // not a path: a JSON pointer into the carry
                    ],
                ),
            ],
        }
    }
}

/// One record as the store lists it.
struct Record {
    id: String,
    state: String,
    since: Option<i64>,
    version: Option<String>,
}

pub(crate) fn terminal(state: &str) -> bool {
    matches!(state, "LANDED" | "SUPERSEDED" | "DROPPED" | "DONE")
}

fn scalar(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn records(facts: &Facts, fact: &str) -> Result<Vec<Record>, String> {
    let rows: Vec<Value> =
        serde_json::from_str(facts.read(fact)?).map_err(|e| format!("{fact} unparsed: {e}"))?;
    Ok(rows
        .iter()
        .filter_map(|r| {
            Some(Record {
                id: scalar(&r["bead_id"]).filter(|id| !id.is_empty())?,
                state: scalar(&r["state"]).unwrap_or_default(),
                since: scalar(&r["since"]).and_then(|s| s.trim().parse().ok()),
                version: scalar(&r["version"]).filter(|v| !v.is_empty()),
            })
        })
        .collect())
}

/// Whether `held` is not the message of the transition `record` is at. A value newer than the
/// record means the views are behind the topic, not that the topic is behind.
fn stale(record: &Said, held: Option<&Said>) -> bool {
    let Some(held) = held else { return true };
    match (record.at, held.at) {
        (Some(at), Some(said)) if said > at => false,
        (Some(at), Some(said)) => said < at || held.state != record.state,
        _ => held.state != record.state,
    }
}

/// What a reading came to: the stale records, the records to follow, and the ended ids to read.
struct Looked {
    stale: BTreeSet<String>,
    followed: BTreeSet<String>,
    ended: String,
}

/// Every record a retained value is owed for: each live one, and each ended one that was followed
/// here, or whose topic holds a state it can still leave (a dropped bead can be corrected to
/// done). Any other ended record is not looked for: that set is the whole of history.
fn compare(
    facts: &Facts,
    held: &BTreeMap<String, Said>,
    followed: &BTreeSet<String>,
    now_secs: i64,
) -> Result<Looked, String> {
    let live = records(facts, LIVE)?;
    let known: BTreeSet<&str> = live.iter().map(|r| r.id.as_str()).collect();
    let movable = |state: &str| !terminal(state) || state == "DROPPED";
    let owed: BTreeSet<&String> = held
        .iter()
        .filter(|(_, said)| movable(&said.state))
        .map(|(id, _)| id)
        .chain(followed)
        .collect();
    let ended: Vec<Record> = records(facts, ENDED)?
        .into_iter()
        .filter(|r| owed.contains(&r.id) && !known.contains(r.id.as_str()))
        .collect();
    let youngest = now_secs - IN_FLIGHT_SECS;
    let (mut out_stale, mut follow) = (BTreeSet::new(), BTreeSet::new());
    for r in live.iter().chain(&ended) {
        let record = Said {
            state: r.state.clone(),
            at: r.since,
        };
        let is_stale = stale(&record, held.get(&r.id));
        if !terminal(&r.state) || is_stale {
            follow.insert(r.id.clone());
        }
        // Filing moves nothing and publishes nothing, so a record at its first version owes no message.
        let filed_only = r.version.as_deref() == Some("0") && !held.contains_key(&r.id);
        if !filed_only && r.since.is_none_or(|since| since <= youngest) && is_stale {
            out_stale.insert(r.id.clone());
        }
    }
    let next: BTreeSet<&String> = held
        .iter()
        .filter(|(_, said)| movable(&said.state))
        .map(|(id, _)| id)
        .chain(&follow)
        .collect();
    let ended = match next.into_iter().cloned().collect::<Vec<_>>().join(",") {
        none if none.is_empty() => NO_ID.to_string(),
        ids => ids,
    };
    Ok(Looked {
        stale: out_stale,
        ended,
        followed: follow,
    })
}

/// The stale record after the last one stepped on, in turn, so one that will not publish does not
/// hold back the rest.
fn next_of<'a>(stale: &'a BTreeSet<String>, after: &str) -> Option<&'a String> {
    stale
        .range::<str, _>((std::ops::Bound::Excluded(after), std::ops::Bound::Unbounded))
        .next()
        .or_else(|| stale.first())
}

/// The turn the retained values' answer takes: the reading, its judgement, and a step on it.
fn answered(input: &Input<'_, Carry, Limits>, carry: &mut Carry, outcome: &Outcome) -> Vec<Effect> {
    let limits = input.config;
    let now = carry.asked_ms;
    let held = match outcome {
        Outcome::Succeeded(body) => serde_json::from_str::<StatesSeen>(body).ok(),
        _ => None,
    };
    let looked = held.and_then(|h| {
        let facts = input.facts.ok()?;
        compare(facts, &h.states, &carry.followed, (now / 1000) as i64).ok()
    });
    let Some(looked) = looked else {
        return carry.keep.look(now, Reading::Unknown, &ROW, limits).effects;
    };
    (carry.followed, carry.ended) = (looked.followed, looked.ended);
    let gap = looked.stale.len() as f64;
    let stale: Vec<&String> = looked.stale.iter().collect();
    carry.keep.what = format!("transitions not heard for {}", hysteresis::named(&stale));
    if gap > 0.0 {
        if let Some(awaiting) = carry.keep.awaiting.as_mut().filter(|a| now >= a.by_ms) {
            // The step is judged by whether its own record was heard, not by the gap's size.
            let heard = awaiting
                .step
                .strip_prefix(LABEL)
                .is_some_and(|id| !looked.stale.contains(id));
            awaiting.expected_gap = if heard { f64::MAX } else { -1.0 };
        }
    }
    let l = carry.keep.look(now, Reading::Gap(gap), &ROW, limits);
    let mut effects = l.effects;
    if let (Some(gap), Some(id)) = (l.step_on, next_of(&looked.stale, &carry.stepped)) {
        let label = format!("{LABEL}{id}");
        let row = hysteresis::Row {
            verb: &label,
            ..ROW
        };
        carry.keep.stepped(now, gap, &row, limits);
        if let Some(a) = carry.keep.awaiting.as_mut() {
            a.by_ms = now + HEARD_WITHIN_MS;
        }
        carry.stepped.clone_from(id);
        effects.push(Effect::Request(Request::store_call(
            &format!("{NAME}:{now}:0"),
            &[REPUBLISH_VERB, id],
            CALL_DEADLINE_MS,
        )));
    }
    effects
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
        let mut carry = input.carried.clone();
        let mut effects = vec![];
        let mut next_wake_ms = None;
        match input.event {
            Event::Woke => {
                effects.push(read(wire::STATES_READ, &()));
                carry.asked_ms = input.now_ms;
                next_wake_ms = carry.keep.next_wake_ms(input.now_ms, input.config);
            }
            Event::Answered { asked, outcome } if asked.name == wire::STATES_READ => {
                effects = answered(input, &mut carry, outcome);
                next_wake_ms = carry.keep.next_wake_ms(input.now_ms, input.config);
            }
            Event::Answered { asked, outcome } => {
                if hysteresis::is_raise(&asked.input) && !matches!(outcome, Outcome::Succeeded(_)) {
                    carry.keep.handoff_refused();
                }
            }
            Event::Heard { .. } => {}
        }
        Decision {
            effects,
            carry,
            next_wake_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use decider::Asked;
    use serde_json::json;

    use super::*;
    use crate::row_hysteresis::fixture::{calls, incidents, limits, values, BACKSTOP_MS, HANDOFF};

    /// Epoch seconds the tests run at.
    const NOW_S: u64 = 1_000_000;

    fn facts(live: Value, ended: Value) -> Facts {
        Facts {
            reads: [
                (LIVE.to_string(), live.to_string()),
                (ENDED.to_string(), ended.to_string()),
            ]
            .into(),
            ..Facts::default()
        }
    }

    fn row(id: &str, state: &str, since: u64) -> Value {
        json!({"bead_id": id, "state": state, "since": since, "version": "3"})
    }

    fn states(held: &[(&str, &str, u64)]) -> Event {
        let seen = StatesSeen {
            states: held
                .iter()
                .map(|(id, state, at)| {
                    (
                        id.to_string(),
                        Said {
                            state: state.to_string(),
                            at: Some(*at as i64),
                        },
                    )
                })
                .collect(),
        };
        Event::Answered {
            asked: Asked {
                name: wire::STATES_READ.into(),
                input: String::new(),
            },
            outcome: Outcome::Succeeded(serde_json::to_string(&seen).unwrap()),
        }
    }

    fn at(
        carried: &Carry,
        now_ms: u64,
        event: &Event,
        facts: Result<&Facts, &str>,
    ) -> Decision<Carry> {
        Decide::default().decide(&Input {
            event,
            now_ms,
            facts,
            delivered: &[],
            carried,
            config: &limits(),
        })
    }

    /// A wake at `now_ms` and the source's answer `event` over `f`.
    fn looked(carried: &Carry, now_ms: u64, event: &Event, f: &Facts) -> Decision<Carry> {
        let woke = at(carried, now_ms, &Event::Woke, Ok(f));
        at(&woke.carry, now_ms + 1, event, Ok(f))
    }

    fn republished(d: &Decision<Carry>) -> Vec<String> {
        calls(&d.effects)
            .into_iter()
            .filter(|a| a[0] == REPUBLISH_VERB)
            .map(|a| a[1].clone())
            .collect()
    }

    #[test_id(ttha7lu)]
    #[test]
    fn a_wake_asks_the_source_for_the_retained_values() {
        let d = at(
            &Carry::default(),
            7_000,
            &Event::Woke,
            Ok(&Facts::default()),
        );
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, wire::STATES_READ);
        assert_eq!(d.next_wake_ms, None);
    }

    #[test_id(tyx1rl4)]
    #[test]
    fn a_transition_whose_retained_value_is_another_state_is_republished() {
        let f = facts(json!([row("sp-a", "WORKING", NOW_S - 60)]), json!([]));
        let d = looked(
            &Carry::default(),
            NOW_S * 1000,
            &states(&[("sp-a", "READY", NOW_S - 120)]),
            &f,
        );
        assert_eq!(republished(&d), ["sp-a"]);
        let awaiting = d.carry.keep.awaiting.as_ref().unwrap();
        assert_eq!(awaiting.step, "republish sp-a");
        assert_eq!(awaiting.by_ms, NOW_S * 1000 + HEARD_WITHIN_MS);
    }

    #[test_id(tme44ws)]
    #[test]
    fn a_transition_with_no_retained_value_is_republished_and_one_just_committed_is_not_yet() {
        let f = facts(
            json!([
                row("sp-a", "WORKING", NOW_S - 60),
                row("sp-b", "WORKING", NOW_S)
            ]),
            json!([]),
        );
        let d = looked(&Carry::default(), NOW_S * 1000, &states(&[]), &f);
        assert_eq!(republished(&d), ["sp-a"]);
        assert_eq!(d.carry.keep.measurements.last().unwrap().1, 1.0);
    }

    #[test_id(t4cyz4d)]
    #[test]
    fn nothing_is_republished_while_every_value_is_its_records_message() {
        let f = facts(json!([row("sp-a", "WORKING", NOW_S - 60)]), json!([]));
        let d = looked(
            &Carry::default(),
            NOW_S * 1000,
            &states(&[("sp-a", "WORKING", NOW_S - 60)]),
            &f,
        );
        assert!(d.effects.is_empty(), "{:?}", d.effects);
        assert_eq!(d.carry.keep, Keep::default());
        assert_eq!(d.carry.followed, ["sp-a".to_string()].into());
        assert_eq!(d.carry.ended, "sp-a");
    }

    #[test_id(tdd127y)]
    #[test]
    fn a_value_newer_than_its_record_is_not_stale() {
        let f = facts(json!([row("sp-a", "WORKING", NOW_S - 60)]), json!([]));
        let d = looked(
            &Carry::default(),
            NOW_S * 1000,
            &states(&[("sp-a", "READY", NOW_S - 10)]),
            &f,
        );
        assert!(republished(&d).is_empty());
    }

    #[test_id(tggcqxc)]
    #[test]
    fn an_ended_record_still_followed_is_owed_its_message() {
        let carried = Carry {
            followed: ["sp-a".to_string()].into(),
            ..Carry::default()
        };
        let f = facts(json!([]), json!([row("sp-a", "LANDED", NOW_S - 60)]));
        let d = looked(
            &carried,
            NOW_S * 1000,
            &states(&[("sp-a", "SUBMITTED", NOW_S - 600)]),
            &f,
        );
        assert_eq!(republished(&d), ["sp-a"]);
    }

    #[test_id(tjkakcy)]
    #[test]
    fn steps_take_the_stale_records_in_turn() {
        let carried = Carry {
            stepped: "sp-a".into(),
            ..Carry::default()
        };
        let f = facts(
            json!([
                row("sp-a", "WORKING", NOW_S - 60),
                row("sp-b", "WORKING", NOW_S - 60)
            ]),
            json!([]),
        );
        let d = looked(&carried, NOW_S * 1000, &states(&[]), &f);
        assert_eq!(republished(&d), ["sp-b"]);
    }

    #[test_id(tb1e3xt)]
    #[test]
    fn a_republish_heard_back_is_effective_though_another_record_went_stale() {
        let f = facts(json!([row("sp-a", "WORKING", NOW_S - 60)]), json!([]));
        let first = looked(&Carry::default(), NOW_S * 1000, &states(&[]), &f);
        let later = facts(
            json!([
                row("sp-a", "WORKING", NOW_S - 60),
                row("sp-b", "WORKING", NOW_S - 60),
                row("sp-c", "WORKING", NOW_S - 60)
            ]),
            json!([]),
        );
        let heard = states(&[("sp-a", "WORKING", NOW_S - 60)]);
        let d = looked(&first.carry, NOW_S * 1000 + HEARD_WITHIN_MS, &heard, &later);
        let judged = d.carry.keep.steps[0].judged.as_ref().unwrap();
        assert!(judged.effective);
        assert_eq!(d.carry.keep.ineffectual, 0);
    }

    #[test_id(tsl8kn3)]
    #[test]
    fn republishes_never_heard_back_are_handed_on_at_the_handoff_count() {
        let f = facts(json!([row("sp-a", "WORKING", NOW_S - 60)]), json!([]));
        let (mut carried, mut now, mut sent, mut raised) =
            (Carry::default(), NOW_S * 1000, 0, vec![]);
        for _ in 0..40 {
            let d = looked(&carried, now, &states(&[]), &f);
            sent += republished(&d).len();
            raised.extend(incidents(&d.effects));
            carried = d.carry;
            now += BACKSTOP_MS;
        }
        assert_eq!(sent, HANDOFF as usize);
        assert_eq!(
            raised,
            [(
                "reconciler:transition-topics".to_string(),
                "reconciler row transition-topics: transitions not heard for sp-a".to_string()
            )]
        );
    }

    #[test_id(t0iz7ei)]
    #[test]
    fn a_source_reported_down_or_a_store_unread_is_unknown_and_republishes_nothing() {
        let f = facts(json!([row("sp-a", "WORKING", NOW_S - 60)]), json!([]));
        let down = Event::Answered {
            asked: Asked {
                name: wire::STATES_READ.into(),
                input: String::new(),
            },
            outcome: Outcome::Failed("source-reconciler exited".into()),
        };
        let d = looked(&Carry::default(), NOW_S * 1000, &down, &f);
        assert!(d.effects.is_empty(), "{:?}", d.effects);
        assert_eq!(d.carry.keep, Keep::default());
        let woke = at(
            &Carry::default(),
            NOW_S * 1000,
            &Event::Woke,
            Err("store down"),
        );
        let d = at(&woke.carry, NOW_S * 1000, &states(&[]), Err("store down"));
        assert!(d.effects.is_empty(), "{:?}", d.effects);
    }

    #[test_id(tieib4k)]
    #[test]
    fn the_ended_read_takes_its_ids_from_the_carry() {
        let d = Decide::default();
        let Ask::Read { argv, .. } = &d.declares()[1] else {
            panic!()
        };
        assert_eq!(argv[2], Arg::carried("/ended", NO_ID)); // not a path: a JSON pointer into the carry
        assert_eq!(Carry::default().ended, NO_ID);
    }

    #[test_id(tizy79r)]
    #[test]
    fn a_turn_that_follows_nothing_reads_no_ended_record_next() {
        let f = facts(json!([]), json!([]));
        let d = looked(&Carry::default(), NOW_S * 1000, &states(&[]), &f);
        assert_eq!(d.carry.ended, NO_ID);
    }

    #[test_id(tftv45t)]
    #[test]
    fn the_config_is_the_limits_every_row_reads() {
        assert_eq!(Decide::configure(&values(&[])), Ok(limits()));
    }
}
