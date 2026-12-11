//! What `intake.filings` decides: from each host's outbox, as the observe read it, which filings
//! to file as a bead, which to append to an open one and which to acknowledge. Which carried beads
//! are open is the store's live list, a declared fact. The observe, each apply and each
//! acknowledgement are requests.

use std::collections::{BTreeMap, BTreeSet};

use conditions::{resend, Standing, Watching};
use decider::{Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Values};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "intake.filings";
pub const STREAM: &str = "task.intake.filings";
pub const TICK: &str = "intake.filings.tick";
pub const STATE: &str = "intake.filings.state";

pub const OBSERVE: &str = "intake.filings.observe";
pub const FILE: &str = "intake.filings.file";
pub const APPEND: &str = "intake.filings.append";
pub const ACK: &str = "intake.filings.ack";
pub const EFFECTS: &[&str] = &[OBSERVE, FILE, APPEND, ACK, decider::PUBLISH];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_INTAKE_FILINGS_SECS";
pub const KEYS: &[&str] = &[CADENCE_KEY, "SPIRA_FILINGS_HOSTS", "SPIRA_METRICS_ENDPOINT"];

/// The persona every filed bead is for.
pub const PERSONA: &str = "builder";

pub const DEADLINE_MS: u64 = 60_000;
pub const APPLY_DEADLINE_MS: u64 = 120_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Host {
    pub name: String,
    pub ssh: String,
    pub home: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filing {
    pub class: String,
    pub action: String,
    pub repo: String,
    pub title: String,
    pub body: String,
}

/// One outbox file: its name and its parse.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outboxed {
    pub name: String,
    pub filing: Result<Filing, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub hosts: Vec<Host>,
    pub outbox: BTreeMap<String, Result<Vec<Outboxed>, String>>,
}

/// What the observe is handed: the pinned config and the filings it need not read (applied).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObserveInput {
    pub config: BTreeMap<String, String>,
    pub skip: BTreeSet<String>,
}

/// `intake.filings.state`: the bead per `host/class`, the filings applied and not yet gone from
/// the outbox (`host/name`), the filings whose apply has not answered (`host/name` to the
/// `host/class` a file is making a bead for, empty for an append), the filings whose
/// acknowledgement was asked and has not failed, and the alarms already raised (`host` or
/// `host/name`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub beads: BTreeMap<String, String>,
    pub applied: BTreeSet<String>,
    pub inflight: BTreeMap<String, String>,
    pub acking: BTreeSet<String>,
    pub alarmed: BTreeSet<String>,
    pub watch: Watching,
}

/// What `intake.filings.file` and `intake.filings.append` are handed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Apply {
    pub host: Host,
    pub name: String,
    /// `host/class`: the carry key the filed bead is recorded under.
    pub key: String,
    pub filing: Filing,
    /// The bead an append goes to.
    pub bead: Option<String>,
    pub body: String,
}

/// What `intake.filings.file` answers, so the decision records the new bead under its key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filed {
    pub key: String,
    pub id: String,
}

/// What `intake.filings.ack` is handed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ack {
    pub host: Host,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub cadence_ms: u64,
    pub pinned: BTreeMap<String, String>,
}

pub fn new_bead_body(host: &Host, name: &str, f: &Filing) -> String {
    let build = if f.body.contains("## Build") {
        String::new()
    } else {
        "\n\n## Build\n\nAct on the findings listed above in this repo, then confirm the producing check reports none of them.".into()
    };
    format!(
        "{}{build}\n\nCollected from {}: {name}\n",
        f.body.trim_end(),
        host.name
    )
}

pub fn append_body(host: &Host, name: &str, f: &Filing) -> String {
    format!(
        "## Filing {name} from {}\n\n{}\n",
        host.name,
        f.body.trim_end()
    )
}

/// A filing newly alarmed, as `(host/name, line)`.
type Raised = Vec<(String, String)>;

fn alarm(carry: &mut Carry, raised: &mut Raised, at: &str, reason: &str) {
    if carry.alarmed.insert(at.to_string()) {
        raised.push((
            at.to_string(),
            format!("filings-collect: ALARM {at}: {reason}"),
        ));
    }
}

fn request(name: &str, key: String, input: String, deadline_ms: u64) -> Effect {
    Effect::Request(Request {
        name: name.into(),
        key,
        input,
        deadline_ms,
    })
}

/// Whether the store's live list holds `id`; a list that could not be fetched is no answer.
fn open(facts: Result<&decider::Facts, &str>, id: &str) -> Result<bool, String> {
    facts
        .map(|f| f.live.iter().any(|item| item.id == id))
        .map_err(str::to_string)
}

/// The decision over one snapshot: the next carry and the requests. Per host, in name order: a
/// filing already applied is only acknowledged, once; any other is parsed and applied, appended
/// to the carried bead for its host and class when that bead is open, filed as a new bead
/// otherwise. A requested apply is in flight until it answers; a filing stays applied until it
/// leaves the outbox, so it is never applied twice. A second filing of a class whose bead is
/// being filed waits, so one class never gets two beads. An unparsable filing, and one whose
/// bead's openness cannot be told, alarms once per `host/name`; an unreadable outbox is retried
/// at the next wake without an alarm.
pub fn judge(
    carry: &Carry,
    snap: &Snapshot,
    facts: Result<&decider::Facts, &str>,
) -> (Carry, Vec<Effect>, Raised) {
    let mut next = carry.clone();
    let mut effects = vec![];
    let mut raised = vec![];
    for h in &snap.hosts {
        let listed = match snap.outbox.get(&h.name) {
            Some(Ok(l)) => l,
            Some(Err(_)) | None => continue,
        };
        let prefix = format!("{}/", h.name);
        let present: BTreeSet<String> = listed
            .iter()
            .map(|o| format!("{prefix}{}", o.name))
            .collect();
        for held in [&mut next.applied, &mut next.alarmed, &mut next.acking] {
            held.retain(|k| !k.starts_with(&prefix) || present.contains(k));
        }
        let mut filing_now: BTreeSet<String> = next
            .inflight
            .iter()
            .filter(|(at, _)| at.starts_with(&prefix))
            .map(|(_, key)| key.clone())
            .collect();
        let mut sorted: Vec<&Outboxed> = listed.iter().collect();
        sorted.sort_by(|a, b| a.name.cmp(&b.name));
        for o in sorted {
            let at = format!("{prefix}{}", o.name);
            if next.applied.contains(&at) {
                if next.acking.insert(at.clone()) {
                    effects.push(request(
                        ACK,
                        at,
                        serde_json::to_string(&Ack {
                            host: h.clone(),
                            name: o.name.clone(),
                        })
                        .unwrap_or_default(),
                        DEADLINE_MS,
                    ));
                }
                continue;
            }
            if next.inflight.contains_key(&at) {
                continue;
            }
            let f = match &o.filing {
                Ok(f) => f,
                Err(e) => {
                    alarm(&mut next, &mut raised, &at, &format!("cannot parse the filing: {e}"));
                    continue;
                }
            };
            let key = format!("{}/{}", h.name, f.class);
            if filing_now.contains(&key) {
                continue;
            }
            let bead = next.beads.get(&key).cloned();
            let (name, body, bead) = match bead.as_deref().map(|id| open(facts, id)) {
                Some(Ok(true)) => (APPEND, append_body(h, &o.name, f), bead),
                Some(Err(e)) => {
                    alarm(
                        &mut next,
                        &mut raised,
                        &at,
                        &format!("cannot tell whether its bead is open: {e}"),
                    );
                    continue;
                }
                _ => {
                    filing_now.insert(key.clone());
                    (FILE, new_bead_body(h, &o.name, f), None)
                }
            };
            next.inflight
                .insert(at.clone(), if name == FILE { key.clone() } else { String::new() });
            let input = Apply {
                host: h.clone(),
                name: o.name.clone(),
                key,
                filing: f.clone(),
                bead,
                body,
            };
            effects.push(request(
                name,
                at,
                serde_json::to_string(&input).unwrap_or_default(),
                APPLY_DEADLINE_MS,
            ));
        }
    }
    (next, effects, raised)
}

/// What the topics hold: each filing still alarmed and unapplied, under its host, with the
/// line that raised it.
fn standing(watch: &Watching, next: &Carry, raised: &Raised) -> Vec<Standing> {
    next.alarmed
        .difference(&next.applied)
        .map(|at| {
            let host = at.split('/').next().unwrap_or(at);
            // An alarm raised before the topics were carried has no line to take.
            watch.kept(at, host, || {
                raised.iter().find(|(r, _)| r == at).map_or_else(
                    || format!("filings-collect: ALARM {at}"),
                    |(_, line)| line.clone(),
                )
            })
        })
        .collect()
}

type In<'a> = Input<'a, Carry, Config>;

fn unchanged(input: &In, next_wake_ms: Option<u64>) -> Decision<Carry> {
    Decision {
        effects: vec![],
        carry: input.carried.clone(),
        next_wake_ms,
    }
}

fn woke(input: &In) -> Decision<Carry> {
    let carry = input.carried;
    let asked = ObserveInput {
        config: input.config.pinned.clone(),
        skip: carry.applied.clone(),
    };
    let body = conditions::asked_with(
        serde_json::to_value(&asked).unwrap_or_default(),
        NAME,
        &carry.watch.published,
    );
    Decision {
        effects: vec![Effect::Probe(Request {
            name: OBSERVE.into(),
            key: OBSERVE.into(),
            input: body,
            deadline_ms: DEADLINE_MS,
        })],
        carry: carry.clone(),
        next_wake_ms: Some(input.now_ms + input.config.cadence_ms),
    }
}

fn observed(input: &In, snap: &Snapshot) -> Decision<Carry> {
    let carry = input.carried;
    let (mut next, mut effects, raised) = judge(carry, snap, input.facts);
    let held = standing(&carry.watch, &next, &raised);
    effects.extend(next.watch.pass(NAME, held, input.now_ms).map(Effect::Publish));
    Decision {
        effects,
        carry: next,
        next_wake_ms: None,
    }
}

/// The `host/name` an apply or an acknowledgement was asked for.
fn filing_at(asked: &Asked) -> Option<String> {
    if asked.name == ACK {
        let a: Ack = serde_json::from_str(&asked.input).ok()?;
        return Some(format!("{}/{}", a.host.name, a.name));
    }
    let a: Apply = serde_json::from_str(&asked.input).ok()?;
    Some(format!("{}/{}", a.host.name, a.name))
}

/// An apply's end: applied on success, and otherwise alarmed with the failure and left to be
/// asked for again a cadence on.
fn applied(input: &In, asked: &Asked, outcome: &Outcome) -> Decision<Carry> {
    let Some(at) = filing_at(asked) else {
        return unchanged(input, None);
    };
    let carry = input.carried;
    let mut next = carry.clone();
    next.inflight.remove(&at);
    if let Outcome::Succeeded(body) = outcome {
        next.applied.insert(at);
        if asked.name == FILE {
            if let Ok(filed) = serde_json::from_str::<Filed>(body) {
                next.beads.insert(filed.key, filed.id);
            }
        }
        return Decision {
            effects: vec![],
            carry: next,
            next_wake_ms: None,
        };
    }
    let what = asked.name.rsplit('.').next().unwrap_or(&asked.name);
    let why = match outcome {
        Outcome::Failed(why) => why.as_str(),
        _ => "timed out",
    };
    let mut raised = vec![];
    alarm(&mut next, &mut raised, &at, &format!("the {what} failed: {why}"));
    let held = standing(&carry.watch, &next, &raised);
    let published = next.watch.pass(NAME, held, input.now_ms);
    Decision {
        effects: published.map(Effect::Publish).into_iter().collect(),
        carry: next,
        next_wake_ms: Some(input.now_ms + input.config.cadence_ms),
    }
}

/// An acknowledgement that failed is asked for again at the next observe; any other end of one
/// is final. Either way the task is woken a cadence on.
fn acknowledged(input: &In, asked: &Asked, outcome: &Outcome) -> Decision<Carry> {
    let mut next = input.carried.clone();
    if let (Outcome::Failed(_), Some(at)) = (outcome, filing_at(asked)) {
        next.acking.remove(&at);
    }
    let next_wake_ms = match outcome {
        Outcome::Succeeded(_) => None,
        _ => Some(input.now_ms + input.config.cadence_ms),
    };
    Decision {
        effects: vec![],
        carry: next,
        next_wake_ms,
    }
}

fn answered(input: &In, asked: &Asked, outcome: &Outcome) -> Decision<Carry> {
    match (asked.name.as_str(), outcome) {
        (OBSERVE, Outcome::Succeeded(body)) => match serde_json::from_str::<Snapshot>(body) {
            Ok(snap) => observed(input, &snap),
            Err(_) => unchanged(input, None),
        },
        (decider::PUBLISH, Outcome::TimedOut { lost_at_restart: true }) => Decision {
            effects: serde_json::from_str(&asked.input)
                .ok()
                .and_then(|lost| resend(&lost, &input.carried.watch.published))
                .map(Effect::Publish)
                .into_iter()
                .collect(),
            carry: input.carried.clone(),
            next_wake_ms: None,
        },
        (FILE | APPEND, Outcome::Shadowed) => {
            let mut next = input.carried.clone();
            if let Some(at) = filing_at(asked) {
                next.inflight.remove(&at);
            }
            Decision {
                effects: vec![],
                carry: next,
                next_wake_ms: None,
            }
        }
        (FILE | APPEND, _) => applied(input, asked, outcome),
        (ACK, _) => acknowledged(input, asked, outcome),
        _ => unchanged(input, None),
    }
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![Ask::LiveLifecycle],
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const ROWS: &'static [decider::Row] = &[
        decider::Row::Map("beads"),
        decider::Row::Field("applied"),
        decider::Row::Field("inflight"),
        decider::Row::Field("acking"),
        decider::Row::Field("alarmed"),
        decider::Row::Field("watch"),
    ];

    fn min_gap_ms(config: &Config) -> u64 {
        config.cadence_ms
    }

    fn period_ms(config: &Config) -> u64 {
        config.cadence_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let mut pinned = BTreeMap::new();
        for key in KEYS {
            pinned.insert(key.to_string(), values.get(key)?.to_string());
        }
        Ok(Config {
            cadence_ms: values.positive::<u64>(CADENCE_KEY)? * 1000,
            pinned,
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        match input.event {
            Event::Woke => woke(input),
            Event::Answered { asked, outcome } => answered(input, asked, outcome),
            Event::Heard { .. } => unchanged(input, None),
        }
    }
}

#[cfg(test)]
mod tests;
