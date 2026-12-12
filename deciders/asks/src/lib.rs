//! MOOT ASK: an open ask the store already settles, because an item on its `work-bead:` label is
//! over. Closes nothing: whoever reads the line runs its `resolve`, which closes an ask with or
//! without an ask row, quoting what decided it. A condition per (ask, fact) is held on
//! `watch/asks/<ask id>-<hash of the fact>` from the pass that first reads the fact until the ask is
//! no longer open. The open asks and the states of their items arrive as store reads.

use std::collections::{BTreeMap, BTreeSet};

use conditions::{fnv1a, resend, Change, Standing, Watching};
use decider::{
    Arg, Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Row, Values, PUBLISH,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::design_asks;

pub const NAME: &str = "asks";
pub const ASKS: &str = "asks";
pub const STATES: &str = "states";
const INTERVAL_SECS: &str = "SPIRA_RUNTIME_SWEEP_SECS";
const LABEL_KEY: &str = "SPIRA_ASK_LABEL";
const LINE_CHARS: usize = 170;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub interval_ms: u64,
    pub ask_label: String,
}

/// Carried between turns: what is held on the broker, the ask label and the `work-bead:` ids the
/// store reads name, which only a turn can hand those reads.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub watch: Watching,
    pub label: String,
    pub ids: String,
}

fn moot_line(id: &str, fact: &str) -> String {
    // The command precedes the fact so that the cut can only shorten the fact.
    format!("MOOT ASK {id}: resolve {id} \"<what decided it>\" — {fact}")
        .chars()
        .take(LINE_CHARS)
        .collect()
}

/// The work beads an ask names on its own `work-bead:<id>` labels; why they cannot be read when
/// the row's `labels` is not a list.
fn work_beads(row: &Value) -> Result<Vec<String>, String> {
    let labels = match &row["labels"] {
        Value::Null => return Ok(vec![]),
        Value::Array(labels) => labels,
        other => {
            return Err(format!(
                "ask {}: labels is not a list: {other}",
                row["id"].as_str().unwrap_or_default()
            ))
        }
    };
    let mut named: Vec<String> = labels
        .iter()
        .filter_map(|l| l.as_str()?.strip_prefix("work-bead:"))
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect();
    named.dedup();
    Ok(named)
}

/// No outgoing transition, for any actor: the whole state is one of these.
fn terminal(state: &str) -> bool {
    matches!(state, "LANDED" | "SUPERSEDED" | "DROPPED" | "DONE")
}

fn states(printed: &str) -> Result<BTreeMap<String, String>, String> {
    let rows: Vec<Value> =
        serde_json::from_str(printed).map_err(|e| format!("{STATES} unparsed: {e}"))?;
    Ok(rows
        .iter()
        .filter_map(|r| Some((r["bead_id"].as_str()?.to_string(), r["state"].as_str()?.to_string())))
        .collect())
}

/// (ask id, fact) for each open ask the store already settles.
fn moot_facts(
    rows: &[Value],
    states: &BTreeMap<String, String>,
) -> Result<Vec<(String, String)>, String> {
    let mut facts = vec![];
    for row in rows {
        let Some(ask) = row["id"].as_str() else {
            continue;
        };
        for item in work_beads(row)? {
            if let Some(state) = states.get(&item).filter(|s| terminal(s)) {
                facts.push((ask.to_string(), format!("its item {item} is {state}")));
            }
        }
    }
    Ok(facts)
}

/// Held by an earlier release on a design's approval, which settles no ask.
fn retired(id: &str) -> bool {
    id.split_once(' ')
        .is_some_and(|(_, fact)| fact.starts_with("its design "))
}

/// What the topics hold after this pass, each condition's id being "<ask id> <fact>". One is
/// held while its ask is open, read again or not: a fact unread for one pass would otherwise end
/// it and then say it twice.
fn standing(watch: &Watching, open: &BTreeSet<String>, moot: &[(String, String)]) -> Vec<Standing> {
    let is_open = |id: &str| {
        id.split_once(' ')
            .is_some_and(|(ask, _)| open.contains(ask))
    };
    let mut held: Vec<Standing> = watch
        .held
        .iter()
        .filter(|h| conditions::counted(h).is_none() && is_open(&h.id) && !retired(&h.id))
        .cloned()
        .collect();
    for (ask, fact) in moot {
        let id = format!("{ask} {fact}");
        if is_open(&id) && !held.iter().any(|h| h.id == id) {
            held.push(Standing {
                subject: format!("{ask}-{:016x}", fnv1a(fact)),
                line: moot_line(ask, fact),
                id,
            });
        }
    }
    held
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![
                Ask::read(
                    ASKS,
                    vec![
                        Arg::text("plan"),
                        Arg::text("items"),
                        Arg::text("--label"),
                        Arg::carried("/label", ""), // not a path: a JSON pointer into the carry
                        Arg::text("--status"),
                        Arg::text("open"),
                        Arg::text("--full"),
                    ],
                ),
                Ask::read(
                    STATES,
                    vec![
                        Arg::text("list"),
                        Arg::text("--bare"),
                        Arg::text("--ids"),
                        Arg::carried("/ids", ""), // not a path: a JSON pointer into the carry
                    ],
                ),
            ],
        }
    }
}

fn unchanged(input: &Input<'_, Carry, Config>) -> Decision<Carry> {
    Decision {
        effects: vec![],
        carry: input.carried.clone(),
        next_wake_ms: None,
    }
}

impl Decide {
    fn woke(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        if input.carried.label != input.config.ask_label {
            return Decision {
                effects: vec![],
                carry: Carry {
                    label: input.config.ask_label.clone(),
                    ..input.carried.clone()
                },
                next_wake_ms: Some(input.now_ms),
            };
        }
        let carry = input.carried;
        let read: Result<_, String> = (|| {
            let facts = input.facts.map_err(str::to_string)?;
            let rows = design_asks::open_asks(facts.read(ASKS)?)?;
            Ok((rows, states(facts.read(STATES)?)?))
        })();
        let Ok((rows, states)) = read else {
            return unchanged(input);
        };
        let Ok(named) = rows
            .iter()
            .map(work_beads)
            .collect::<Result<Vec<_>, _>>()
            .map(|beads| beads.into_iter().flatten().collect::<BTreeSet<String>>())
        else {
            return unchanged(input);
        };
        let open: BTreeSet<String> = rows
            .iter()
            .filter_map(|r| r["id"].as_str().map(str::to_string))
            .collect();
        let Ok(moot) = moot_facts(&rows, &states) else {
            return unchanged(input);
        };
        let mut next = carry.clone();
        next.ids = named.iter().cloned().collect::<Vec<_>>().join(",");
        let change = next
            .watch
            .pass(NAME, standing(&carry.watch, &open, &moot), input.now_ms);
        Decision {
            effects: change.map(Effect::Publish).into_iter().collect(),
            next_wake_ms: (next.ids != carry.ids).then_some(input.now_ms),
            carry: next,
        }
    }

    fn lost_publish(&self, asked: &Asked, carry: &Carry) -> Option<Change> {
        let lost: Change = serde_json::from_str(&asked.input).ok()?;
        resend(&lost, &carry.watch.published)
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;
    const ROWS: &'static [Row] = &[Row::Field("watch"), Row::Field("label"), Row::Field("ids")];

    fn min_gap_ms(config: &Config) -> u64 {
        config.interval_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            interval_ms: values.positive::<u64>(INTERVAL_SECS)? * 1000,
            ask_label: values.get(LABEL_KEY)?.to_string(),
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        match input.event {
            Event::Woke => self.woke(input),
            Event::Answered {
                asked,
                outcome:
                    Outcome::TimedOut {
                        lost_at_restart: true,
                    },
            } if asked.name == PUBLISH => Decision {
                effects: self
                    .lost_publish(asked, input.carried)
                    .map(Effect::Publish)
                    .into_iter()
                    .collect(),
                carry: input.carried.clone(),
                next_wake_ms: None,
            },
            _ => unchanged(input),
        }
    }
}

#[cfg(test)]
mod tests;
