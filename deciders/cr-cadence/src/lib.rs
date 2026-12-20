//! CR CADENCE: keeps exactly one scheduled code review in a non-closed state. The morning after
//! one closes, the next is staged. A woken turn asks for the reviews and the epoch the next is due;
//! the answer is decided by comparing epochs. Conditions are retained on `watch/cr-cadence/cr-<n>`
//! while a review is stale and on `watch/cr-cadence/all` while opening the next fails; a staged
//! review is an event on `watch/cr-cadence/event`. A landing while a review is open asks `cr` to
//! republish it; a failed republish is held on `watch/cr-cadence/all` and left to the next landing.

use conditions::{digest_id, report, resend, Standing, Watching};
use decider::{
    Ask, Decider, Decision, Effect, Event, Input, Outcome, Request, Root, Values, Watch, PUBLISH,
};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "cr-cadence";
pub const STREAM: &str = "watch.cr-cadence";
pub const TICK: &str = "cr-cadence.tick";
pub const STATE_TAG: &str = "cr-cadence.state";
pub const OBSERVE: &str = "cr-cadence.observe";
pub const OPEN: &str = "cr-cadence.open";
pub const REPUBLISH: &str = "cr-cadence.republish";
pub const INTERVAL_KEY: &str = "SPIRA_RUNTIME_CR_CADENCE_SECS";
pub const STALE_KEY: &str = "SPIRA_CR_STALE_DAYS";

const OBSERVE_DEADLINE_MS: u64 = 60_000;
pub const OPEN_CALL_SECS: u64 = 100;
const OPEN_DEADLINE_MS: u64 = (OPEN_CALL_SECS + 20) * 1000;
const DAY: u64 = 86_400;
const OPEN_FAILED: &str = "open-failed/";
const REPUBLISH_FAILED: &str = "republish-failed/";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub interval_ms: u64,
    pub stale_days: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Scheduled,
    OnDemand,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum State {
    Staged,
    Open,
    Published,
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewObs {
    pub number: u32,
    pub kind: Kind,
    pub state: State,
    /// Milliseconds since the epoch, as the review record holds them.
    pub staged_at: u64,
    pub closed_at: Option<u64>,
}

/// What the observe answers: every review, the epoch the next scheduled one is due, and `cr`'s
/// answer to whether a scheduled review is still live (its number and state).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub reviews: Vec<ReviewObs>,
    pub due_at: u64,
    pub blocker: Option<(u32, State)>,
}

/// Carried between turns, and sent to each observe: `anchor` is when the row first looked, from
/// which the first review is due when none has ever existed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub anchor: Option<u64>,
    pub requested: Option<u64>,
    pub watch: Watching,
    /// Opens that have failed in a row.
    pub failures: u32,
    /// The landing ref moved and the open reviews have not been checked against it since.
    pub landed: bool,
    pub republishing: bool,
}

/// How many times a failed open is tried again, each after double the delay before it.
const OPEN_RETRIES: u32 = 5;

#[derive(Default)]
pub struct Decide;

fn live(r: &ReviewObs) -> bool {
    r.state != State::Closed
}

/// The state to carry, and whether to open the next scheduled review.
fn opens(carry: &Carry, snap: &Snapshot, now: u64) -> (Carry, bool) {
    let mut next = carry.clone();
    next.anchor.get_or_insert(now);
    let open = snap.blocker.is_none() && now >= snap.due_at && carry.requested != Some(snap.due_at);
    if open {
        next.requested = Some(snap.due_at);
    }
    (next, open)
}

fn a_ref_moved(delivered: &[String]) -> bool {
    delivered
        .iter()
        .filter_map(|d| d.strip_prefix("topic:"))
        .filter_map(|body| serde_json::from_str::<serde_json::Value>(body).ok())
        .any(|v| v["topic"].as_str().is_some_and(|t| t.starts_with("ref/")))
}

fn any_open(snap: &Snapshot) -> bool {
    snap.reviews.iter().any(|r| r.state == State::Open)
}

fn republish(now_ms: u64) -> Effect {
    Effect::Request(request(
        REPUBLISH,
        format!("{NAME}:republish:{now_ms}"),
        String::new(),
        OPEN_DEADLINE_MS,
    ))
}

/// Each live review past the stale age, with its line.
fn stale<'a>(
    cfg: &'a Config,
    snap: &'a Snapshot,
    now: u64,
) -> impl Iterator<Item = (u32, String)> + 'a {
    snap.reviews
        .iter()
        .filter(|r| live(r))
        .filter_map(move |r| {
            let age = now.saturating_sub(r.staged_at / 1000);
            (age > cfg.stale_days * DAY).then(|| {
                (
                    r.number,
                    format!("CR {:03} open {} days", r.number, age / DAY),
                )
            })
        })
}

/// The first moment after `now_ms` at which the snapshot changes what the row does: the next review
/// falling due, or a live review going stale.
fn due_at(cfg: &Config, snap: &Snapshot, now_ms: u64) -> Option<u64> {
    let open = snap
        .blocker
        .is_none()
        .then_some(snap.due_at.saturating_mul(1000));
    let stale = snap.reviews.iter().filter(|r| live(r)).map(|r| {
        r.staged_at
            .saturating_add((cfg.stale_days * DAY + 1) * 1000)
    });
    open.into_iter()
        .chain(stale)
        .filter(|at| *at > now_ms)
        .min()
}

/// What the topics hold after a look: the stale reviews, a failed open while the next review is
/// still owed, and a failed republish while a review is still open.
fn standing(cfg: &Config, watch: &Watching, snap: &Snapshot, now: u64) -> Vec<Standing> {
    let owed = snap.blocker.is_none() && now >= snap.due_at;
    let failed = watch
        .held
        .iter()
        .filter(|h| {
            owed && h.id.starts_with(OPEN_FAILED)
                || any_open(snap) && h.id.starts_with(REPUBLISH_FAILED)
        })
        .cloned();
    stale(cfg, snap, now)
        .map(|(n, line)| watch.kept(&format!("stale/{n}"), &format!("cr-{n:03}"), || line))
        .chain(failed)
        .collect()
}

/// What the topics hold after an act ended: `failure` replaces whatever `kind` last said.
fn after_act(watch: &Watching, kind: &str, failure: Option<(&str, &str)>) -> Vec<Standing> {
    let mut held: Vec<Standing> = watch
        .held
        .iter()
        .filter(|h| !h.id.starts_with(kind))
        .cloned()
        .collect();
    held.extend(
        failure.map(|(why, line)| {
            watch.kept(&digest_id(kind, why), "all", || line.to_string())
        }),
    );
    held
}

/// `cr open`'s first line is `<NNN> <unit>`.
fn staged_line(out: &str) -> String {
    let number = out.split_whitespace().next().unwrap_or("???");
    format!("CR {number} staged (scheduled): seal with cr seal --review {number}")
}

fn request(name: &str, key: String, input: String, deadline_ms: u64) -> Request {
    Request {
        name: name.to_string(),
        key,
        input,
        deadline_ms,
    }
}

fn unchanged(carry: &Carry) -> Decision<Carry> {
    Decision {
        effects: vec![],
        carry: carry.clone(),
        next_wake_ms: None,
    }
}

impl Decide {
    fn looked(&self, input: &Input<'_, Carry, Config>, snap: &Snapshot) -> Decision<Carry> {
        let (carry, cfg, now_ms) = (input.carried, input.config, input.now_ms);
        let now = now_ms / 1000;
        let (mut next, open) = opens(carry, snap, now);
        let change = next
            .watch
            .pass(NAME, standing(cfg, &carry.watch, snap, now), now_ms);
        let mut effects = vec![];
        if open {
            effects.push(Effect::Request(request(
                OPEN,
                format!("{NAME}:open:{}", snap.due_at),
                String::new(),
                OPEN_DEADLINE_MS,
            )));
        }
        if next.landed && !next.republishing {
            next.landed = false;
            if any_open(snap) {
                next.republishing = true;
                effects.push(republish(now_ms));
            }
        }
        effects.extend(change.map(Effect::Publish));
        Decision {
            effects,
            carry: next,
            next_wake_ms: due_at(cfg, snap, now_ms),
        }
    }

    fn republished(
        &self,
        input: &Input<'_, Carry, Config>,
        outcome: &Outcome,
    ) -> Decision<Carry> {
        let (carry, now_ms) = (input.carried, input.now_ms);
        let mut next = Carry {
            republishing: false,
            ..carry.clone()
        };
        let why = match outcome {
            Outcome::Succeeded(_) => None,
            Outcome::Failed(why) => Some(why.trim()),
            Outcome::TimedOut {
                lost_at_restart: false,
            } => Some("timed out"),
            // It never ran to an answer, so the landing is still unchecked.
            Outcome::TimedOut { .. } | Outcome::Shadowed => {
                next.landed = true;
                return Decision {
                    effects: vec![],
                    carry: next,
                    next_wake_ms: None,
                };
            }
        };
        let line = why.map(|w| format!("cr republish failed: {w}"));
        let change = next.watch.pass(
            NAME,
            after_act(&carry.watch, REPUBLISH_FAILED, why.zip(line.as_deref())),
            now_ms,
        );
        let mut effects: Vec<Effect> = change.map(Effect::Publish).into_iter().collect();
        // A landing that arrived while this one ran may be newer than what it read.
        if next.landed {
            next.landed = false;
            next.republishing = true;
            effects.push(republish(now_ms));
        }
        Decision {
            effects,
            carry: next,
            next_wake_ms: None,
        }
    }

    fn opened(&self, input: &Input<'_, Carry, Config>, outcome: &Outcome) -> Decision<Carry> {
        let (carry, now_ms) = (input.carried, input.now_ms);
        if let Outcome::Succeeded(out) = outcome {
            let mut next = carry.clone();
            next.failures = 0;
            let change = next
                .watch
                .pass(NAME, after_act(&carry.watch, OPEN_FAILED, None), now_ms);
            let mut effects = vec![Effect::Publish(report(NAME, &staged_line(out), now_ms))];
            effects.extend(change.map(Effect::Publish));
            return Decision {
                effects,
                carry: next,
                next_wake_ms: None,
            };
        }
        let why = match outcome {
            Outcome::Failed(why) => why.trim(),
            _ => "timed out",
        };
        let line = format!("cr open --count 1 --scheduled failed: {why}");
        let mut retry = Carry {
            requested: None,
            failures: carry.failures.saturating_add(1),
            ..carry.clone()
        };
        let change = retry
            .watch
            .pass(
            NAME,
            after_act(&carry.watch, OPEN_FAILED, Some((why, &line))),
            now_ms,
        );
        Decision {
            effects: change.map(Effect::Publish).into_iter().collect(),
            carry: retry,
            next_wake_ms: (carry.failures < OPEN_RETRIES)
                .then(|| now_ms + (input.config.interval_ms << carry.failures)),
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const WATCHES: &'static [Watch] = &[Watch::UnderTo(Root::Run, "cr", 1)];
    const TOPICS: &'static [&'static str] = &["ref/@land"];

    fn min_gap_ms(config: &Config) -> u64 {
        config.interval_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            interval_ms: values.positive::<u64>(INTERVAL_KEY)? * 1000,
            stale_days: values.positive(STALE_KEY)?,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        let Event::Answered { asked, outcome } = input.event else {
            let mut next = carry.clone();
            next.landed |= a_ref_moved(input.delivered);
            return Decision {
                effects: vec![Effect::Probe(request(
                    OBSERVE,
                    String::new(),
                    conditions::asked_with(
                        serde_json::to_value(&next).unwrap_or_default(),
                        NAME,
                        &carry.watch.published,
                    ),
                    OBSERVE_DEADLINE_MS,
                ))],
                carry: next,
                next_wake_ms: None,
            };
        };
        match (asked.name.as_str(), outcome) {
            (
                PUBLISH,
                Outcome::TimedOut {
                    lost_at_restart: true,
                },
            ) => {
                let again = serde_json::from_str(&asked.input)
                    .ok()
                    .and_then(|lost| resend(&lost, &carry.watch.published));
                Decision {
                    effects: again.map(Effect::Publish).into_iter().collect(),
                    ..unchanged(carry)
                }
            }
            (OBSERVE, Outcome::Succeeded(body)) => match serde_json::from_str::<Snapshot>(body) {
                Ok(snap) => self.looked(input, &snap),
                Err(_) => unchanged(carry),
            },
            (OPEN, outcome) => self.opened(input, outcome),
            (REPUBLISH, outcome) => self.republished(input, outcome),
            _ => unchanged(carry),
        }
    }
}

#[cfg(test)]
mod tests;
