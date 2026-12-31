//! `watch.alarm_delivery`: whether Grafana can deliver its alarms, from what Grafana itself counts
//! and whether a test post from it is taken.
//! The condition is held on `watch/alarm-delivery/all`, past neither Grafana nor the receiver.

use conditions::{carried, resend, Standing, Watching};
use decider::{
    Decider, Decision, Effect, Event, Input, Outcome, Request, Values, PUBLISH,
};
use desired_state_pure::section::format_rfc3339;
use serde::{Deserialize, Serialize};

pub const NAME: &str = "watch.alarm_delivery";
pub const OBSERVE: &str = "watch.alarm_delivery.observe";
pub const ROW: &str = "alarm-delivery";
pub const EVERY_MS: u64 = 60_000;
/// A restart of Grafana, or of the receiver under a test post, is not an outage.
pub const DOWN_AFTER_MS: u64 = 300_000;
/// Longer than Grafana waits between tries of a failed post, so one retrying is not yet working.
pub const QUIET_MS: u64 = 600_000;
pub const OBSERVE_DEADLINE_MS: u64 = 30_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Snapshot {
    NotInstalled,
    Down {
        addr: String,
    },
    /// Webhook requests Grafana has made since it started, how many of them failed, and whether
    /// a test post was taken; `None` when none could be sent.
    Up {
        made: u64,
        failed: u64,
        test_post: Option<bool>,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stored {
    pub down_since_ms: Option<u64>,
    /// `(made, failed)` at the last read.
    pub counted: Option<(u64, u64)>,
    pub failing_since_ms: Option<u64>,
    pub lost_at_ms: Option<u64>,
    pub taken_since_lost: bool,
    /// Since when every test post has been refused.
    pub refused_since_ms: Option<u64>,
    pub watch: Watching,
}

fn standing(state: &Stored, snap: &Snapshot, now_ms: u64) -> Vec<Standing> {
    let at = |ms: u64| format_rfc3339(ms / 1000);
    if let (Snapshot::Down { addr }, Some(since)) = (snap, state.down_since_ms) {
        if now_ms.saturating_sub(since) >= DOWN_AFTER_MS {
            return vec![state.watch.kept("down", "all", || {
                format!(
                    "P1 GRAFANA ALARMS: Grafana is down: nothing answers at {addr} since {}, so no alarm is delivered",
                    at(since)
                )
            })];
        }
    }
    state
        .failing_since_ms
        .map(|since| {
            // Nothing lost since then: it is an outage no post has yet been taken after.
            if state.lost_at_ms.is_none_or(|lost| lost < since) {
                return state.watch.kept("untaken", "all", || {
                    format!(
                        "P1 GRAFANA ALARMS: Grafana was down from {} and no post from it has been taken since it answered again, so alarms may not be delivered",
                        at(since)
                    )
                });
            }
            state.watch.kept("posts", "all", || {
                format!(
                    "P1 GRAFANA ALARMS: Grafana's posts to the alarm receiver are failing since {}, so alarms are not delivered",
                    at(since)
                )
            })
        })
        .into_iter()
        .collect()
}

/// The turn on an observe's answer.
pub fn pass(stored: &Stored, snap: &Snapshot, now_ms: u64) -> (Stored, Vec<Effect>) {
    let mut next = stored.clone();
    match *snap {
        Snapshot::NotInstalled => {
            next = Stored {
                watch: next.watch,
                ..Stored::default()
            }
        }
        Snapshot::Down { .. } => {
            let since = *next.down_since_ms.get_or_insert(now_ms);
            next.refused_since_ms = None;
            // A told outage is over when a post is taken, not when Grafana answers.
            if now_ms.saturating_sub(since) >= DOWN_AFTER_MS {
                next.failing_since_ms.get_or_insert(since);
                next.taken_since_lost = false;
            }
        }
        Snapshot::Up {
            made,
            failed,
            test_post,
        } => {
            next.down_since_ms = None;
            // The first read is where counting starts; counters that went back are a restarted
            // Grafana's, counting from nothing.
            let (was_made, was_failed) = match stored.counted {
                None => (made, failed),
                Some((m, f)) if made >= m && failed >= f => (m, f),
                Some(_) => (0, 0),
            };
            let lost = failed - was_failed;
            let taken = (made - was_made).saturating_sub(lost);
            if lost > 0 {
                next.failing_since_ms.get_or_insert(now_ms);
                next.lost_at_ms = Some(now_ms);
                next.taken_since_lost = false;
            } else if taken > 0 {
                next.taken_since_lost = true;
            }
            match test_post {
                Some(true) => {
                    next.refused_since_ms = None;
                    next.taken_since_lost = true;
                }
                Some(false) => {
                    let since = *next.refused_since_ms.get_or_insert(now_ms);
                    next.lost_at_ms = Some(now_ms);
                    next.taken_since_lost = false;
                    if now_ms.saturating_sub(since) >= DOWN_AFTER_MS {
                        next.failing_since_ms.get_or_insert(since);
                    }
                }
                None => {}
            }
            let quiet = next
                .lost_at_ms
                .is_none_or(|lost| now_ms.saturating_sub(lost) >= QUIET_MS);
            if next.taken_since_lost && quiet {
                next.failing_since_ms = None;
            }
            next.counted = Some((made, failed));
        }
    }
    let held = standing(&next, snap, now_ms);
    let change = next.watch.pass(ROW, held, now_ms);
    (next, change.map(Effect::Publish).into_iter().collect())
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

impl Decider for Decide {
    type State = Stored;
    type Config = ();

    fn min_gap_ms(_: &()) -> u64 {
        EVERY_MS
    }

    fn period_ms(_: &()) -> u64 {
        EVERY_MS
    }

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[decider::Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Stored, ()>) -> Decision<Stored> {
        let kept = input.carried;
        let mut next_wake_ms = None;
        let (carry, effects) = match input.event {
            Event::Woke => {
                next_wake_ms = Some(input.now_ms + EVERY_MS);
                let observe = Request {
                    name: OBSERVE.into(),
                    key: OBSERVE.into(),
                    input: carried(ROW, &kept.watch.published),
                    deadline_ms: OBSERVE_DEADLINE_MS,
                };
                (kept.clone(), vec![Effect::Probe(observe)])
            }
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(body),
            } if asked.name == OBSERVE => match serde_json::from_str::<Snapshot>(body) {
                Ok(snap) => pass(kept, &snap, input.now_ms),
                Err(_) => (kept.clone(), vec![]),
            },
            Event::Answered {
                asked,
                outcome:
                    Outcome::TimedOut {
                        lost_at_restart: true,
                    },
            } if asked.name == PUBLISH => {
                let again = serde_json::from_str(&asked.input)
                    .ok()
                    .and_then(|lost| resend(&lost, &kept.watch.published));
                (
                    kept.clone(),
                    again.map(Effect::Publish).into_iter().collect(),
                )
            }
            Event::Answered { .. } | Event::Heard { .. } => (kept.clone(), vec![]),
        };
        Decision {
            effects,
            carry,
            next_wake_ms,
        }
    }
}
