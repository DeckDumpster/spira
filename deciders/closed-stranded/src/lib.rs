//! CLOSED STRANDED: a branch of a closed bead left unreaped at least `SPIRA_CLOSED_STRANDED_WARN_H` hours. Raises an alarm while the oldest closed-bead branch not reaped is at least the warning age, clears it when the oldest is younger.

use decider::Ask;
use tower_readings::alarm::{self, Escalates};
use tower_readings::escalate::{self, Who};
use tower_readings::{fact, Finding, SweepData};

pub const NAME: &str = "closed-stranded";

pub struct Rule;

impl alarm::Rule for Rule {
    const NAME: &'static str = NAME;
    const FACT: &'static str = fact::COUNTERS;
    const ASKS: &'static [Ask] = &[Ask::Published {
        fact: fact::COUNTERS,
    }];

    fn findings(d: &SweepData, who: &Who) -> Vec<Finding> {
        escalate::closed_stranded(d, who)
    }

    fn ended(d: &SweepData, reference: &str) -> bool {
        escalate::closed_stranded_ended(d, reference)
    }
}

pub type Decide = Escalates<Rule>;

#[cfg(test)]
mod tests {
    use super::*;
    use tower_readings::testing::*;
    use tower_readings::alarm::{Carry, REMIND_S};
    

fn env(mut d: SweepData, pairs: &[(&str, &str)]) -> SweepData {
    for (k, v) in pairs {
        d.env.set(*k, *v);
    }
    d
}

    fn wake_at(d: &SweepData, carried: &Carry, now_ms: u64) -> decider::Decision<Carry> {
        turn(&Decide::default(), fact::COUNTERS, d, carried, now_ms)
    }

    #[test_id(tk20c9o)]
    #[test]
    fn it_raises_one_alarm_at_its_threshold_and_none_one_step_below() {
        let at = wake_at(&env(readings(NOW_MS), &[("SP_CLOSED_STRANDED_OLDEST_H", "48")]), &Carry::default(), NOW_MS);
        assert_eq!(alarms(&at).len(), 1, "{:?}", at.effects);
        let below = wake_at(&env(readings(NOW_MS), &[("SP_CLOSED_STRANDED_OLDEST_H", "47")]), &Carry::default(), NOW_MS);
        assert!(alarms(&below).is_empty(), "{:?}", below.effects);
    }

    #[test_id(tvuurr3)]
    #[test]
    fn it_files_the_alarm_under_the_configured_database_and_repository() {
        let at = wake_at(&env(readings(NOW_MS), &[("SP_CLOSED_STRANDED_OLDEST_H", "48")]), &Carry::default(), NOW_MS);
        let f = &alarms(&at)[0];
        assert_eq!((f.db.as_str(), f.repo.as_str()), ("db-under-test", "repo-under-test"));
    }

    #[test_id(tjyjivu)]
    #[test]
    fn it_clears_the_held_alarm_once_the_reading_returns_below_its_threshold() {
        let raised = wake_at(&env(readings(NOW_MS), &[("SP_CLOSED_STRANDED_OLDEST_H", "48")]), &Carry::default(), NOW_MS);
        let mut over = env(readings(NOW_MS), &[("SP_CLOSED_STRANDED_OLDEST_H", "47")]);
        over.held = vec!["incident:hel-closed-stranded".to_string()];
        let later = wake_at(&over, &raised.carry, NOW_MS + 60_000);
        assert_eq!(clears(&later), over.held, "{:?}", later.effects);
        assert!(alarms(&later).is_empty());
    }

    #[test_id(t6b9jrk)]
    #[test]
    fn it_does_not_clear_while_the_reading_is_still_over() {
        let mut still = env(readings(NOW_MS), &[("SP_CLOSED_STRANDED_OLDEST_H", "48")]);
        still.held = vec!["incident:hel-closed-stranded".to_string()];
        let got = wake_at(&still, &Carry::default(), NOW_MS);
        assert!(clears(&got).is_empty(), "{:?}", got.effects);
    }

    #[test_id(tihypv0)]
    #[test]
    fn it_reminds_once_in_twenty_four_hours() {
        let first = wake_at(&env(readings(NOW_MS), &[("SP_CLOSED_STRANDED_OLDEST_H", "48")]), &Carry::default(), NOW_MS);
        let held = wake_at(&env(readings(NOW_MS), &[("SP_CLOSED_STRANDED_OLDEST_H", "48")]), &first.carry, NOW_MS + (REMIND_S - 1) * 1000);
        assert!(alarms(&held).is_empty(), "{:?}", held.effects);
        let remind = wake_at(&env(readings(NOW_MS), &[("SP_CLOSED_STRANDED_OLDEST_H", "48")]), &first.carry, NOW_MS + REMIND_S * 1000);
        assert_eq!(alarms(&remind).len(), 1);
    }

    #[test_id(tfiu41a)]
    #[test]
    fn a_source_reported_down_raises_nothing_and_leaves_what_is_carried() {
        let first = wake_at(&env(readings(NOW_MS), &[("SP_CLOSED_STRANDED_OLDEST_H", "48")]), &Carry::default(), NOW_MS);
        let down = wake(&Decide::default(), Err("source-tower exited"), &first.carry, NOW_MS + 1_000, &config());
        assert!(down.effects.is_empty(), "{:?}", down.effects);
        assert_eq!(down.carry, first.carry);
    }
}
