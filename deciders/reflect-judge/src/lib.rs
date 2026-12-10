//! REFLECT JUDGE: a plan with nothing claimable and nothing working, whose open beads are not
//! parked, is judged by a model leg, at most once in `SPIRA_INFERENCE_EVERY`.

use decider::{Arg, Ask, Decider, Decision, Effect, Event, Input, Request, Values};
use serde::{Deserialize, Serialize};

use crate::sentinel_pure::{
    parse_beads, plan_inprog, plan_labels, plan_open, plan_ready, View, REFLECT_IDS,
};
use crate::sentinel_rows::parse_rows;
use crate::sentinel_wire::EVERY_MS;

pub const NAME: &str = "reflect-judge";
const ROWS: &str = "rows";
const BEADS: &str = "beads";
const CLAIMABLE: &str = "claimable";
pub const REFLECT: &str = "sentinel-pass.reflect";
const DEADLINE_MS: u64 = 10_000;

/// What is carried: when the last judgement was asked for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub inference_last_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub scope: String,
    pub no_loop: String,
    pub skip_reclaim: bool,
    /// The cooldown between two judgements.
    pub every_ms: u64,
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

/// The stuck plan beads when the plan is starved and nothing is parked among them; `None` when the
/// plan is not stuck.
fn stuck(config: &Config, now_s: i64, rows: &str, beads: &str, claimable: &str) -> Result<Option<Vec<String>>, String> {
    let rows = parse_rows(rows)?;
    let beads = parse_beads(beads)?;
    let plan = plan_labels(&config.scope);
    let ready = plan_ready(claimable, &plan, &config.no_loop)?;
    if config.skip_reclaim {
        return Ok(None);
    }
    let view = View::new(&beads, &rows);
    let open: Vec<String> = plan_open(&view, &plan)
        .into_iter()
        .filter(|id| {
            !rows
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
            no_loop: values.get("SPIRA_NO_LOOP_LABEL")?.to_string(),
            skip_reclaim: values.get("SPIRA_SKIP_RECLAIM")?.trim() == "1",
            every_ms: values.positive::<u64>("SPIRA_INFERENCE_EVERY")? * 1000,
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
        let cooled = carry
            .inference_last_ms
            .is_none_or(|last| now_ms.saturating_sub(last) >= config.every_ms);
        if let Some(Ok(Some(ids))) = &read {
            if cooled {
                carry.inference_last_ms = Some(now_ms);
                effects.push(Effect::Request(Request {
                    name: REFLECT.into(),
                    key: format!("reflect:{}", now_ms / 1000),
                    input: serde_json::to_string(&Write {
                        ids: &ids[..ids.len().min(REFLECT_IDS)],
                    })
                    .unwrap_or_default(),
                    deadline_ms: DEADLINE_MS,
                }));
            }
        }
        let cooling_until = carry
            .inference_last_ms
            .map(|last| last + config.every_ms)
            .filter(|at| *at > now_ms);
        let next_wake_ms = match (&read, cooling_until) {
            (Some(Err(_)), _) => Some(now_ms + EVERY_MS),
            (_, until) => until,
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
    const EVERY_MS_: u64 = 3_600_000;

    fn config() -> Config {
        Config {
            scope: "spira".into(),
            no_loop: "skip-plan".into(),
            skip_reclaim: false,
            every_ms: EVERY_MS_,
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
        assert_eq!(d.carry.inference_last_ms, Some(NOW_MS));
    }

    #[test_id(t01jo5u)]
    #[test]
    fn no_second_judgement_inside_the_cooldown_and_one_after_it() {
        let first = turn(NOW_MS, &Carry::default());
        let inside = turn(NOW_MS + EVERY_MS_ - 1, &first.carry);
        assert!(judged(&inside).is_empty());
        assert_eq!(inside.carry, first.carry);
        let after = turn(NOW_MS + EVERY_MS_, &first.carry);
        assert_eq!(judged(&after).len(), 1);
        assert_eq!(after.carry.inference_last_ms, Some(NOW_MS + EVERY_MS_));
    }

    #[test_id(tga0dk0)]
    #[test]
    fn the_next_wake_after_a_judgement_is_one_cooldown_later() {
        let d = turn(NOW_MS, &Carry::default());
        assert_eq!(d.next_wake_ms, Some(NOW_MS + EVERY_MS_));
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
    fn a_read_that_could_not_be_made_judges_nothing_leaves_the_cooldown_and_looks_again_one_cadence_on() {
        let carried = Carry { inference_last_ms: Some(NOW_MS - 1_000) };
        for claimable in ["not json", r#"{"content_error":"down","beads":[]}"#] {
            let d = turn_with(&config(), NOW_MS + EVERY_MS_, ROWS_READY, BEADS_OPEN, claimable, &carried);
            assert!(judged(&d).is_empty());
            assert_eq!(d.carry, carried);
            assert_eq!(d.next_wake_ms, Some(NOW_MS + EVERY_MS_ + EVERY_MS));
        }
        let down = Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_MS,
            facts: Err("store down"),
            delivered: &[],
            carried: &Carry::default(),
            config: &config(),
        });
        assert_eq!((down.effects.len(), down.next_wake_ms), (0, Some(NOW_MS + EVERY_MS)));
    }
}
