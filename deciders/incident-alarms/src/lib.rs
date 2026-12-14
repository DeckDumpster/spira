//! What `incident.alarms` decides: from the store's section snapshot, a declared read, and the
//! attempt record's reading, which the observe answers, the pages its page-on-raise conditions
//! ask, and the Alarms section to publish; and when the section is next due. The pages and the
//! attempt record are requests a program answers; the publish is a store call the scheduler runs.

use decider::{
    Arg, Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Root, Row, Values,
    Watch,
};
use incident_pure::alarms_pass as ap;
use incident_pure::page;
use serde::{Deserialize, Serialize};

pub const NAME: &str = "incident.alarms";

pub const OBSERVE: &str = "incident.alarms.observe";
pub const PAGE: &str = "incident.alarms.page";
pub const ATTEMPT: &str = "incident.alarms.attempt";
pub const PUBLISH: &str = decider::STORE_CALL;

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_INCIDENT_ALARMS_SECS";

/// The declared read: the store's `section snapshot`, sections with their freshness.
pub const SECTIONS: &str = "sections";

pub const OBSERVE_DEADLINE_MS: u64 = 5_000;
pub const STORE_DEADLINE_MS: u64 = 15_000;
pub const SHORT_DEADLINE_MS: u64 = 5_000;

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
    /// The last Alarms status asked to publish, without its clock fields.
    pub status: String,
    /// The observes and publishes that failed in a row.
    pub failures: u32,
}

pub use ap::Send;

/// What the decider is built with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// The least time between two woken runs.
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

/// What a turn answers before it becomes a [`Decision`]: the carry and the effects, or why the
/// input is refused (which changes nothing).
type Turn = Result<(Carry, Vec<Effect>), String>;

/// The raised conditions through `page::decide` against the carried rows, and the Alarms section, a request when its status changed and a quiet write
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
                },
                STORE_DEADLINE_MS,
            )));
        }
    }
    next.pages = rows.iter().map(PageRow::of).collect();
    let prev = ap::previous(seen);
    let (status, unchanged) = ap::status_of(prev, reading, now);
    if !unchanged {
        let rev = prev
            .and_then(|s| s.metadata.resource_version.clone())
            .unwrap_or_else(|| "0".into());
        let argv = ap::publish_argv(&ap::section_body(&status, now), &rev);
        let publish = Request::store_call(
            &format!("{NAME}:publish:{rev}"),
            &argv.iter().map(String::as_str).collect::<Vec<_>>(),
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

/// The observe's reading with the declared sections: the turn, and the second after the Alarms
/// section reaches its target latency. A snapshot that cannot be read or a reading that does not
/// decode changes nothing.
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
        return (Ok((carry.clone(), vec![])), None);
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

/// What an answer asks: the observe's reading decides; anything else answered changes nothing.
fn answered(
    input: &Input<'_, Carry, Config>,
    asked: &Asked,
    outcome: &Outcome,
) -> (Turn, Option<u64>) {
    let carry = input.carried;
    match (asked.name.as_str(), outcome) {
        (OBSERVE, Outcome::Succeeded(body)) => read(input, body),
        (OBSERVE, _) => (Ok((carry.clone(), vec![])), None),
        (_, Outcome::Shadowed) => (Ok((carry.clone(), vec![])), None),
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
    const ROWS: &'static [Row] = &[
        Row::Field("pages"),
        Row::Field("status"),
        Row::Field("failures"),
    ];
    const WATCHES: &'static [Watch] = &[Watch::File(Root::Run, "tsd/alarm-attempt.jsonl")];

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
            Ok((mut carry, effects)) => {
                let mut next_wake_ms = next_wake_ms;
                if let Event::Answered { asked, outcome } = input.event {
                    if outcome.failed() && (asked.name == OBSERVE || asked.name == PUBLISH) {
                        carry.failures = carry.failures.saturating_add(1);
                        next_wake_ms = decider::retry_at_ms(carry.failures, input.now_ms);
                    } else if matches!(outcome, Outcome::Succeeded(_)) && effects.is_empty() {
                        carry.failures = 0;
                    }
                }
                Decision {
                    effects,
                    carry,
                    next_wake_ms,
                }
            }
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
