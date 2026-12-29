//! Which held alarms have ended with no detector to say so: a quiet one past its reminder
//! interval, and a failed unit's once a later run of it has ended in success.

use runtime::units::{Exit, UnitFacts, UnitHandle, UnitState, Units};

use crate::alarm::{self, Standing, ENDS_WHEN_QUIET, REMINDER_S};
use crate::intake::UNIT_DETECTOR;

/// How soon a unit's alarm that still stands is looked at again.
pub const UNIT_RECHECK_S: i64 = 1_800;

/// The references that have ended by `now`, and when the ones still standing are next judged, in
/// epoch seconds.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Ended {
    pub references: Vec<String>,
    pub next: Vec<i64>,
}

pub fn ended(state: &str, now: i64, units: &dyn Units) -> Ended {
    let mut out = Ended::default();
    for a in alarm::standing(state) {
        match a.ends.as_str() {
            ENDS_WHEN_QUIET if now - a.seen >= REMINDER_S => out.references.push(a.reference),
            ENDS_WHEN_QUIET => out.next.push(a.seen + REMINDER_S),
            UNIT_DETECTOR => match recovered(&a, units) {
                Ok(true) => out.references.push(a.reference),
                Ok(false) => out.next.push(now + UNIT_RECHECK_S),
                Err(why) => {
                    eprintln!("incident: {} cannot be judged ended: {why}", a.reference);
                    out.next.push(now + UNIT_RECHECK_S);
                }
            },
            _ => {}
        }
    }
    out
}

fn recovered(a: &Standing, units: &dyn Units) -> Result<bool, String> {
    let unit = a
        .reference
        .strip_prefix("incident:")
        .ok_or("no unit in the reference")?;
    let facts = units
        .facts(&UnitHandle::named(unit))
        .map_err(|e| format!("units: {e}"));
    let raised = u64::try_from(a.seen).map_err(|_| "raised before the epoch")?;
    unit_clearing(unit, facts, raised * 1000).map(|c| c.is_some())
}

/// What a failed unit's alarm reads as ended: the unit's latest run ended in success after it was
/// raised. A unit merely not failed, or not run since, has not.
pub fn unit_clearing(
    unit: &str,
    facts: Result<UnitFacts, String>,
    raised_at_ms: u64,
) -> Result<Option<String>, String> {
    let f = facts?;
    Ok(match (f.exit, f.since_ms) {
        (Some(Exit::Code(0)), Some(at)) if f.state == UnitState::Inactive && at > raised_at_ms => {
            Some(format!(
                "{unit}'s latest run ended in success at {}",
                crate::run::iso_now_public((at / 1000) as i64)
            ))
        }
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use runtime::ports::VirtualClock;
    use runtime::units::ScriptedUnits;

    use super::*;

    const RAISED: i64 = 1_000_000;

    fn facts(state: UnitState, exit: Option<Exit>, at_s: i64) -> Result<UnitFacts, String> {
        Ok(UnitFacts {
            state,
            exit,
            since_ms: Some((at_s * 1000) as u64),
            ..UnitFacts::absent()
        })
    }

    #[test_id(tmazqxf)]
    #[test]
    fn only_a_later_run_that_ended_in_success_ends_a_units_alarm() {
        let raised = (RAISED * 1000) as u64;
        for (state, exit, at) in [
            (UnitState::Inactive, Some(Exit::Code(1)), RAISED - 5),
            (UnitState::Inactive, Some(Exit::Code(0)), RAISED - 5),
            (UnitState::Failed, Some(Exit::Code(0)), RAISED + 5),
            (UnitState::Active, Some(Exit::Code(0)), RAISED + 5),
            (UnitState::Inactive, Some(Exit::Code(1)), RAISED + 5),
        ] {
            assert_eq!(
                unit_clearing("u.service", facts(state, exit, at), raised),
                Ok(None),
                "{state:?} {exit:?} {at}"
            );
        }
        let cleared = unit_clearing(
            "u.service",
            facts(UnitState::Inactive, Some(Exit::Code(0)), RAISED + 5),
            raised,
        )
        .unwrap()
        .unwrap();
        assert!(
            cleared.starts_with("u.service's latest run ended in success at "),
            "{cleared}"
        );
        assert!(
            unit_clearing("u.service", Err("bus down".into()), raised).is_err(),
            "no facts is no clear"
        );
    }

    fn state(reference: &str, ends: &str) -> String {
        format!("{reference}\t{RAISED}\t{RAISED}\tt\t0\t{RAISED}\t0\t{ends}\n")
    }

    fn units(exit: i32, at_s: i64) -> ScriptedUnits {
        let units = ScriptedUnits::new(Arc::new(VirtualClock::new(0)));
        units.install(
            "u.service",
            facts(UnitState::Inactive, Some(Exit::Code(exit)), at_s).unwrap(),
        );
        units
    }

    #[test_id(teuj9d2)]
    #[test]
    fn a_quiet_alarm_ends_after_the_reminder_interval_and_is_kept_while_it_recurs() {
        let held = state("incident:x", ENDS_WHEN_QUIET);
        let none = units(0, RAISED);
        let at = |now| ended(&held, now, &none);
        assert_eq!(
            at(RAISED + REMINDER_S - 1),
            Ended {
                references: vec![],
                next: vec![RAISED + REMINDER_S]
            }
        );
        assert_eq!(at(RAISED + REMINDER_S).references, ["incident:x"]);
        let recurred = format!(
            "incident:x\t{RAISED}\t{RAISED}\tt\t1\t{}\t0\t{ENDS_WHEN_QUIET}\n",
            RAISED + REMINDER_S - 1
        );
        assert!(ended(&recurred, RAISED + REMINDER_S, &none)
            .references
            .is_empty());
    }

    #[test_id(t7rgb7n)]
    #[test]
    fn a_units_alarm_is_judged_on_its_units_run_and_a_detectors_own_alarm_is_not_judged() {
        let held = state("incident:u.service", UNIT_DETECTOR);
        let failed = ended(&held, RAISED + 10, &units(1, RAISED + 5));
        assert_eq!(failed.references, Vec::<String>::new());
        assert_eq!(failed.next, [RAISED + 10 + UNIT_RECHECK_S]);
        assert_eq!(
            ended(&held, RAISED + 10, &units(0, RAISED + 5)).references,
            ["incident:u.service"]
        );
        let other = state("incident:u.service", "landing-stall");
        assert_eq!(
            ended(&other, RAISED + REMINDER_S * 9, &units(0, RAISED + 5)),
            Ended::default()
        );
    }
}
