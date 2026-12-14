//! FAILED UNIT: a unit whose failed run has stood past the warning age, alarmed once for the run
//! and again once in the reminder window while it stands. It also clears the held alarms that have
//! ended with no detector to say so.

use std::collections::{BTreeMap, BTreeSet};

use decider::{Ask, Decider, Decision, Effect, Event, Input, Values};
use serde::{Deserialize, Serialize};
use tower_readings::alarm::{self, Config, CADENCE_MS};
use tower_readings::escalate::{failed_unit_ended, failed_unit_finding};
use tower_readings::failed::{decide, StateRow};
use tower_readings::{fact, SweepData};

pub const NAME: &str = "failed-unit";

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

/// The second a run was first seen failing, and which run it was.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    pub first_seen: u64,
    pub invocation: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub rows: BTreeMap<String, Row>,
    pub escalated: BTreeSet<String>,
    pub alarms: alarm::Carry,
}

/// When a run not yet escalated reaches its warning age, or an alarm's window ends, in epoch
/// seconds past `now_ms`.
fn next_wake_ms(carry: &Carry, d: &SweepData, now_ms: u64) -> Option<u64> {
    let warn = u64::try_from(d.limits.failed_units_warn_mins).unwrap_or(0) * 60;
    let ages: Vec<u64> = carry
        .rows
        .iter()
        .filter(|(u, _)| !carry.escalated.contains(*u))
        .map(|(_, r)| r.first_seen.saturating_add(warn))
        .collect();
    alarm::next_wake_ms(&carry.alarms, d, now_ms, &ages)
}

impl Decide {
    fn pass(&self, config: &Config, carried: &Carry, d: &SweepData, now_ms: u64) -> Decision<Carry> {
        let now = now_ms / 1000;
        let mut carry = carried.clone();
        let who = config.who();
        let mut findings = vec![];
        let mut effects: Vec<Effect> = vec![];
        for reference in d
            .held
            .iter()
            .filter(|r| failed_unit_ended(d, r) || d.ended.contains(r))
        {
            effects.push(alarm::request(
                tower_readings::request::CLEAR,
                format!("{NAME}:clear:{reference}:{now_ms}"),
                reference.clone(),
            ));
            carry.alarms.forget(reference);
        }
        if let Some(units) = &d.failed_units {
            let (mut rows, mut escalated) = (BTreeMap::new(), BTreeSet::new());
            for unit in units {
                let prev = carried.rows.get(unit).map(|r| StateRow {
                    unit: unit.clone(),
                    first_seen: r.first_seen as i64,
                    escalated: carried.escalated.contains(unit),
                    invocation: r.invocation.clone(),
                });
                let invocation = d.failed_invocations.get(unit).map_or("", String::as_str);
                let (row, decided) = decide(
                    now as i64,
                    unit,
                    invocation,
                    prev.as_ref(),
                    d.limits.failed_units_warn_mins,
                );
                if decided || row.escalated {
                    findings.push(failed_unit_finding(
                        &who,
                        unit,
                        &row.invocation,
                        row.first_seen,
                        now as i64,
                    ));
                }
                if row.escalated {
                    escalated.insert(unit.clone());
                }
                rows.insert(
                    unit.clone(),
                    Row {
                        first_seen: u64::try_from(row.first_seen).unwrap_or(0),
                        invocation: row.invocation,
                    },
                );
            }
            carry.rows = rows;
            carry.escalated = escalated;
        }
        let raised = alarm::raise_and_clear(&mut carry.alarms, NAME, d, now_ms, &findings, |_, _| false);
        effects.extend(raised);
        let wake = next_wake_ms(&carry, d, now_ms);
        Decision {
            effects,
            carry,
            next_wake_ms: wake,
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const UNITS: &'static [&'static str] = &["*"];
    /// The alarm state file too, so a newly held alarm arms the wake that judges its end.
    const WATCHES: &'static [decider::Watch] = &[
        alarm::WORLD[0],
        alarm::WORLD[1],
        decider::Watch::File(decider::Root::Run, "incident-alarms.tsv"),
    ];

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Config::of(values)
    }

    fn declares(&self) -> &[Ask] {
        &[Ask::Published {
            fact: fact::FAILED_UNITS,
        }]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let quiet = || Decision {
            effects: vec![],
            carry: input.carried.clone(),
            next_wake_ms: None,
        };
        match input.event {
            Event::Woke => match alarm::read_fact(&input.facts, fact::FAILED_UNITS) {
                Some(d) if !d.halted() => self.pass(input.config, input.carried, &d, input.now_ms),
                _ => quiet(),
            },
            Event::Answered { .. } | Event::Heard { .. } => quiet(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tower_readings::alarm::REMIND_S;
    use tower_readings::testing::*;

    const WARN_S: u64 = 15 * 60;
    const T0: u64 = NOW_MS;

    fn down(unit: &str, invocation: &str) -> SweepData {
        SweepData {
            failed_units: Some(vec![unit.into()]),
            failed_invocations: [(unit.to_string(), invocation.to_string())].into(),
            ..readings(T0)
        }
    }

    fn at(secs_after: u64) -> u64 {
        T0 + secs_after * 1000
    }

    fn wake_at(d: &SweepData, carried: &Carry, now_ms: u64) -> Decision<Carry> {
        wake(&Decide, Ok(&facts_of(fact::FAILED_UNITS, d)), carried, now_ms, &config())
    }

    #[test_id(tomvc5x)]
    #[test]
    fn a_failed_run_is_alarmed_once_it_has_stood_the_warning_age_and_not_one_second_before() {
        let first = wake_at(&down("u.service", "i1"), &Carry::default(), at(0));
        assert!(alarms(&first).is_empty());
        let before = wake_at(&down("u.service", "i1"), &first.carry, at(WARN_S - 60));
        assert!(alarms(&before).is_empty(), "{:?}", before.effects);
        let due = wake_at(&down("u.service", "i1"), &before.carry, at(WARN_S));
        let found = alarms(&due);
        assert_eq!(found.len(), 1, "{:?}", due.effects);
        assert_eq!(found[0].reference.as_deref(), Some("incident:failed-unit-u.service"));
        assert_eq!(found[0].cause.as_deref(), Some("failed-unit"));
    }

    #[test_id(tzfd4ky)]
    #[test]
    fn a_held_alarm_the_sweep_found_ended_is_cleared_and_no_other() {
        let mut d = SweepData {
            failed_units: Some(vec![]),
            ..readings(T0)
        };
        d.held = vec!["incident:u.service".into(), "incident:other".into()];
        d.ended = vec!["incident:u.service".into()];
        let got = wake_at(&d, &Carry::default(), at(0));
        assert_eq!(clears(&got), ["incident:u.service"]);
    }

    #[test_id(tkifx7e)]
    #[test]
    fn a_unit_that_recovers_has_its_alarm_cleared_and_its_clock_dropped() {
        let first = wake_at(&down("u.service", "i1"), &Carry::default(), at(0));
        let due = wake_at(&down("u.service", "i1"), &first.carry, at(WARN_S));
        let mut healthy = SweepData {
            failed_units: Some(vec![]),
            ..readings(T0)
        };
        healthy.held = vec!["incident:failed-unit-u.service".into()];
        let back = wake_at(&healthy, &due.carry, at(WARN_S + 60));
        assert_eq!(clears(&back), healthy.held);
        assert!(back.carry.rows.is_empty() && back.carry.escalated.is_empty());
        assert!(back.carry.alarms.alarmed.is_empty());
    }

    #[test_id(tw81drk)]
    #[test]
    fn a_new_run_of_the_same_unit_starts_its_own_clock() {
        let first = wake_at(&down("u.service", "i1"), &Carry::default(), at(0));
        let again = wake_at(&down("u.service", "i2"), &first.carry, at(WARN_S));
        assert!(alarms(&again).is_empty(), "{:?}", again.effects);
        assert_eq!(again.carry.rows["u.service"].first_seen, T0 / 1000 + WARN_S);
    }

    #[test_id(t6yf6ym)]
    #[test]
    fn it_reminds_once_in_twenty_four_hours_while_the_unit_stands() {
        let first = wake_at(&down("u.service", "i1"), &Carry::default(), at(0));
        let due = wake_at(&down("u.service", "i1"), &first.carry, at(WARN_S));
        let soon = wake_at(&down("u.service", "i1"), &due.carry, at(WARN_S + REMIND_S - 1));
        assert!(alarms(&soon).is_empty(), "{:?}", soon.effects);
        let remind = wake_at(&down("u.service", "i1"), &due.carry, at(WARN_S + REMIND_S));
        assert_eq!(alarms(&remind).len(), 1);
    }

    #[test_id(tyrsb0x)]
    #[test]
    fn a_unit_list_that_could_not_be_read_neither_raises_nor_clears_nor_forgets() {
        let first = wake_at(&down("u.service", "i1"), &Carry::default(), at(0));
        let mut unread = SweepData {
            failed_units: None,
            ..readings(T0)
        };
        unread.held = vec!["incident:failed-unit-u.service".into()];
        let got = wake_at(&unread, &first.carry, at(WARN_S));
        assert!(got.effects.is_empty(), "{:?}", got.effects);
        assert_eq!(got.carry.rows, first.carry.rows);
    }

    #[test_id(t4itg9q)]
    #[test]
    fn a_source_reported_down_raises_nothing_and_leaves_what_is_carried() {
        let first = wake_at(&down("u.service", "i1"), &Carry::default(), at(0));
        let got = wake(&Decide, Err("source-tower exited"), &first.carry, at(WARN_S), &config());
        assert!(got.effects.is_empty());
        assert_eq!(got.carry, first.carry);
    }

    #[test_id(tsmqeuy)]
    #[test]
    fn the_decider_wakes_when_the_run_reaches_its_warning_age() {
        let first = wake_at(&down("u.service", "i1"), &Carry::default(), at(0));
        assert_eq!(first.next_wake_ms, Some(at(WARN_S)));
    }
}
