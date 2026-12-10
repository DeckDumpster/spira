//! What `trigger.warden` decides: file the warden's sweep bead unless the world is halted, a sweep
//! is open or the last sweep closed inside the cooldown. The snapshot is the answer to
//! [`OBSERVE`]; the filing is a request the store worker runs.

use std::collections::BTreeMap;

use decider::{Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Values};
use serde::{Deserialize, Serialize};

use crate::trigger_groom::{
    dedup_labels, dedup_list, file_request, listed_beads, open_triggers, pinned_of, trigger_asks,
    Bead, Config, Verdict,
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

/// The epoch seconds of a UTC `YYYY-MM-DDTHH:MM:SS` stamp, any fraction or zone suffix ignored.
fn epoch_of_iso(iso: &str) -> Option<u64> {
    let b = iso.as_bytes();
    let num = |from: usize, to: usize| -> Option<i64> { iso.get(from..to)?.parse().ok() };
    if b.len() < 19
        || !matches!(
            (b[4], b[7], b[10], b[13], b[16]),
            (b'-', b'-', b'T' | b' ', b':', b':')
        )
    {
        return None;
    }
    let (y, m, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (hh, mm, ss) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + hh * 3600 + mm * 60 + ss).ok()
}

/// When the newest bead of the sweep's labels closed, from the store's own `closed_at`; 0 when none did.
fn last_close(facts: Result<&decider::Facts, &str>) -> u64 {
    listed_beads(facts)
        .unwrap_or_default()
        .iter()
        .filter_map(|r| r.get("closed_at")?.as_str())
        .filter_map(epoch_of_iso)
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
    type State = ();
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
        trigger_asks(&config.pinned, "SPIRA_WARDEN_LABEL")
    }

    fn decide(&self, input: &Input<'_, (), Config>) -> Decision<()> {
        let (effects, next_wake_ms) = match input.event {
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
            carry: (),
            next_wake_ms,
        }
    }
}

#[cfg(test)]
mod tests;
