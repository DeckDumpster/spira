//! RECOMPUTE BLOCKED: a plan with no claimable bead, none working and work still open has stale
//! blocked flags. One request for each change of the plan's `(ready, working, open)`.

use decider::{Arg, Ask, Decider, Decision, Effect, Event, Input, Request, Values};
use serde::{Deserialize, Serialize};

use crate::sentinel_pure::{
    next_deferral_end_ms, plan_inprog, plan_labels, plan_open, plan_ready, parse_beads, View,
};
use crate::sentinel_rows::parse_rows;
use crate::sentinel_wire::EVERY_MS;

pub const NAME: &str = "recompute-blocked";
const ROWS: &str = "rows";
const BEADS: &str = "beads";
const CLAIMABLE: &str = "claimable";
pub const RECOMPUTE: &str = "sentinel-pass.recompute_blocked";
const DEADLINE_MS: u64 = 30_000;

/// What is carried: the counts of the last recompute, none once the plan is not starved.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub recomputed: Option<(usize, usize, usize)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub scope: String,
    pub skip_reclaim: bool,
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

/// The plan's `(ready, working, open)` when it is starved, `None` when it is not.
fn starved(
    config: &Config,
    now_s: i64,
    rows: &str,
    beads: &str,
    claimable: &str,
) -> Result<Option<(usize, usize, usize)>, String> {
    let rows = parse_rows(rows)?;
    let beads = parse_beads(beads)?;
    let plan = plan_labels(&config.scope);
    let ready = plan_ready(claimable, &plan, now_s)?;
    if config.skip_reclaim {
        return Ok(None);
    }
    let view = View::new(&beads, &rows);
    let (inprog, open) = (plan_inprog(&view, &plan), plan_open(&view, &plan).len());
    Ok((ready == 0 && inprog == 0 && open > 0).then_some((ready, inprog, open)))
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
        let mut effects = vec![];
        let mut carry = input.carried.clone();
        let read = match (input.event, input.facts) {
            (Event::Woke, Ok(facts)) => (|| {
                starved(
                    input.config,
                    (input.now_ms / 1000) as i64,
                    facts.read(ROWS)?,
                    facts.read(BEADS)?,
                    facts.read(CLAIMABLE)?,
                )
            })()
            .ok(),
            _ => None,
        };
        let next_wake_ms = match (input.event, input.facts) {
            (Event::Woke, Ok(facts)) => facts.read(CLAIMABLE).ok().and_then(|view| {
                let plan = plan_labels(&input.config.scope);
                next_deferral_end_ms(view, &plan, (input.now_ms / 1000) as i64)
            }),
            _ => None,
        };
        if let Some(inputs) = read {
            if inputs.is_some() && inputs != input.carried.recomputed {
                effects.push(Effect::Request(Request {
                    name: RECOMPUTE.into(),
                    key: format!("recompute:{}", input.now_ms / 1000),
                    input: String::new(),
                    deadline_ms: DEADLINE_MS,
                }));
            }
            carry.recomputed = inputs;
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
    use super::*;
    use decider::Facts;

    const NOW_MS: u64 = 1_000_000;

    fn config() -> Config {
        Config {
            scope: "spira".into(),
            skip_reclaim: false,
        }
    }

    const BEADS_OPEN: &str = r#"[{"id":"sp-a","labels":["spira","plan"]},{"id":"sp-b","labels":["spira","plan"]}]"#;
    const ROWS_READY: &str = r#"[{"bead_id":"sp-a","state":"READY"},{"bead_id":"sp-b","state":"READY"}]"#;
    const NOTHING_CLAIMABLE: &str = r#"{"content_error":null,"beads":[]}"#;

    fn turn(config: &Config, rows: &str, beads: &str, claimable: &str, carried: &Carry) -> Decision<Carry> {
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
            now_ms: NOW_MS,
            facts: Ok(&facts),
            delivered: &[],
            carried,
            config,
        })
    }

    fn asked(d: &Decision<Carry>) -> usize {
        d.effects
            .iter()
            .filter(|e| matches!(e, Effect::Request(r) if r.name == RECOMPUTE))
            .count()
    }

    #[test_id(t3osj1f)]
    #[test]
    fn a_starved_plan_is_asked_to_recompute_and_the_counts_are_carried() {
        let d = turn(&config(), ROWS_READY, BEADS_OPEN, NOTHING_CLAIMABLE, &Carry::default());
        assert_eq!(asked(&d), 1, "{:?}", d.effects);
        assert_eq!(d.carry.recomputed, Some((0, 0, 2)));
    }

    #[test_id(txzqo8z)]
    #[test]
    fn the_same_counts_are_not_asked_for_again_and_a_changed_count_is() {
        let first = turn(&config(), ROWS_READY, BEADS_OPEN, NOTHING_CLAIMABLE, &Carry::default());
        let again = turn(&config(), ROWS_READY, BEADS_OPEN, NOTHING_CLAIMABLE, &first.carry);
        assert_eq!(asked(&again), 0);
        assert_eq!(again.carry, first.carry);
        let one_less = turn(
            &config(),
            r#"[{"bead_id":"sp-a","state":"READY"}]"#,
            BEADS_OPEN,
            NOTHING_CLAIMABLE,
            &first.carry,
        );
        assert_eq!(asked(&one_less), 1);
        assert_eq!(one_less.carry.recomputed, Some((0, 0, 1)));
    }

    #[test_id(t4pg9gx)]
    #[test]
    fn a_plan_that_heals_forgets_its_counts_so_a_plan_that_starves_again_is_asked_for_again() {
        let first = turn(&config(), ROWS_READY, BEADS_OPEN, NOTHING_CLAIMABLE, &Carry::default());
        let ready = r#"{"content_error":null,"beads":[{"bead_id":"sp-a","verdict":"claimable","content":{"labels":["spira","plan"]}}]}"#;
        let healed = turn(&config(), ROWS_READY, BEADS_OPEN, ready, &first.carry);
        assert_eq!((asked(&healed), healed.carry.recomputed), (0, None));
        let starved_again = turn(&config(), ROWS_READY, BEADS_OPEN, NOTHING_CLAIMABLE, &healed.carry);
        assert_eq!(asked(&starved_again), 1);
    }

    #[test_id(tyc5teh)]
    #[test]
    fn a_plan_with_a_bead_being_worked_or_nothing_open_or_the_reaper_off_asks_for_nothing() {
        let working = r#"[{"bead_id":"sp-a","state":"WORKING"},{"bead_id":"sp-b","state":"READY"}]"#;
        let d = turn(&config(), working, BEADS_OPEN, NOTHING_CLAIMABLE, &Carry::default());
        assert_eq!(asked(&d), 0);
        let landed = r#"[{"bead_id":"sp-a","state":"LANDED"}]"#;
        assert_eq!(asked(&turn(&config(), landed, BEADS_OPEN, NOTHING_CLAIMABLE, &Carry::default())), 0);
        let off = Config { skip_reclaim: true, ..config() };
        assert_eq!(asked(&turn(&off, ROWS_READY, BEADS_OPEN, NOTHING_CLAIMABLE, &Carry::default())), 0);
    }

    #[test_id(ttuo3zi)]
    #[test]
    fn a_read_that_could_not_be_made_decides_nothing_and_leaves_what_is_carried() {
        let carried = Carry { recomputed: Some((0, 0, 2)) };
        for rows in ["not json", ROWS_READY] {
            let claimable = if rows == "not json" { NOTHING_CLAIMABLE } else { r#"{"content_error":"down","beads":[]}"# };
            let d = turn(&config(), rows, BEADS_OPEN, claimable, &carried);
            assert_eq!((asked(&d), &d.carry), (0, &carried), "{rows}");
        }
        let down = Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_MS,
            facts: Err("store down"),
            delivered: &[],
            carried: &carried,
            config: &config(),
        });
        assert_eq!((down.effects.len(), down.carry), (0, carried));
    }
}
