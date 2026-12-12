//! What `lc.ship` decides: a wake asks `worker-housekeeping` what the control store's ship queue
//! holds, and each kind with objects queued and no drain in flight is drained. A kind's drain stays
//! in flight until its request ends or its deadline passes, so a lost answer cannot wedge it. The
//! carry is kept in memory only: a restart starts idle.

use std::time::Duration;

use decider::{Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Values, Watch};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "lc.ship";
pub const OBSERVE: &str = "lc.ship.observe";
pub const DRAIN: &str = "lc.ship.drain";
pub const DRAIN_SNAPSHOT: &str = "lc.ship.drain_snapshot";

pub const CADENCE_KEY: &str = "SPIRA_LC_SHIP_SECS";
pub const URL_KEY: &str = "SPIRA_LC_BACKUP_URL";
pub const DIR_KEY: &str = "SPIRA_LC_SHIP_DIR";

pub const REVLOG: &str = "revlog";
pub const SNAPSHOT: &str = "snapshot";
pub const SUM: &str = "sum";

// batch-job: one upload, bounded by the object's size, not a round trip
pub const PUT_DEADLINE: Duration = Duration::from_secs(300);

pub const OBSERVE_DEADLINE_MS: u64 = 10_000;
pub const DRAIN_DEADLINE_MS: u64 = 3_600_000;

/// The last pass of either kind: `<ship dir>/last-drain.json`, read by `watch.off_box` for the error.
pub const LAST_DRAIN: &str = "last-drain.json";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LastDrain {
    pub at_ms: u64,
    pub kind: String,
    pub uploaded: u64,
    pub error: Option<String>,
}

/// What one kind's queue holds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Queue {
    pub queued: u64,
    pub oldest: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub dir: String,
    pub revlog: Queue,
    pub snapshot: Queue,
}

/// Per kind, when its drain was asked for; `None` while idle.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub revlog: Option<u64>,
    pub snapshot: Option<u64>,
    /// The drains that failed in a row.
    pub failures: u32,
}

/// `cadence_ms` is the least time between two wakes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub cadence_ms: u64,
}

fn in_flight(asked: Option<u64>, now_ms: u64) -> Option<u64> {
    asked.filter(|at| now_ms.checked_sub(*at).is_some_and(|age| age < DRAIN_DEADLINE_MS))
}

fn ask(kind: &str, effect: &str, dir: &str, q: &Queue, asked: Option<u64>, now_ms: u64) -> (Option<u64>, Option<Effect>) {
    if let Some(at) = in_flight(asked, now_ms) {
        return (Some(at), None);
    }
    if q.queued == 0 {
        return (None, None);
    }
    (
        Some(now_ms),
        Some(Effect::Probe(Request {
            name: effect.to_string(),
            key: format!("lc.ship/{kind}/{}/{now_ms}", q.oldest),
            input: dir.to_string(),
            deadline_ms: DRAIN_DEADLINE_MS,
        })),
    )
}

#[derive(Default)]
pub struct Decide;

impl Decider for Decide {
    type State = Carry;
    type Config = Config;
    /// A drain is staged by renaming a file into a queue; a removal there wakes nothing.
    const ARRIVALS: &'static [Watch] = &[Watch::PathOrBelow {
        key: DIR_KEY,
        root: decider::Root::Run,
        under: "lc-ship",
        below: &["queue/revlog", "queue/snapshot", "queue/sum"],
    }];

    fn min_gap_ms(config: &Config) -> u64 {
        config.cadence_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        values.get(DIR_KEY)?;
        Ok(Config {
            cadence_ms: values.positive::<u64>(CADENCE_KEY)? * 1000,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let (carry, now_ms) = (input.carried, input.now_ms);
        let mut decision = Decision {
            effects: vec![],
            carry: carry.clone(),
            next_wake_ms: None,
        };
        match input.event {
            Event::Woke => decision.effects.push(Effect::Probe(Request {
                name: OBSERVE.to_string(),
                key: OBSERVE.to_string(),
                input: String::new(),
                deadline_ms: OBSERVE_DEADLINE_MS,
            })),
            Event::Answered {
                asked: Asked { name, .. },
                outcome: Outcome::Succeeded(body),
            } if name == OBSERVE => {
                let Ok(s) = serde_json::from_str::<Snapshot>(body) else {
                    return decision;
                };
                let (revlog, runs) = ask(REVLOG, DRAIN, &s.dir, &s.revlog, carry.revlog, now_ms);
                let (snapshot, snaps) = ask(SNAPSHOT, DRAIN_SNAPSHOT, &s.dir, &s.snapshot, carry.snapshot, now_ms);
                decision.carry = Carry {
                    revlog,
                    snapshot,
                    failures: carry.failures,
                };
                decision.effects.extend(runs.into_iter().chain(snaps));
            }
            Event::Answered {
                asked: Asked { name, .. },
                outcome,
            } if name == DRAIN || name == DRAIN_SNAPSHOT => {
                if matches!(outcome, Outcome::Shadowed) {
                    return decision;
                }
                if name == DRAIN {
                    decision.carry.revlog = None;
                } else {
                    decision.carry.snapshot = None;
                }
                if outcome.failed() {
                    decision.carry.failures = carry.failures.saturating_add(1);
                    decision.next_wake_ms =
                        decider::retry_at_ms(decision.carry.failures, now_ms);
                } else if matches!(outcome, Outcome::Succeeded(_)) {
                    decision.carry.failures = 0;
                }
            }
            Event::Answered { .. } | Event::Heard { .. } => {}
        }
        if &decision.carry != carry {
            decision.effects.push(Effect::CarryUnjournaled);
        }
        decision
    }
}

#[cfg(test)]
mod tests;
