//! What `sweep.tsd` decides: each wake asks the program that owns the run directory for every time-series
//! family's oldest row, and a family whose oldest row is a full day past its retention is pruned by a
//! request of its own, so each family file is rewritten about once a day. One prune in flight stops a later pass from asking another.

use std::collections::BTreeMap;

use decider::calendar::Calendar;
use decider::{
    Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Root, Row, Values, Watch,
};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "sweep.tsd";
pub const OBSERVE: &str = "sweep.tsd.observe";
pub const PRUNE: &str = "sweep.tsd.prune";

pub const CALENDAR_KEY: &str = "SPIRA_RUNTIME_SWEEP_TSD_CALENDAR";
pub const KEEP_DAYS_KEY: &str = "SPIRA_TSD_KEEP_DAYS";
pub const BY_FAMILY_KEY: &str = "SPIRA_TSD_KEEP_DAYS_BY_FAMILY";

pub const OBSERVE_DEADLINE_MS: u64 = 10_000;
pub const PRUNE_DEADLINE_MS: u64 = 300_000;

const DAY_SECS: u64 = 86_400;

/// How far past its bound a family's oldest row must be before the family is pruned, so one rewrite drops a day of rows.
const PRUNE_SLACK_SECS: u64 = DAY_SECS;

/// The longest trailing window, in days, any reader queries a family over; a family is kept at least
/// this long. A family absent here is bounded only by one day. `tsd::prune::READER_WINDOW_DAYS` is the
/// same table, and `worker-housekeeping` tests that they agree.
pub const READER_WINDOW_DAYS: &[(&str, u32)] = &[
    ("suite-timing", 30),
    ("gate-run", 30),
    ("cert-pass", 30),
    ("batch-round", 30),
    ("admission", 30),
    ("slots", 30),
    ("escape", 7),
    ("backlog", 1),
];

/// The days a family is kept: its override or the default, never below its readers' window.
pub fn keep_days(family: &str, default: u32, overrides: &BTreeMap<String, u32>) -> u32 {
    let floor = READER_WINDOW_DAYS
        .iter()
        .find(|(f, _)| *f == family)
        .map_or(1, |(_, d)| *d);
    overrides.get(family).copied().unwrap_or(default).max(floor)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Family {
    pub family: String,
    pub bytes: u64,
    /// The first row's `ts` (epoch ms): files are append-ordered.
    pub oldest_ts: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub families: Vec<Family>,
    pub default_days: u32,
    pub overrides: BTreeMap<String, u32>,
}

/// One family's prune, as the `sweep.tsd.prune` request's input.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prune {
    pub family: String,
    pub keep_days: u32,
    /// Rows stamped before this (epoch seconds) are dropped.
    pub cutoff: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Idle,
    Pruning,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub phase: Phase,
    pub last_fired: Option<u64>,
    /// Families with a prune in flight.
    pub in_flight: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub calendar: Calendar,
}

/// The first moment a family's oldest row is a full day past its retention, when a pass prunes it.
pub fn due(snap: &Snapshot, now_ms: u64) -> Option<u64> {
    snap.families
        .iter()
        .filter_map(|f| {
            let days = keep_days(&f.family, snap.default_days, &snap.overrides);
            Some(f.oldest_ts? + u64::from(days) * DAY_SECS * 1000 + PRUNE_SLACK_SECS * 1000)
        })
        .filter(|at| *at > now_ms)
        .min()
}

fn probe() -> Effect {
    Effect::Probe(Request {
        name: OBSERVE.into(),
        key: OBSERVE.into(),
        input: String::new(),
        deadline_ms: OBSERVE_DEADLINE_MS,
    })
}

#[derive(Default)]
pub struct Decide;

impl Decide {
    fn observed(&self, input: &Input<'_, Carry, Config>, snap: &Snapshot) -> Decision<Carry> {
        let carried = input.carried;
        let slot = input.config.calendar.next_after(input.now_ms);
        let wake = due(snap, input.now_ms).map_or(slot, |d| d.min(slot));
        let mut decision = Decision {
            effects: vec![],
            carry: carried.clone(),
            next_wake_ms: Some(wake),
        };
        if carried.phase == Phase::Pruning {
            return decision;
        }
        let now = input.now_ms / 1000;
        let mut in_flight = vec![];
        for f in &snap.families {
            let days = keep_days(&f.family, snap.default_days, &snap.overrides);
            let cutoff = now.saturating_sub(u64::from(days) * DAY_SECS);
            if f.oldest_ts.is_some_and(|ts| ts / 1000 + PRUNE_SLACK_SECS <= cutoff) {
                let prune = Prune {
                    family: f.family.clone(),
                    keep_days: days,
                    cutoff,
                };
                decision.effects.push(Effect::Request(Request {
                    name: PRUNE.into(),
                    key: format!("{NAME}/{}/{cutoff}", f.family),
                    input: serde_json::to_string(&prune).unwrap_or_default(),
                    deadline_ms: PRUNE_DEADLINE_MS,
                }));
                in_flight.push(f.family.clone());
            }
        }
        if !in_flight.is_empty() {
            decision.carry = Carry {
                phase: Phase::Pruning,
                last_fired: Some(input.now_ms),
                in_flight,
            };
        }
        decision
    }

    /// A prune answered, however it ended: its family leaves the flight, the oldest when the
    /// answer names none, and the last one ends the pass.
    fn pruned(&self, input: &Input<'_, Carry, Config>, body: &str) -> Decision<Carry> {
        let mut next = input.carried.clone();
        if next.phase == Phase::Pruning {
            let named = body
                .split_once(':')
                .map(|(f, _)| f.trim().to_string())
                .filter(|f| next.in_flight.contains(f));
            match named {
                Some(f) => next.in_flight.retain(|x| *x != f),
                None if !next.in_flight.is_empty() => {
                    next.in_flight.remove(0);
                }
                None => {}
            }
            if next.in_flight.is_empty() {
                next.phase = Phase::Idle;
            }
        }
        Decision {
            effects: vec![],
            carry: next,
            next_wake_ms: None,
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const ROWS: &'static [Row] = &[
        Row::Field("phase"),
        Row::Field("last_fired"),
        Row::Field("in_flight"),
    ];
    const WATCHES: &'static [Watch] = &[Watch::UnderTo(Root::Run, "tsd", 0)];

    fn min_gap_ms(config: &Config) -> u64 {
        config.calendar.next_after(0)
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let raw = values.get(CALENDAR_KEY)?;
        values.get(KEEP_DAYS_KEY)?;
        values.get(BY_FAMILY_KEY)?;
        Ok(Config {
            calendar: Calendar::parse(raw).map_err(|e| format!("{CALENDAR_KEY}: {e}"))?,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let unchanged = || Decision {
            effects: vec![],
            carry: input.carried.clone(),
            next_wake_ms: None,
        };
        match input.event {
            Event::Woke => Decision {
                effects: vec![probe()],
                carry: input.carried.clone(),
                next_wake_ms: Some(input.config.calendar.next_after(input.now_ms)),
            },
            Event::Answered {
                asked: Asked { name, .. },
                outcome: Outcome::Succeeded(body),
            } if name == OBSERVE => match serde_json::from_str::<Snapshot>(body) {
                Ok(snap) => self.observed(input, &snap),
                Err(_) => unchanged(),
            },
            Event::Answered {
                asked: Asked { name, .. },
                outcome,
            } if name == PRUNE => match outcome {
                Outcome::Shadowed => unchanged(),
                Outcome::Succeeded(body) | Outcome::Failed(body) => self.pruned(input, body),
                Outcome::TimedOut { .. } => self.pruned(input, ""),
            },
            Event::Answered { .. } | Event::Heard { .. } => unchanged(),
        }
    }
}

#[cfg(test)]
mod tests;
