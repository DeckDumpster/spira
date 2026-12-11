//! What `trigger.warden` decides: file the warden's sweep bead unless the world is halted, a sweep
//! is open or the last sweep closed inside the cooldown. The snapshot is the answer to
//! [`OBSERVE`]; the filing is a request the store worker runs.

use std::collections::BTreeMap;

use decider::{Arg, Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Values};
use serde::{Deserialize, Serialize};

use crate::trigger_groom::{
    dedup_labels, dedup_list, file_request, listed_beads, open_triggers, pinned_of, trigger_asks,
    Bead, Config, Verdict, OPEN,
};

pub const NAME: &str = "trigger.warden";
pub const STREAM: &str = "task.trigger.warden";
pub const TICK: &str = "trigger.warden.tick";
pub const STATE: &str = "trigger.warden.state";

pub const OBSERVE: &str = "trigger.warden.observe";
pub const FILE: &str = "trigger.warden.file";
pub const EFFECTS: &[&str] = &[OBSERVE, FILE];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_TRIGGER_WARDEN_SECS";
pub const KEYS: &[&str] = &[
    CADENCE_KEY,
    "SPIRA_SCOPE_LABEL",
    "SPIRA_WARDEN_LABEL",
    "SPIRA_RUN",
];

pub const TITLE: &str = "Warden sweep — landed work in force, anomalies attributed";
pub const DESCRIPTION: &str = "Scheduled sweep: the warden persona judges whether landed fixes are in force (filing a follow-up for any that are not) and attributes anomalies no probe could. See spira/runes/warden.md.";

pub const OBSERVE_DEADLINE_MS: u64 = 30_000;
pub const FILE_DEADLINE_MS: u64 = 600_000;

/// What [`OBSERVE`] answers: whether the world is halted, which lies outside the store.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reading {
    pub halted: bool,
}

/// What the decision is made from: the reading, and the store rows the scheduler delivered.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub halted: bool,
    pub open_sweeps: Result<u64, String>,
    /// Epoch seconds the newest closed sweep closed at; 0 when none is known.
    #[serde(default)]
    pub last_close: u64,
}

/// The sweeps that closed since the carried window opened.
pub const CLOSED: &str = "closed";
/// A window that holds no closed bead, until the carry holds the real one.
const NO_WINDOW: &str = "9999-12-31T00:00:00Z";
/// The wake that follows a turn that only set the window the next read needs.
const SETTLE_MS: u64 = 1_000;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    #[serde(default)]
    pub closed_after: String,
}

/// The start of the window the closed-sweeps read is asked over: the cooldown before `now_s`, to the hour.
fn window_of(config: &BTreeMap<String, String>, now_s: u64) -> String {
    let from = now_s.saturating_sub(cooldown_s(config));
    reconciler_pure::clock::iso_of(from - from % 3_600)
}

fn declared(config: &BTreeMap<String, String>) -> Vec<Ask> {
    let mut asks = trigger_asks(config, "SPIRA_WARDEN_LABEL");
    let mut closed: Vec<Arg> = ["content", "list", "--all", "--limit", "0", "--label"]
        .iter()
        .map(|a| Arg::text(a))
        .collect();
    closed.push(Arg::Text(dedup_labels(config, "SPIRA_WARDEN_LABEL")));
    closed.push(Arg::text("--closed-after"));
    closed.push(Arg::carried("/closed_after", NO_WINDOW)); // not a path: a JSON pointer into the carry
    closed.push(Arg::text("--json"));
    asks.push(Ask::read(CLOSED, closed));
    asks
}

/// When the newest bead of the sweep's labels closed, from the store's own `closed_at`; 0 when none did.
fn last_close(facts: Result<&decider::Facts, &str>) -> u64 {
    [OPEN, CLOSED]
        .into_iter()
        .flat_map(|fact| listed_beads(facts, fact).unwrap_or_default())
        .filter_map(|r| r.get("closed_at")?.as_str().and_then(reconciler_pure::clock::epoch_of_iso))
        .max()
        .unwrap_or(0)
}

/// The seconds `SPIRA_RUNTIME_TRIGGER_WARDEN_SECS` gives between a sweep's close and the next filing.
fn cooldown_s(config: &BTreeMap<String, String>) -> u64 {
    config
        .get(CADENCE_KEY)
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0)
}

/// The seconds left of the last sweep's cooldown at `now_s`, or `None` when it has ended or no
/// sweep closed.
fn cooldown_left_s(snap: &Snapshot, config: &BTreeMap<String, String>, now_s: u64) -> Option<u64> {
    (snap.last_close > 0)
        .then(|| (snap.last_close + cooldown_s(config)).saturating_sub(now_s))
        .filter(|left| *left > 0)
}

/// The moment the cooldown ends, on the clock `now_ms` reads.
pub fn due(snap: &Snapshot, config: &BTreeMap<String, String>, now_ms: u64) -> Option<u64> {
    cooldown_left_s(snap, config, now_ms / 1000).map(|left| now_ms + left * 1000)
}

/// The idempotency key of a filing made after the sweep that closed at `last_close`.
pub fn filing_key(last_close: u64) -> String {
    format!("warden-sweep/{last_close}")
}

/// The decision over one snapshot at `now_ms`, with `config` the pinned [`KEYS`].
pub fn judge(snap: &Snapshot, config: &BTreeMap<String, String>, now_ms: u64) -> Verdict {
    if snap.halted {
        return Verdict::Skip("halted".into());
    }
    match snap.open_sweeps {
        Err(_) => Verdict::Skip("unreadable".into()),
        Ok(n) if n > 0 => Verdict::Skip("open".into()),
        Ok(_) if cooldown_left_s(snap, config, now_ms / 1000).is_some() => {
            Verdict::Skip("cooldown".into())
        }
        Ok(_) => {
            let run = config.get("SPIRA_RUN").cloned().unwrap_or_default();
            let mut labels = dedup_list(config, "SPIRA_WARDEN_LABEL");
            labels.push(format!("delivers:note:{run}/warden.log"));
            Verdict::File(Bead {
                title: TITLE.into(),
                kind: "task".into(),
                priority: 3,
                labels,
                body: DESCRIPTION.into(),
                persona: None,
                repo: None,
            })
        }
    }
}

#[derive(Default)]
pub struct Decide;

impl Decider for Decide {
    type State = Carry;
    type Config = Config;
    const TOPICS: &'static [&'static str] = &["world/state"];

    fn min_gap_ms(config: &Config) -> u64 {
        config.cadence_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            cadence_ms: values.positive::<u64>(CADENCE_KEY)? * 1000,
            pinned: pinned_of(values, KEYS)?,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn declares_for(&self, config: &Config) -> Vec<Ask> {
        declared(&config.pinned)
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let window = window_of(&input.config.pinned, input.now_ms / 1000);
        let mut carry = input.carried.clone();
        let (effects, next_wake_ms) = match input.event {
            Event::Woke if input.carried.closed_after != window => {
                carry.closed_after = window;
                (vec![], Some(input.now_ms + SETTLE_MS))
            }
            Event::Woke => (
                vec![Effect::Probe(Request {
                    name: OBSERVE.into(),
                    key: OBSERVE.into(),
                    input: serde_json::to_string(&input.config.pinned).unwrap_or_default(),
                    deadline_ms: OBSERVE_DEADLINE_MS,
                })],
                Some(input.now_ms + input.config.cadence_ms),
            ),

            Event::Answered {
                asked: Asked { name, .. },
                outcome: Outcome::Succeeded(body),
            } if name == OBSERVE => match serde_json::from_str::<Reading>(body) {
                Ok(reading) => {
                    let snap = Snapshot {
                        halted: reading.halted,
                        open_sweeps: open_triggers(input.facts),
                        last_close: last_close(input.facts),
                    };
                    let config = &input.config.pinned;
                    let effects = match judge(&snap, config, input.now_ms) {
                        Verdict::Skip(_) => vec![],
                        Verdict::File(bead) => vec![file_request(
                            FILE,
                            filing_key(snap.last_close),
                            bead,
                            dedup_labels(config, "SPIRA_WARDEN_LABEL"),
                            FILE_DEADLINE_MS,
                        )],
                    };
                    (effects, due(&snap, config, input.now_ms))
                }
                Err(_) => (vec![], None),
            },
            Event::Answered { .. } | Event::Heard { .. } => (vec![], None),
        };
        Decision {
            effects,
            carry,
            next_wake_ms,
        }
    }
}

#[cfg(test)]
mod tests;
