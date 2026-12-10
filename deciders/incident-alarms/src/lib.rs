//! What `incident.alarms` decides: from the store's section snapshot, a declared read, and the
//! attempt record's reading, which the observe answers, the pages its page-on-raise conditions
//! ask, the floor's one standing ask, and the Alarms section to publish; and when the section is
//! next due. Sending, recording and publishing are requests answered by the row's runners.

use std::collections::BTreeMap;

use decider::{Arg, Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Values};
use incident_pure::alarms_pass as ap;
use incident_pure::page;
use serde::{Deserialize, Serialize};

pub const NAME: &str = "incident.alarms";
pub const STREAM: &str = "task.incident.alarms";
pub const TICK: &str = "incident.alarms.tick";
pub const STATE: &str = "incident.alarms.state";

pub const OBSERVE: &str = "incident.alarms.observe";
pub const PAGE: &str = "incident.alarms.page";
pub const FLOOR_ASK: &str = "incident.alarms.floor_ask";
pub const ATTEMPT: &str = "incident.alarms.attempt";
pub const PUBLISH: &str = "incident.alarms.publish";
pub const EFFECTS: &[&str] = &[OBSERVE, PAGE, FLOOR_ASK, ATTEMPT, PUBLISH];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_INCIDENT_ALARMS_SECS";
pub const KEYS: &[&str] = &[CADENCE_KEY, "SPIRA_RUN", "SPIRA_MAIL"];

/// The declared read: the store's `section snapshot`, sections with their freshness.
pub const SECTIONS: &str = "sections";

pub const OBSERVE_DEADLINE_MS: u64 = 5_000;
pub const STORE_DEADLINE_MS: u64 = 15_000;
pub const SHORT_DEADLINE_MS: u64 = 5_000;

/// The floor rows run a machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Floor {
    #[default]
    None,
    /// The ask is in flight.
    Asking,
    Asked,
    Cleared,
}

/// A second floor ask for an asked binding is refused, naming `asked`.
pub const FLOORS: &[(Floor, &str, Floor)] = &[
    (Floor::None, "below_floor", Floor::Asking),
    (Floor::Asking, "asked", Floor::Asked),
    (Floor::Asked, "cleared", Floor::Cleared),
    (Floor::Cleared, "below_floor", Floor::Asking),
];

/// One page row, `page::Row` carried: what was paged, under which identity, and when.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PageRow {
    pub section: String,
    pub condition: String,
    pub identity: String,
    pub sent: i64,
}

impl PageRow {
    fn of(r: &page::Row) -> PageRow {
        PageRow {
            section: r.section.clone(),
            condition: r.condition.clone(),
            identity: r.identity.clone(),
            sent: r.sent,
        }
    }

    fn row(&self) -> page::Row {
        page::Row {
            section: self.section.clone(),
            condition: self.condition.clone(),
            identity: self.identity.clone(),
            sent: self.sent,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub pages: Vec<PageRow>,
    /// The floor's standing ask, by binding condition.
    pub floors: BTreeMap<String, Floor>,
    /// The ask each binding was filed as.
    pub floor_asks: BTreeMap<String, String>,
    /// The last Alarms status asked to publish, without its clock fields.
    pub status: String,
}

/// What a page or floor ask sends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Send {
    /// The attempt reference: `page:<section>:<conditions>` or `floor:<binding>`.
    pub reference: String,
    pub kind: String,
    pub message: ap::Message,
    pub binding: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Publish {
    pub body: serde_json::Value,
    pub rev: String,
}

/// What the decider is built with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// How long a failed observe or publish waits to be asked again.
    pub cadence_ms: u64,
}

fn request(name: &str, key: String, input: &impl Serialize, deadline_ms: u64) -> Request {
    Request {
        name: name.into(),
        key,
        input: serde_json::to_string(input).unwrap_or_default(),
        deadline_ms,
    }
}

fn floor_request(send: &Send) -> Effect {
    let binding = send.binding.clone().unwrap_or_default();
    Effect::Request(request(
        FLOOR_ASK,
        format!("{NAME}:floor:{binding}"),
        send,
        STORE_DEADLINE_MS,
    ))
}

/// The status without its clock field (each condition's transition time), so one standing
/// status is asked for once.
fn status_key(status: &serde_json::Value) -> String {
    let mut s = status.clone();
    if let Some(cs) = s
        .get_mut("conditions")
        .and_then(serde_json::Value::as_array_mut)
    {
        for c in cs.iter_mut().filter_map(serde_json::Value::as_object_mut) {
            c.remove("lastTransitionTime");
        }
    }
    s.to_string()
}

fn floor_name(f: Floor) -> &'static str {
    match f {
        Floor::None => "none",
        Floor::Asking => "asking",
        Floor::Asked => "asked",
        Floor::Cleared => "cleared",
    }
}

/// What a turn answers before it becomes a [`Decision`]: the carry and the effects, or why the
/// input is refused (which changes nothing).
type Turn = Result<(Carry, Vec<Effect>), String>;

/// The raised conditions through `page::decide` against the carried rows; the floor's one
/// standing ask; and the Alarms section, a request when its status changed and a quiet write
/// while one status stands.
fn observed(
    carry: &Carry,
    seen: &[ap::Seen],
    reading: &ap::AttemptReading,
    now_ms: u64,
) -> (Carry, Vec<Effect>) {
    let now = now_ms / 1000;
    let mut next = carry.clone();
    let mut effects = vec![];
    let mut rows: Vec<page::Row> = carry.pages.iter().map(PageRow::row).collect();
    for c in &ap::raised(seen, now) {
        if page::decide(&rows, c) == page::Verdict::Send {
            rows = page::sent(&rows, c, now as i64);
            effects.push(Effect::Request(request(
                PAGE,
                format!("{NAME}:page:{}", c.reference()),
                &Send {
                    reference: c.reference(),
                    kind: ap::PAGE.into(),
                    message: ap::message_of(c),
                    binding: None,
                },
                STORE_DEADLINE_MS,
            )));
        }
    }
    next.pages = rows.iter().map(PageRow::of).collect();
    match ap::floor_ask(seen) {
        None => {
            next.floors.clear();
            next.floor_asks.clear();
        }
        Some((binding, _)) if carry.floors.contains_key(&binding) => {}
        Some((binding, message)) => {
            next.floors = BTreeMap::from([(binding.clone(), Floor::Asking)]);
            next.floor_asks.clear();
            effects.push(floor_request(&Send {
                reference: format!("floor:{binding}"),
                kind: ap::FLOOR.into(),
                message,
                binding: Some(binding),
            }));
        }
    }
    let prev = ap::previous(seen);
    let (status, unchanged) = ap::status_of(prev, reading, now);
    if !unchanged {
        let rev = prev
            .and_then(|s| s.metadata.resource_version.clone())
            .unwrap_or_else(|| "0".into());
        let publish = request(
            PUBLISH,
            format!("{NAME}:publish:{rev}"),
            &Publish {
                body: ap::section_body(&status, now),
                rev,
            },
            SHORT_DEADLINE_MS,
        );
        let key = status_key(&status);
        if key != carry.status {
            next.status = key;
            effects.push(Effect::Request(publish));
        } else {
            effects.push(Effect::Quiet(publish));
        }
    }
    (next, effects)
}

/// A floor ask answered: the one in flight is asked, with the ask the store filed it as. A
/// failed ask names no binding, so the one in flight is asked, unanswered. An answer for a
/// floor not in flight is refused.
fn floor_answered(carry: &Carry, ok: bool, body: &str) -> Turn {
    let (binding, ask) = body.split_once('\t').unwrap_or((body, ""));
    let binding = binding.trim();
    match carry.floors.get(binding).copied() {
        Some(Floor::Asking) => {
            let mut next = carry.clone();
            next.floors.insert(binding.to_string(), Floor::Asked);
            next.floor_asks.insert(
                binding.to_string(),
                if ok { ask.to_string() } else { String::new() },
            );
            Ok((next, vec![]))
        }
        Some(f) if ok => Err(format!(
            "{NAME}: the floor for {binding} is {}; it is asked once",
            floor_name(f)
        )),
        _ if !ok => {
            let mut next = carry.clone();
            for f in next.floors.values_mut().filter(|f| **f == Floor::Asking) {
                *f = Floor::Asked;
            }
            Ok((next, vec![]))
        }
        _ => Err(format!("{NAME}: no floor ask for {binding} is in flight")),
    }
}

/// A floor ask lost at a restart is asked again, because the store refuses a second ask of one
/// binding; anything else lost changes nothing.
fn lost(carry: &Carry, asked: &Asked) -> Turn {
    if asked.name != FLOOR_ASK {
        return Ok((carry.clone(), vec![]));
    }
    let send: Send = serde_json::from_str(&asked.input)
        .map_err(|e| format!("{NAME}: a lost floor ask's input does not decode: {e}"))?;
    Ok((carry.clone(), vec![floor_request(&send)]))
}

/// The observe's reading with the declared sections: the turn, and the second after the Alarms
/// section reaches its target latency. A snapshot that cannot be read is looked at again a
/// cadence later; a reading that does not decode changes nothing.
fn read(input: &Input<'_, Carry, Config>, body: &str) -> (Turn, Option<u64>) {
    let (carry, now_ms) = (input.carried, input.now_ms);
    let snapshot = input
        .facts
        .map_err(str::to_string)
        .and_then(|f| f.read(SECTIONS).map(str::to_string))
        .and_then(|text| {
            serde_json::from_str::<serde_json::Value>(text.trim())
                .map_err(|e| format!("section snapshot answered non-JSON: {e}"))
        });
    let Ok(snapshot) = snapshot else {
        return (
            Ok((carry.clone(), vec![])),
            Some(now_ms + input.config.cadence_ms),
        );
    };
    let Ok(reading) = serde_json::from_str::<ap::AttemptReading>(body) else {
        return (Ok((carry.clone(), vec![])), None);
    };
    let seen = ap::seen(&snapshot);
    let due = ap::republish_at(&seen, now_ms / 1000).saturating_add(1) * 1000;
    (
        Ok(observed(carry, &seen, &reading, now_ms)),
        Some(due).filter(|at| *at > now_ms),
    )
}

/// What an answer asks: the observe's reading decides; a floor ask's answer moves the floor; a
/// publish that failed is asked again a cadence later, since nothing else would before the
/// section's deadline; anything else answered changes nothing.
fn answered(
    input: &Input<'_, Carry, Config>,
    asked: &Asked,
    outcome: &Outcome,
) -> (Turn, Option<u64>) {
    let (carry, now_ms) = (input.carried, input.now_ms);
    let again = Some(now_ms + input.config.cadence_ms);
    match (asked.name.as_str(), outcome) {
        (OBSERVE, Outcome::Succeeded(body)) => read(input, body),
        (OBSERVE, _) => (Ok((carry.clone(), vec![])), again),
        (_, Outcome::Shadowed) => (Ok((carry.clone(), vec![])), None),
        (
            _,
            Outcome::TimedOut {
                lost_at_restart: true,
            },
        ) => (lost(carry, asked), None),
        (FLOOR_ASK, Outcome::Succeeded(body)) => (floor_answered(carry, true, body), None),
        (FLOOR_ASK, Outcome::Failed(body)) => (floor_answered(carry, false, body), None),
        (FLOOR_ASK, Outcome::TimedOut { .. }) => (floor_answered(carry, false, ""), None),
        (PUBLISH, Outcome::Failed(_) | Outcome::TimedOut { .. }) => {
            (Ok((carry.clone(), vec![])), again)
        }
        (PAGE | PUBLISH | ATTEMPT, _) => (Ok((carry.clone(), vec![])), None),
        (other, _) => (
            Err(format!("{NAME}: no answer of {other} is expected")),
            None,
        ),
    }
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![Ask::read(
                SECTIONS,
                vec![Arg::text("section"), Arg::text("snapshot")],
            )],
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    fn min_gap_ms(config: &Config) -> u64 {
        config.cadence_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            cadence_ms: values.positive::<u64>(CADENCE_KEY)? * 1000,
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        let (turn, next_wake_ms) = match input.event {
            Event::Woke => (
                Ok((
                    carry.clone(),
                    vec![Effect::Probe(Request {
                        name: OBSERVE.into(),
                        key: OBSERVE.into(),
                        input: String::new(),
                        deadline_ms: OBSERVE_DEADLINE_MS,
                    })],
                )),
                None,
            ),
            Event::Answered { asked, outcome } => answered(input, asked, outcome),
            Event::Heard { tag, .. } => (Err(format!("{NAME}: {tag} is not heard")), None),
        };
        match turn {
            Ok((carry, effects)) => Decision {
                effects,
                carry,
                next_wake_ms,
            },
            Err(_) => Decision {
                effects: vec![],
                carry: carry.clone(),
                next_wake_ms: None,
            },
        }
    }
}

#[cfg(test)]
mod tests;
