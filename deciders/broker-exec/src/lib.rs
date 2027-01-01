//! What `broker.exec` decides: which of the `work` requests the control store holds to run. A
//! queued request is asked run; a running one the store reads as lost (its runners are gone) is
//! asked cut at once; one whose bound and a grace have passed with no answer
//! recorded (the scheduler restarted while its runner was alive, or the runner was lost) is asked
//! finished as stale. The next wake is the time the earliest running request not yet stale
//! becomes so; a request's arrival wakes it, and nothing polls. Requests the store could not list
//! are read again at the next wake.

use decider::{Arg, Ask, Decider, Decision, Effect, Event, Facts, Input, Request, Values};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const NAME: &str = "broker.exec";
pub const RUN: &str = "broker.exec.run";
pub const EFFECTS: &[&str] = &[RUN];
/// The least time between two turns.
pub const CADENCE_MS: u64 = 1_000;
/// The queued and the running requests, as the decider declares the reads.
pub const QUEUED: &str = "queued";
pub const RUNNING: &str = "running";
/// A running request is stale this long after its bound, so a live runner is never taken for lost.
pub const STALE_GRACE_MS: u64 = 60_000;
/// What a run's deadline allows beyond the verb's bound: the kill grace and the final read.
pub const MARGIN_MS: u64 = 20_000;

/// What `run` takes: one request, and whether it is a stale or a lost running one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    pub id: String,
    pub bound_ms: u64,
    pub stale: bool,
    pub lost: bool,
    pub rerun: bool,
}

impl Job {
    /// The run's key: the request id, `:again` for its second run, then `:lost` or `:stale`.
    pub fn key(&self) -> String {
        let again = if self.rerun { ":again" } else { "" };
        let end = match (self.lost, self.stale) {
            (true, _) => ":lost",
            (_, true) => ":stale",
            _ => "",
        };
        format!("{NAME}:{}{again}{end}", self.id)
    }

    fn run(&self) -> Effect {
        Effect::Request(Request {
            name: RUN.into(),
            key: self.key(),
            input: serde_json::to_string(self).unwrap_or_default(),
            deadline_ms: if self.stale || self.lost {
                MARGIN_MS
            } else {
                self.bound_ms + MARGIN_MS
            },
        })
    }
}

fn list(facts: &Facts, fact: &str) -> Option<Vec<Value>> {
    serde_json::from_str(facts.read(fact).ok()?).ok()
}

fn entry(row: &Value) -> Job {
    Job {
        id: row["id"].as_str().unwrap_or("").to_string(),
        bound_ms: row["bound_ms"].as_u64().unwrap_or(0),
        stale: false,
        lost: false,
        rerun: row["rerun"] == true,
    }
}

/// When a running request becomes stale, epoch milliseconds.
fn stale_at(row: &Value) -> u64 {
    row["started_at"]
        .as_u64()
        .unwrap_or(0)
        .saturating_mul(1000)
        .saturating_add(row["bound_ms"].as_u64().unwrap_or(0))
        .saturating_add(STALE_GRACE_MS)
}

/// One run for each queued request and one for each lost or stale one, and the time the next running
/// request goes stale.
pub fn decide(queued: &[Value], running: &[Value], now_ms: u64) -> (Vec<Effect>, Option<u64>) {
    let runs = queued.iter().map(entry).map(|j| j.run());
    let lost = |r: &&Value| r["lost"] == true;
    let cut = running
        .iter()
        .filter(lost)
        .map(|r| Job { lost: true, ..entry(r) }.run());
    let waiting = || running.iter().filter(|r| !lost(r));
    let stale = waiting()
        .filter(|r| stale_at(r) <= now_ms)
        .map(|r| Job { stale: true, ..entry(r) }.run());
    let next = waiting().map(stale_at).filter(|at| *at > now_ms).min();
    (runs.chain(cut).chain(stale).collect(), next)
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        let state = |state: &str| ["work-request", "list", "--state", state].map(Arg::text).to_vec();
        Decide {
            asks: vec![
                Ask::read(QUEUED, state("queued")),
                Ask::read(RUNNING, state("running")),
            ],
        }
    }
}

impl Decider for Decide {
    /// The turns in a row whose facts could not be read.
    type State = Option<u32>;
    type Config = ();

    fn min_gap_ms(_: &()) -> u64 {
        CADENCE_MS
    }

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Option<u32>, ()>) -> Decision<Option<u32>> {
        if !matches!(input.event, Event::Woke) {
            return Decision {
                effects: vec![],
                carry: *input.carried,
                next_wake_ms: None,
            };
        }
        let listed = input
            .facts
            .ok()
            .and_then(|facts| Some((list(facts, QUEUED)?, list(facts, RUNNING)?)));
        let Some((queued, running)) = listed else {
            let failures = input.carried.unwrap_or(0).saturating_add(1);
            return Decision {
                effects: vec![],
                carry: Some(failures),
                next_wake_ms: decider::retry_at_ms(failures, input.now_ms),
            };
        };
        let (effects, next_wake_ms) = decide(&queued, &running, input.now_ms);
        Decision {
            effects,
            carry: None,
            next_wake_ms,
        }
    }
}

#[cfg(test)]
mod tests;
