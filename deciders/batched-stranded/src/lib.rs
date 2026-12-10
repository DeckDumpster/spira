//! BATCHED STRANDED: a BATCHED branch the lifecycle record still holds IN_DELIVERY but no open batch names. Raises an alarm while a branch the cockpit counts as stranded is still IN_DELIVERY on the lifecycle record, clears it when none is counted.

use decider::Ask;
use tower_readings::alarm::{self, Escalates};
use tower_readings::escalate::{self, Who};
use tower_readings::{fact, Finding, SweepData};

pub const NAME: &str = "batched-stranded";

pub struct Rule;

impl alarm::Rule for Rule {
    const NAME: &'static str = NAME;
    const FACT: &'static str = fact::STRANDED;
    const ASKS: &'static [Ask] = &[Ask::Published {
        fact: fact::STRANDED,
    }];

    fn findings(d: &SweepData, who: &Who) -> Vec<Finding> {
        escalate::batched_stranded(d, who)
    }

    fn ended(d: &SweepData, reference: &str) -> bool {
        escalate::batched_stranded_ended(d, reference)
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
        turn(&Decide::default(), fact::STRANDED, d, carried, now_ms)
    }

    #[test_id(tj52uxc)]
    #[test]
    fn it_raises_one_alarm_at_its_threshold_and_none_one_step_below() {
        let at = wake_at(&SweepData { in_delivery: Some(vec!["sp-a".into()]), ..env(readings(NOW_MS), &[("SP_BATCHED_STRANDED", "1"), ("SP_BATCHED_STRANDED_NAMES", "sp-a")]) }, &Carry::default(), NOW_MS);
        assert_eq!(alarms(&at).len(), 1, "{:?}", at.effects);
        let below = wake_at(&SweepData { in_delivery: Some(vec![]), ..env(readings(NOW_MS), &[("SP_BATCHED_STRANDED", "1"), ("SP_BATCHED_STRANDED_NAMES", "sp-a")]) }, &Carry::default(), NOW_MS);
        assert!(alarms(&below).is_empty(), "{:?}", below.effects);
    }

    #[test_id(td6a9ji)]
    #[test]
    fn it_files_the_alarm_under_the_configured_database_and_repository() {
        let at = wake_at(&SweepData { in_delivery: Some(vec!["sp-a".into()]), ..env(readings(NOW_MS), &[("SP_BATCHED_STRANDED", "1"), ("SP_BATCHED_STRANDED_NAMES", "sp-a")]) }, &Carry::default(), NOW_MS);
        let f = &alarms(&at)[0];
        assert_eq!((f.db.as_str(), f.repo.as_str()), ("db-under-test", "repo-under-test"));
    }

    #[test_id(trw8s90)]
    #[test]
    fn it_clears_the_held_alarm_once_the_reading_returns_below_its_threshold() {
        let raised = wake_at(&SweepData { in_delivery: Some(vec!["sp-a".into()]), ..env(readings(NOW_MS), &[("SP_BATCHED_STRANDED", "1"), ("SP_BATCHED_STRANDED_NAMES", "sp-a")]) }, &Carry::default(), NOW_MS);
        let mut over = env(readings(NOW_MS), &[("SP_BATCHED_STRANDED", "0")]);
        over.held = vec!["incident:hel-batched-stranded".to_string()];
        let later = wake_at(&over, &raised.carry, NOW_MS + 60_000);
        assert_eq!(clears(&later), over.held, "{:?}", later.effects);
        assert!(alarms(&later).is_empty());
    }

    #[test_id(t6xn1z5)]
    #[test]
    fn it_does_not_clear_while_the_reading_is_still_over() {
        let mut still = SweepData { in_delivery: Some(vec!["sp-a".into()]), ..env(readings(NOW_MS), &[("SP_BATCHED_STRANDED", "1"), ("SP_BATCHED_STRANDED_NAMES", "sp-a")]) };
        still.held = vec!["incident:hel-batched-stranded".to_string()];
        let got = wake_at(&still, &Carry::default(), NOW_MS);
        assert!(clears(&got).is_empty(), "{:?}", got.effects);
    }

    #[test_id(t72b3w8)]
    #[test]
    fn it_reminds_once_in_twenty_four_hours() {
        let first = wake_at(&SweepData { in_delivery: Some(vec!["sp-a".into()]), ..env(readings(NOW_MS), &[("SP_BATCHED_STRANDED", "1"), ("SP_BATCHED_STRANDED_NAMES", "sp-a")]) }, &Carry::default(), NOW_MS);
        let held = wake_at(&SweepData { in_delivery: Some(vec!["sp-a".into()]), ..env(readings(NOW_MS), &[("SP_BATCHED_STRANDED", "1"), ("SP_BATCHED_STRANDED_NAMES", "sp-a")]) }, &first.carry, NOW_MS + (REMIND_S - 1) * 1000);
        assert!(alarms(&held).is_empty(), "{:?}", held.effects);
        let remind = wake_at(&SweepData { in_delivery: Some(vec!["sp-a".into()]), ..env(readings(NOW_MS), &[("SP_BATCHED_STRANDED", "1"), ("SP_BATCHED_STRANDED_NAMES", "sp-a")]) }, &first.carry, NOW_MS + REMIND_S * 1000);
        assert_eq!(alarms(&remind).len(), 1);
    }

    #[test_id(tohhnh0)]
    #[test]
    fn a_source_reported_down_raises_nothing_and_leaves_what_is_carried() {
        let first = wake_at(&SweepData { in_delivery: Some(vec!["sp-a".into()]), ..env(readings(NOW_MS), &[("SP_BATCHED_STRANDED", "1"), ("SP_BATCHED_STRANDED_NAMES", "sp-a")]) }, &Carry::default(), NOW_MS);
        let down = wake(&Decide::default(), Err("source-tower exited"), &first.carry, NOW_MS + 1_000, &config());
        assert!(down.effects.is_empty(), "{:?}", down.effects);
        assert_eq!(down.carry, first.carry);
    }
}
