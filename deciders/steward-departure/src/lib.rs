//! STEWARD DEPARTURE: a departure the steward recorded on an item from a trusted GitHub issue owes
//! the brief one Known departures entry. The observe (`steward-departure.observe`) says which are
//! still owed and on what inputs; each with new inputs gets one act (`steward-departure.act`, `steward
//! depart`). A failed act is one retained condition on `watch/steward-departure/<item>`. Nothing
//! here holds an item.

use std::collections::BTreeMap;

use conditions::{resend, Change, Standing, Watching};
use decider::{Ask, Decider, Decision, Effect, Event, Input, Outcome, Request, Values, PUBLISH};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "steward-departure";
pub const OBSERVE: &str = "steward-departure.observe";
pub const ACT: &str = "steward-departure.act";
/// The shortest gap between passes.
pub const CADENCE_MS: u64 = 60_000;

const OBSERVE_DEADLINE_MS: u64 = 120_000;
const ACT_DEADLINE_MS: u64 = 300_000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    /// The inputs each owed item was last tried on.
    pub tried: BTreeMap<String, String>,
    /// What the last failed act said of each item still owed.
    pub failed: BTreeMap<String, String>,
    /// Why each owed item's carrier was sent back.
    pub sent_back: BTreeMap<String, String>,
    pub watch: Watching,
}

/// A departure still owing its entry.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Owed {
    pub id: String,
    /// What a further try would differ in.
    pub inputs: String,
    /// Why the item carrying an earlier attempt came back.
    pub sent_back: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub owed: Vec<Owed>,
    /// Departed items that could not be read; what is retained of them stands.
    pub unreadable: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Action {
    pub id: String,
}

/// The condition each item holds: a failed act, else its carrier's return.
fn held(carry: &Carry) -> Vec<Standing> {
    let mut lines = carry.sent_back.clone();
    lines.extend(carry.failed.clone());
    lines
        .into_iter()
        .map(|(id, why)| Standing {
            line: format!(
                "Item {id} — its departure is not entered in the brief: {}",
                why.split_whitespace().collect::<Vec<_>>().join(" ")
            ),
            subject: id.clone(),
            id,
        })
        .collect()
}

fn published(
    carry: &Carry,
    mut next: Carry,
    mut effects: Vec<Effect>,
    now_ms: u64,
) -> Decision<Carry> {
    let change: Option<Change> = next.watch.pass(NAME, held(&next), now_ms);
    effects.extend(change.map(Effect::Publish));
    if next == *carry && effects.is_empty() {
        effects.push(Effect::CarryUnjournaled);
    }
    Decision {
        effects,
        carry: next,
        next_wake_ms: None,
    }
}

fn request(name: &str, key: String, input: String, deadline_ms: u64) -> Request {
    Request {
        name: name.to_string(),
        key,
        input,
        deadline_ms,
    }
}

fn looked(carry: &Carry, snap: &Snapshot, now_ms: u64) -> Decision<Carry> {
    let mut next = carry.clone();
    let kept = |id: &String| {
        snap.unreadable.contains(id) || snap.owed.iter().any(|o| &o.id == id)
    };
    next.tried.retain(|id, _| kept(id));
    next.failed.retain(|id, _| kept(id));
    next.sent_back.retain(|id, _| snap.unreadable.contains(id));
    let mut effects = Vec::new();
    for owed in &snap.owed {
        if let Some(why) = &owed.sent_back {
            next.sent_back.insert(owed.id.clone(), why.clone());
        }
        if next.tried.get(&owed.id) == Some(&owed.inputs) {
            continue;
        }
        next.tried.insert(owed.id.clone(), owed.inputs.clone());
        let action = Action {
            id: owed.id.clone(),
        };
        effects.push(Effect::Request(request(
            ACT,
            format!("{NAME}:{}:{}", owed.id, owed.inputs),
            serde_json::to_string(&action).unwrap_or_default(),
            ACT_DEADLINE_MS,
        )));
    }
    published(carry, next, effects, now_ms)
}

/// What an act said, against the item it was for.
fn acted(carry: &Carry, asked: &str, outcome: &Outcome, now_ms: u64) -> Decision<Carry> {
    let mut next = carry.clone();
    if let Ok(Action { id }) = serde_json::from_str(asked) {
        match outcome {
            Outcome::Succeeded(_) => {
                next.failed.remove(&id);
                next.sent_back.remove(&id);
            }
            Outcome::Failed(why) => {
                next.failed.insert(id, why.clone());
            }
            Outcome::TimedOut {
                lost_at_restart: false,
            } => {
                next.failed
                    .insert(id, "`steward depart` did not answer in time".into());
            }
            // Whether it ran is not known: the next observe asks again.
            Outcome::TimedOut { .. } | Outcome::Shadowed => {
                next.tried.remove(&id);
            }
        }
    }
    published(carry, next, vec![], now_ms)
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide { asks: vec![] }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const ROWS: &'static [decider::Row] = &[
        decider::Row::Map("tried"),
        decider::Row::Map("failed"),
        decider::Row::Map("sent_back"),
        decider::Row::Field("watch"),
    ];

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(_: &Values) -> Result<Config, String> {
        Ok(Config)
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        let quiet = || Decision {
            effects: vec![],
            carry: carry.clone(),
            next_wake_ms: None,
        };
        let Event::Answered { asked, outcome } = input.event else {
            return Decision {
                effects: vec![
                    Effect::Probe(request(
                        OBSERVE,
                        String::new(),
                        conditions::carried(NAME, &carry.watch.published),
                        OBSERVE_DEADLINE_MS,
                    )),
                    Effect::CarryUnjournaled,
                ],
                carry: carry.clone(),
                next_wake_ms: None,
            };
        };
        match (asked.name.as_str(), outcome) {
            (
                PUBLISH,
                Outcome::TimedOut {
                    lost_at_restart: true,
                },
            ) => Decision {
                effects: serde_json::from_str(&asked.input)
                    .ok()
                    .and_then(|lost| resend(&lost, &carry.watch.published))
                    .map(Effect::Publish)
                    .into_iter()
                    .collect(),
                carry: carry.clone(),
                next_wake_ms: None,
            },
            (OBSERVE, Outcome::Succeeded(body)) => serde_json::from_str::<Snapshot>(body)
                .map_or_else(|_| quiet(), |snap| looked(carry, &snap, input.now_ms)),
            (ACT, outcome) => acted(carry, &asked.input, outcome, input.now_ms),
            _ => quiet(),
        }
    }
}

#[cfg(test)]
mod tests;
