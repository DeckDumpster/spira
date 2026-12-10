//! What a decider's unit tests call it with: readings, a time and the fact they arrive as.

use decider::{Decider, Decision, Effect, Event, Facts, Input, Values};
use serde::Serialize;

use crate::alarm::{Carry, Config, DB, HOME_REPO};
use crate::data::{Limits, SweepData};
use crate::finding::Finding;
use crate::request;

/// The clock every test reads, in epoch milliseconds.
pub const NOW_MS: u64 = 1_700_000_000_000;

pub fn values() -> Values {
    Values::of([(DB, "db-under-test"), (HOME_REPO, "repo-under-test")])
}

pub fn config() -> Config {
    Config::of(&values()).expect("the test values are complete")
}

/// Readings at `now_ms` with the thresholds the tests judge them by, and nothing read.
pub fn readings(now_ms: u64) -> SweepData {
    SweepData {
        now: (now_ms / 1000) as i64,
        limits: Limits {
            unsent_warn_h: 24,
            closed_stranded_warn_h: 48,
            drain_warn_mins: 15,
            gate_silence_window_s: 3600,
            gate_deadline_s: 3000,
            idle_while_ready_n: 5,
            failed_units_warn_mins: 15,
            spira_run: "run-under-test".into(),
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

/// One wake of the escalation `decider` over `data` published as `fact`.
pub fn turn<D: Decider<State = Carry, Config = Config>>(
    decider: &D,
    fact: &str,
    data: &SweepData,
    carried: &Carry,
    now_ms: u64,
) -> Decision<Carry> {
    wake(
        decider,
        Ok(&facts_of(fact, data)),
        carried,
        now_ms,
        &config(),
    )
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

/// The alarms a decision asks for.
pub fn alarms<S>(decision: &Decision<S>) -> Vec<Finding> {
    requests(decision, request::ALARM)
        .map(|r| serde_json::from_str(&r.input).expect("an alarm carries a finding"))
        .collect()
}

/// The references a decision asks to clear.
pub fn clears<S>(decision: &Decision<S>) -> Vec<String> {
    requests(decision, request::CLEAR)
        .map(|r| r.input.clone())
        .collect()
}
