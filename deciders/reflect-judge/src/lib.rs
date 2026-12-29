//! REFLECT JUDGE: a plan with nothing claimable and nothing working, whose open beads are not
//! parked, is judged by a model leg once per distinct stuck set.

use std::collections::{BTreeMap, BTreeSet};

use decider::{Arg, Ask, Decider, Decision, Effect, Event, Facts, Input, Request, Values};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::sentinel_pure::{
    next_deferral_end_ms, parse_beads, plan_inprog, plan_labels, plan_open, plan_ready, View,
    REFLECT_IDS,
};
use crate::sentinel_rows::parse_rows;
use crate::sentinel_wire::EVERY_MS;

pub const NAME: &str = "reflect-judge";
const ROWS: &str = "rows";
const BEADS: &str = "beads";
const CLAIMABLE: &str = "claimable";
pub const REFLECT: &str = "sentinel-pass.reflect";
const DEADLINE_MS: u64 = 10_000;

/// What is carried: the stuck set last judged, sorted; `None` while the plan is not starved.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub judged: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub scope: String,
    pub skip_reclaim: bool,
}

/// What the reflect leg's runner is handed.
#[derive(Serialize)]
struct Write<'a> {
    ids: &'a [String],
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        let text = |words: &[&str]| words.iter().map(|w| Arg::text(w)).collect::<Vec<_>>();
        Decide {
            asks: vec![
                Ask::read(ROWS, text(&["list", "--live"])),
                Ask::read(
                    BEADS,
                    text(&["content", "list", "--limit", "0", "--brief", "--json"]),
                ),
                Ask::read(CLAIMABLE, text(&["claimable"])),
            ],
        }
    }
}

/// When the clock alone next changes what [`stuck`] reads: a deferral or a parked row's review.
fn clock_change_ms(config: &Config, now_s: i64, facts: &Facts) -> Option<u64> {
    let plan = plan_labels(&config.scope);
    let deferred = facts
        .read(CLAIMABLE)
        .ok()
        .and_then(|view| next_deferral_end_ms(view, &plan, now_s));
    let parked = facts
        .read(ROWS)
        .and_then(parse_rows)
        .ok()?
        .iter()
        .filter_map(|r| r.parked_until(now_s))
        .filter_map(|due| u64::try_from(due.saturating_mul(1000)).ok())
        .min();
    deferred.into_iter().chain(parked).min()
}

fn ends_stopped<'a>(beads: &BTreeMap<&'a str, &'a Value>, mut id: &'a str) -> bool {
    let mut seen = BTreeSet::new();
    // A blocker cycle reaches no stop.
    while seen.insert(id) {
        let Some(bead) = beads.get(id) else { break };
        match (bead["verdict"].as_str(), bead["blocker"].as_str()) {
            (Some("stopped"), _) => return true,
            (Some("blocked" | "carried"), Some(blocker)) => id = blocker,
            _ => break,
        }
    }
    false
}

/// The beads the claim view calls `stopped`, and those `blocked` or `carried` through a chain ending at one.
fn held_by_a_stop(claimable: &str) -> Result<BTreeSet<String>, String> {
    let view: Value = serde_json::from_str(claimable.trim())
        .map_err(|e| format!("claimable: not JSON: {e}"))?;
    let beads: BTreeMap<&str, &Value> = view["beads"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| Some((b["bead_id"].as_str()?, b)))
        .collect();
    Ok(beads
        .keys()
        .filter(|id| ends_stopped(&beads, id))
        .map(|id| id.to_string())
        .collect())
}

/// The stuck plan beads when the plan is starved, less those parked or held by a stop; `None` when
/// the plan is not stuck.
fn stuck(config: &Config, now_s: i64, rows: &str, beads: &str, claimable: &str) -> Result<Option<Vec<String>>, String> {
    let rows = parse_rows(rows)?;
    let beads = parse_beads(beads)?;
    let plan = plan_labels(&config.scope);
    let ready = plan_ready(claimable, &plan, now_s)?;
    if config.skip_reclaim {
        return Ok(None);
    }
    let view = View::new(&beads, &rows);
    let stopped = held_by_a_stop(claimable)?;
    let open: Vec<String> = plan_open(&view, &plan)
        .into_iter()
        .filter(|id| {
            !stopped.contains(id)
                && !rows
                    .iter()
                    .any(|r| r.bead_id == *id && r.parked_until(now_s).is_some())
        })
        .collect();
    Ok((ready == 0 && plan_inprog(&view, &plan) == 0 && !open.is_empty()).then_some(open))
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    fn min_gap_ms(_: &Config) -> u64 {
        EVERY_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            scope: values.get("SPIRA_SCOPE_LABEL")?.to_string(),
            skip_reclaim: values.get("SPIRA_SKIP_RECLAIM")?.trim() == "1",
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let (config, now_ms) = (input.config, input.now_ms);
        let mut carry = input.carried.clone();
        let mut effects = vec![];
        let read = match (input.event, input.facts) {
            (Event::Woke, Ok(facts)) => Some((|| {
                stuck(
                    config,
                    (now_ms / 1000) as i64,
                    facts.read(ROWS)?,
                    facts.read(BEADS)?,
                    facts.read(CLAIMABLE)?,
                )
            })()),
            (Event::Woke, Err(why)) => Some(Err(why.to_string())),
            _ => None,
        };
        match &read {
            Some(Ok(Some(ids))) => {
                let shown = &ids[..ids.len().min(REFLECT_IDS)];
                let mut set = shown.to_vec();
                set.sort();
                if carry.judged.as_ref() != Some(&set) {
                    carry.judged = Some(set);
                    effects.push(Effect::Request(Request {
                        name: REFLECT.into(),
                        key: format!("reflect:{}", now_ms / 1000),
                        input: serde_json::to_string(&Write { ids: shown }).unwrap_or_default(),
                        deadline_ms: DEADLINE_MS,
                    }));
                }
            }
            Some(Ok(None)) => carry.judged = None,
            _ => {}
        }
        let next_wake_ms = match (input.event, input.facts) {
            (Event::Woke, Ok(facts)) => clock_change_ms(config, (now_ms / 1000) as i64, facts),
            _ => None,
        };
        Decision {
            effects,
            carry,
            next_wake_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use decider::Facts;

    const NOW_MS: u64 = 10_000_000;
    const HOUR_MS: u64 = 3_600_001;

    fn config() -> Config {
        Config {
            scope: "spira".into(),
            skip_reclaim: false,
        }
    }

    const BEADS_OPEN: &str = r#"[{"id":"sp-a","labels":["spira","plan"]},{"id":"sp-b","labels":["spira","plan"]}]"#;
    const ROWS_READY: &str = r#"[{"bead_id":"sp-a","state":"READY"},{"bead_id":"sp-b","state":"READY"}]"#;
    const NOTHING_CLAIMABLE: &str = r#"{"content_error":null,"beads":[]}"#;

    fn turn_with(config: &Config, now_ms: u64, rows: &str, beads: &str, claimable: &str, carried: &Carry) -> Decision<Carry> {
        let facts = Facts {
            reads: [
                (ROWS.to_string(), rows.to_string()),
                (BEADS.to_string(), beads.to_string()),
                (CLAIMABLE.to_string(), claimable.to_string()),
            ]
            .into(),
            ..Facts::default()
        };
        Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms,
            facts: Ok(&facts),
            delivered: &[],
            carried,
            config,
        })
    }

    fn turn(now_ms: u64, carried: &Carry) -> Decision<Carry> {
        turn_with(&config(), now_ms, ROWS_READY, BEADS_OPEN, NOTHING_CLAIMABLE, carried)
    }

    fn judged(d: &Decision<Carry>) -> Vec<(String, serde_json::Value)> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == REFLECT => {
                    Some((r.key.clone(), serde_json::from_str(&r.input).unwrap()))
                }
                _ => None,
            })
            .collect()
    }

    #[test_id(t5wavx7)]
    #[test]
    fn a_stuck_plan_is_judged_with_its_open_bead_ids_and_the_time_is_carried() {
        let d = turn(NOW_MS, &Carry::default());
        let got = judged(&d);
        assert_eq!(got.len(), 1, "{:?}", d.effects);
        assert_eq!(got[0].0, "reflect:10000");
        assert_eq!(got[0].1, serde_json::json!({"ids":["sp-a","sp-b"]}));
        assert_eq!(d.carry.judged, Some(vec!["sp-a".to_string(), "sp-b".to_string()]));
    }

    #[test_id(tpnmqk2)]
    #[test]
    fn a_standing_stall_is_judged_once_and_a_changed_stuck_set_is_judged_again() {
        let first = turn(NOW_MS, &Carry::default());
        let later = turn(NOW_MS + HOUR_MS, &first.carry);
        assert!(judged(&later).is_empty());
        assert_eq!(later.carry, first.carry);
        let one_gone = r#"[{"id":"sp-a","labels":["spira","plan"]}]"#;
        let changed = turn_with(&config(), NOW_MS + HOUR_MS, ROWS_READY, one_gone, NOTHING_CLAIMABLE, &first.carry);
        assert_eq!(judged(&changed)[0].1, serde_json::json!({"ids":["sp-a"]}));
        let three = r#"[{"id":"sp-a","labels":["spira","plan"]},{"id":"sp-b","labels":["spira","plan"]},{"id":"sp-c","labels":["spira","plan"]}]"#;
        let rows_three = r#"[{"bead_id":"sp-a","state":"READY"},{"bead_id":"sp-b","state":"READY"},{"bead_id":"sp-c","state":"READY"}]"#;
        let grown = turn_with(&config(), NOW_MS + HOUR_MS, rows_three, three, NOTHING_CLAIMABLE, &first.carry);
        assert_eq!(judged(&grown).len(), 1);
    }

    #[test_id(t3hjz8o)]
    #[test]
    fn a_plan_that_recovers_and_starves_again_over_the_same_set_is_judged_again() {
        let first = turn(NOW_MS, &Carry::default());
        let ready = r#"{"content_error":null,"beads":[{"bead_id":"sp-a","verdict":"claimable","content":{"labels":["spira","plan"]}}]}"#;
        let recovered = turn_with(&config(), NOW_MS + 1_000, ROWS_READY, BEADS_OPEN, ready, &first.carry);
        assert!(judged(&recovered).is_empty());
        let again = turn(NOW_MS + 2_000, &recovered.carry);
        assert_eq!(judged(&again).len(), 1);
    }

    #[test_id(tasqvva)]
    #[test]
    fn no_wake_is_armed_for_a_judgement() {
        let d = turn(NOW_MS, &Carry::default());
        assert_eq!(d.next_wake_ms, None);
        assert_eq!(turn(NOW_MS + HOUR_MS, &d.carry).next_wake_ms, None);
    }

    #[test_id(tchulyu)]
    #[test]
    fn a_plan_with_a_claimable_bead_or_one_being_worked_or_nothing_open_is_not_judged() {
        let ready = r#"{"content_error":null,"beads":[{"bead_id":"sp-a","verdict":"claimable","content":{"labels":["spira","plan"]}}]}"#;
        let working = r#"[{"bead_id":"sp-a","state":"WORKING"},{"bead_id":"sp-b","state":"READY"}]"#;
        let landed = r#"[{"bead_id":"sp-a","state":"LANDED"}]"#;
        for (rows, claimable) in [(ROWS_READY, ready), (working, NOTHING_CLAIMABLE), (landed, NOTHING_CLAIMABLE)] {
            let d = turn_with(&config(), NOW_MS, rows, BEADS_OPEN, claimable, &Carry::default());
            assert!(judged(&d).is_empty(), "{rows}");
            assert_eq!(d.carry, Carry::default());
        }
        let off = Config { skip_reclaim: true, ..config() };
        assert!(judged(&turn_with(&off, NOW_MS, ROWS_READY, BEADS_OPEN, NOTHING_CLAIMABLE, &Carry::default())).is_empty());
    }

    #[test_id(t976lo7)]
    #[test]
    fn a_bead_deliberately_parked_is_not_shown_and_a_plan_parked_whole_is_not_judged() {
        let parked = r#"[{"bead_id":"sp-a","state":"READY","holds":["manual"],"reason":"review-by:2999-01-01 later"},
                         {"bead_id":"sp-b","state":"READY"}]"#;
        let d = turn_with(&config(), NOW_MS, parked, BEADS_OPEN, NOTHING_CLAIMABLE, &Carry::default());
        assert_eq!(judged(&d)[0].1, serde_json::json!({"ids":["sp-b"]}));
        let all = r#"[{"bead_id":"sp-a","state":"READY","holds":["manual"],"reason":"review-by:2999-01-01 later"}]"#;
        assert!(judged(&turn_with(&config(), NOW_MS, all, BEADS_OPEN, NOTHING_CLAIMABLE, &Carry::default())).is_empty());
    }

    #[test_id(tjh3jhb)]
    #[test]
    fn a_bead_stopped_or_blocked_on_a_stop_is_not_shown_and_a_plan_held_whole_by_one_is_not_judged() {
        let view = |a: &str, b: &str| {
            format!(
                r#"{{"content_error":null,"beads":[{{"bead_id":"sp-a",{a}}},{{"bead_id":"sp-b",{b}}},
                    {{"bead_id":"sp-x","verdict":"blocked","blocker":"sp-y"}},
                    {{"bead_id":"sp-y","verdict":"stopped","blocker":null}}]}}"#
            )
        };
        let shown = |claimable: &str| {
            let d = turn_with(&config(), NOW_MS, ROWS_READY, BEADS_OPEN, claimable, &Carry::default());
            judged(&d).pop().map(|(_, input)| input["ids"].clone())
        };
        let stopped = r#""verdict":"stopped""#;
        let on_a_chain = r#""verdict":"blocked","blocker":"sp-x""#;
        assert_eq!(shown(&view(stopped, on_a_chain)), None);
        assert_eq!(shown(&view(stopped, r#""verdict":"held""#)), Some(serde_json::json!(["sp-b"])));
        let carried = r#""verdict":"carried","blocker":"sp-y""#;
        assert_eq!(shown(&view(stopped, carried)), None);
        for elsewhere in ["sp-unlisted", "sp-b"] {
            let blocked = format!(r#""verdict":"blocked","blocker":"{elsewhere}""#);
            assert_eq!(shown(&view(stopped, &blocked)), Some(serde_json::json!(["sp-b"])), "{elsewhere}");
        }
    }

    #[test_id(ttngjut)]
    #[test]
    fn no_more_than_the_first_twenty_five_stuck_beads_are_shown() {
        let ids: Vec<String> = (0..30).map(|n| format!("sp-{n:02}")).collect();
        let beads = serde_json::to_string(
            &ids.iter().map(|i| serde_json::json!({"id": i, "labels": ["spira", "plan"]})).collect::<Vec<_>>(),
        )
        .unwrap();
        let rows = serde_json::to_string(
            &ids.iter().map(|i| serde_json::json!({"bead_id": i, "state": "READY"})).collect::<Vec<_>>(),
        )
        .unwrap();
        let d = turn_with(&config(), NOW_MS, &rows, &beads, NOTHING_CLAIMABLE, &Carry::default());
        assert_eq!(judged(&d)[0].1["ids"].as_array().unwrap().len(), 25);
    }

    #[test_id(toakg53)]
    #[test]
    fn a_read_that_could_not_be_made_judges_nothing_keeps_what_was_judged_and_looks_again_one_cadence_on() {
        let carried = Carry { judged: Some(vec!["sp-a".to_string()]) };
        for claimable in ["not json", r#"{"content_error":"down","beads":[]}"#] {
            let d = turn_with(&config(), NOW_MS + HOUR_MS, ROWS_READY, BEADS_OPEN, claimable, &carried);
            assert!(judged(&d).is_empty());
            assert_eq!(d.carry, carried);
            assert_eq!(d.next_wake_ms, None);
        }
        let down = Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_MS,
            facts: Err("store down"),
            delivered: &[],
            carried: &Carry::default(),
            config: &config(),
        });
        assert_eq!((down.effects.len(), down.next_wake_ms), (0, None));
    }
}
