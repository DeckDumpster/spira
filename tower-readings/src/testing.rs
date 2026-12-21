//! What a decider's unit tests call it with: readings, a time and the fact they arrive as.

use decider::{Decider, Decision, Effect, Event, Facts, Input, Values};
use serde::Serialize;

use crate::data::{Limits, SweepData};
use crate::request;

/// The clock every test reads, in epoch milliseconds.
pub const NOW_MS: u64 = 1_700_000_000_000;

pub fn values() -> Values {
    Values::of([("SPIRA_DB", "db-under-test")])
}

/// Readings at `now_ms` with the thresholds the tests judge them by, and nothing read.
pub fn readings(now_ms: u64) -> SweepData {
    SweepData {
        now: (now_ms / 1000) as i64,
        limits: Limits {
            drain_warn_mins: 15,
            gate_silence_window_s: 3600,
            idle_while_ready_n: 5,
            failed_units_warn_mins: 15,
        },
        failed_units_warn_mins: 15,
        ..SweepData::default()
    }
}

pub fn facts_of(fact: &str, body: &impl Serialize) -> Facts {
    Facts {
        published: [(
            fact.to_string(),
            serde_json::to_string(body).expect("serialises"),
        )]
        .into(),
        ..Facts::default()
    }
}

/// One wake of `decider` with `facts`.
pub fn wake<D: Decider>(
    decider: &D,
    facts: Result<&Facts, &str>,
    carried: &D::State,
    now_ms: u64,
    config: &D::Config,
) -> Decision<D::State> {
    decider.decide(&Input {
        event: &Event::Woke,
        now_ms,
        facts,
        delivered: &[],
        carried,
        config,
    })
}

fn requests<'a, S>(
    decision: &'a Decision<S>,
    name: &'a str,
) -> impl Iterator<Item = &'a decider::Request> {
    decision.effects.iter().filter_map(move |e| match e {
        Effect::Request(r) if r.name == name => Some(r),
        _ => None,
    })
}

/// The references a decision asks to clear.
pub fn clears<S>(decision: &Decision<S>) -> Vec<String> {
    requests(decision, request::CLEAR)
        .map(|r| r.input.clone())
        .collect()
}
