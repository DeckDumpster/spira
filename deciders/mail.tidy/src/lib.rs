//! What `mail.tidy` decides: a wake asks the program what the mailbox holds, then whether the
//! beads its fresh messages name are closed, one bead at a time; the keep rule, over the open asks
//! the store listed as facts, archives the rest in one batched request. A refused snapshot, an
//! unconfigured store or label, or facts that could not be read decide nothing.

use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;

use conditions::fnv1a;
use decider::{Arg, Ask, Asked, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request, Row, Values};
use nonwork_pure::{status_args, Kind, Which};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "mail.tidy";
pub const OBSERVE: &str = "mail.tidy.observe";
pub const STATUS: &str = "mail.tidy.status";
pub const ARCHIVE: &str = "mail.tidy.archive";

pub const OBSERVE_DEADLINE_MS: u64 = 10_000;
pub const STATUS_DEADLINE_MS: u64 = 10_000;
/// Beads read per pass: each read answers within the store's request deadline, and all of them
/// inside [`STATUS_DEADLINE_MS`].
pub const STATUS_MAX_BEADS: usize = 8;
pub const ARCHIVE_DEADLINE_MS: u64 = 5_000;

pub const URGENT_MAX_S: u64 = 604_800;

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_MAIL_TIDY_SECS";
pub const MAILBOX_KEY: &str = "SPIRA_RUNTIME_MAIL_TIDY_MAILBOX";
pub const MAIL_KEY: &str = "SPIRA_MAIL";
pub const FRESH_KEY: &str = "SPIRA_MAIL_TIDY_FRESH";
pub const LABEL_KEY: &str = "SPIRA_ASK_LABEL";
pub const DB_KEY: &str = "SPIRA_DB";

pub const OPEN_ASKS: &str = "mail.tidy.open_asks";
pub const STORE_PROBE: &str = "mail.tidy.store_probe";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Msg {
    pub path: String,
    pub mtime: u64,
    pub subject: String,
    pub bead: Option<String>,
    pub unread: bool,
    pub urgent: bool,
    pub digest: bool,
    pub condition: Option<String>,
    /// For a read alarm: whether its sender still raises the condition. Unknown reads as raised.
    pub condition_raised: Option<bool>,
    /// Whether the store reports the message's bead closed, once asked. Unknown reads as not closed.
    pub bead_closed: Option<bool>,
}

/// What the program read of the mailbox, newest message first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub messages: Vec<Msg>,
    pub error: Option<String>,
}

/// What [`STATUS`] carries: the snapshot and the beads whose status to read. Its answer is the
/// snapshot with `bead_closed` set on the messages naming them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lookup {
    pub snapshot: Snapshot,
    pub beads: Vec<String>,
}

/// What [`ARCHIVE`] carries: the mail root and every message the pass archives.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Archive {
    pub mail: String,
    pub paths: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Observe,
    Refused,
    Decided,
    Archived,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub phase: Phase,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub cadence_ms: u64,
    pub mailbox: String,
    pub mail: String,
    pub fresh_s: u64,
    pub label: String,
    pub store_set: bool,
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Decide {
    pub fn labelled(label: &str) -> Decide {
        let [flag, value] = status_args(Kind::Ask, Which::Live);
        let open = [
            "content", "list", &flag, &value, "--label", label, "--limit", "0", "--brief", "--json",
        ]
        .map(Arg::text)
        .to_vec();
        Decide {
            asks: vec![
                Ask::read(OPEN_ASKS, open),
                Ask::read(
                    STORE_PROBE,
                    ["content", "list", "--limit", "1", "--brief", "--json"].map(Arg::text).to_vec(),
                ),
            ],
        }
    }
}

impl Default for Decide {
    fn default() -> Self {
        Decide::labelled("")
    }
}

fn ids(text: &str) -> Result<BTreeSet<String>, String> {
    let rows = match serde_json::from_str::<serde_json::Value>(text.trim()) {
        Ok(serde_json::Value::Array(rows)) => rows,
        Ok(row @ serde_json::Value::Object(_)) => vec![row],
        _ => return Err("the store's answer is not a list of beads".to_string()),
    };
    Ok(rows
        .iter()
        .filter_map(|r| r.get("id").and_then(serde_json::Value::as_str))
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .collect())
}

fn is_fresh(m: &Msg, now_s: u64, fresh_s: u64) -> bool {
    let age = now_s.saturating_sub(m.mtime);
    (m.unread && age < fresh_s) || (m.urgent && age < URGENT_MAX_S)
}

/// One verdict per message, newest first: kept iff it is the first copy of its subject and (its
/// bead is an open ask, or it is a read alarm whose condition still stands, or it is neither a
/// read digest nor a read alarm and it is fresh and its bead is not known closed).
fn keeps(messages: &[Msg], open: &BTreeSet<String>, now_s: u64, fresh_s: u64) -> Vec<bool> {
    let ended: HashSet<&str> = messages
        .iter()
        .filter(|m| m.condition_raised == Some(false))
        .filter_map(|m| m.condition.as_deref())
        .collect();
    let mut subjects: HashSet<&str> = HashSet::new();
    messages
        .iter()
        .map(|m| {
            if !subjects.insert(m.subject.as_str()) {
                return false;
            }
            let bead = m.bead.as_deref().filter(|b| !b.is_empty());
            if bead.is_some_and(|b| open.contains(b)) {
                return true;
            }
            let condition = m.condition.as_deref().filter(|c| !c.is_empty());
            if !m.unread {
                if m.digest {
                    return false;
                }
                if let Some(c) = condition {
                    return !ended.contains(c);
                }
            }
            is_fresh(m, now_s, fresh_s) && m.bead_closed != Some(true)
        })
        .collect()
}

/// When the first message kept for its age stops being kept for it, as an epoch millisecond.
fn due(messages: &[Msg], now_ms: u64, fresh_s: u64) -> Option<u64> {
    let now_s = now_ms / 1000;
    messages
        .iter()
        .flat_map(|m| {
            [
                m.unread.then_some(m.mtime + fresh_s),
                m.urgent.then_some(m.mtime + URGENT_MAX_S),
            ]
        })
        .flatten()
        .filter(|at| *at > now_s)
        .min()
        .map(|at| now_ms + (at - now_s) * 1000)
}

fn refused_with(mut decision: Decision<Carry>) -> Decision<Carry> {
    decision.carry = Carry { phase: Phase::Refused };
    decision
}

fn open_asks(config: &Config, snapshot: &Snapshot, facts: &Facts) -> Result<BTreeSet<String>, String> {
    if let Some(why) = &snapshot.error {
        return Err(why.clone());
    }
    if config.label.trim().is_empty() || !config.store_set {
        return Err("the ask label or the bead store is not configured".into());
    }
    facts.read(STORE_PROBE)?;
    ids(facts.read(OPEN_ASKS)?)
}

/// The beads whose status is worth reading: named by a message that is fresh, not an open ask's.
fn to_look_up(config: &Config, snapshot: &Snapshot, facts: &Facts, now_ms: u64) -> Result<Vec<String>, String> {
    let open = open_asks(config, snapshot, facts)?;
    let beads: BTreeSet<&str> = snapshot
        .messages
        .iter()
        .filter(|m| is_fresh(m, now_ms / 1000, config.fresh_s))
        .filter_map(|m| m.bead.as_deref().filter(|b| !b.is_empty() && !open.contains(*b)))
        .collect();
    Ok(beads.into_iter().take(STATUS_MAX_BEADS).map(str::to_string).collect())
}

fn archive_of(config: &Config, snapshot: &Snapshot, facts: &Facts, now_ms: u64) -> Result<Option<Archive>, String> {
    let open = open_asks(config, snapshot, facts)?;
    let keep = keeps(&snapshot.messages, &open, now_ms / 1000, config.fresh_s);
    let paths: Vec<String> = snapshot
        .messages
        .iter()
        .zip(keep)
        .filter(|(_, k)| !k)
        .map(|(m, _)| m.path.clone())
        .collect();
    Ok((!paths.is_empty()).then(|| Archive {
        mail: config.mail.clone(),
        paths,
    }))
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;
    const ROWS: &'static [Row] = &[Row::Field("phase")];

    fn min_gap_ms(config: &Config) -> u64 {
        config.cadence_ms
    }

    fn watched_paths(config: &Config) -> Vec<PathBuf> {
        let root = PathBuf::from(&config.mail);
        let boxdir = root.join(&config.mailbox);
        vec![root, boxdir.join("new"), boxdir.join("cur")]
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let fresh = values.get(FRESH_KEY)?;
        Ok(Config {
            cadence_ms: values.positive::<u64>(CADENCE_KEY)? * 1000,
            mailbox: values.get(MAILBOX_KEY)?.to_string(),
            mail: values.get(MAIL_KEY)?.to_string(),
            fresh_s: fresh
                .trim()
                .parse()
                .map_err(|_| format!("{FRESH_KEY} must be a number of seconds, got {fresh:?}"))?,
            label: values.get(LABEL_KEY)?.to_string(),
            store_set: !values.get(DB_KEY)?.trim().is_empty(),
        })
    }

    fn for_config(config: &Config) -> Option<Decide> {
        Some(Decide::labelled(&config.label))
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        let mut decision = Decision {
            effects: vec![],
            carry: carry.clone(),
            next_wake_ms: None,
        };
        match input.event {
            Event::Woke => decision.effects.push(Effect::Probe(Request {
                name: OBSERVE.to_string(),
                key: OBSERVE.to_string(),
                input: input.config.mailbox.clone(),
                deadline_ms: OBSERVE_DEADLINE_MS,
            })),
            Event::Answered {
                asked: Asked { name, .. },
                outcome: Outcome::Succeeded(body),
            } if name == OBSERVE || name == STATUS => {
                let Ok(snapshot) = serde_json::from_str::<Snapshot>(body) else {
                    return decision;
                };
                decision.next_wake_ms = due(&snapshot.messages, input.now_ms, input.config.fresh_s);
                let facts = input.facts.map_err(str::to_string);
                let beads = match (name == OBSERVE, &facts) {
                    (true, Ok(facts)) => to_look_up(input.config, &snapshot, facts, input.now_ms),
                    _ => Ok(vec![]),
                };
                match beads {
                    Err(_) => return refused_with(decision),
                    Ok(beads) if !beads.is_empty() => {
                        let lookup = Lookup { snapshot, beads };
                        decision.effects.push(Effect::Probe(Request {
                            name: STATUS.to_string(),
                            key: STATUS.to_string(),
                            input: serde_json::to_string(&lookup).unwrap_or_default(),
                            deadline_ms: STATUS_DEADLINE_MS,
                        }));
                        return decision;
                    }
                    Ok(_) => {}
                }
                match facts.and_then(|facts| archive_of(input.config, &snapshot, facts, input.now_ms)) {
                    Err(_) => return refused_with(decision),
                    Ok(None) => {}
                    Ok(Some(batch)) => {
                        decision.carry = Carry { phase: Phase::Decided };
                        decision.effects.push(Effect::Request(Request {
                            name: ARCHIVE.to_string(),
                            key: format!("{}/{:016x}", batch.mail, fnv1a(&batch.paths.join("\n"))),
                            input: serde_json::to_string(&batch).unwrap_or_default(),
                            deadline_ms: ARCHIVE_DEADLINE_MS,
                        }));
                    }
                }
            }
            Event::Answered {
                asked: Asked { name, .. },
                outcome: Outcome::Succeeded(_),
            } if name == ARCHIVE && carry.phase == Phase::Decided => {
                decision.carry = Carry { phase: Phase::Archived };
            }
            Event::Answered { .. } | Event::Heard { .. } => {}
        }
        decision
    }
}

#[cfg(test)]
mod tests;
