//! DRAIN: a drain that has stood at least `drain_warn_mins` minutes. Raises an alarm while the world has been draining for the warning time, clears it once the drain is lifted, and runs the drain check each sweep that finds it draining.

use tower_readings::request;
use decider::Effect;
use decider::Ask;
use tower_readings::alarm::{self, Escalates};
use tower_readings::escalate::{self, Who};
use tower_readings::{fact, Finding, SweepData};

pub const NAME: &str = "drain";

pub struct Rule;

impl alarm::Rule for Rule {
    const NAME: &'static str = NAME;
    const FACT: &'static str = fact::DRAIN;
    const ASKS: &'static [Ask] = &[Ask::Published {
        fact: fact::DRAIN,
    }];

    fn findings(d: &SweepData, who: &Who) -> Vec<Finding> {
        escalate::drain(d, who)
    }

    fn ended(d: &SweepData, reference: &str) -> bool {
        escalate::drain_ended(d, reference)
    }

    fn also(d: &SweepData, owner: &str, now_ms: u64) -> Vec<Effect> {
        if !d.draining() {
            return vec![];
        }
        vec![alarm::request(
            request::DRAIN_CHECK,
            format!("{owner}:drain-check:{now_ms}"),
            String::new(),
        )]
    }
}

pub type Decide = Escalates<Rule>;

#[cfg(test)]
mod tests {
    use super::*;
    use tower_readings::testing::*;
    use tower_readings::alarm::{Carry, REMIND_S};
    use tower_readings::Drain;

    fn wake_at(d: &SweepData, carried: &Carry, now_ms: u64) -> decider::Decision<Carry> {
        turn(&Decide::default(), fact::DRAIN, d, carried, now_ms)
    }

    #[test_id(t1cgx4y)]
    #[test]
    fn it_raises_one_alarm_at_its_threshold_and_none_one_step_below() {
        let at = wake_at(&SweepData { drain: Drain::Draining { since: "since".into(), mins: Some(15) }, ..readings(NOW_MS) }, &Carry::default(), NOW_MS);
        assert_eq!(alarms(&at).len(), 1, "{:?}", at.effects);
        let below = wake_at(&SweepData { drain: Drain::Draining { since: "since".into(), mins: Some(14) }, ..readings(NOW_MS) }, &Carry::default(), NOW_MS);
        assert!(alarms(&below).is_empty(), "{:?}", below.effects);
    }

    #[test_id(t6j111l)]
    #[test]
    fn it_files_the_alarm_under_the_configured_database_and_repository() {
        let at = wake_at(&SweepData { drain: Drain::Draining { since: "since".into(), mins: Some(15) }, ..readings(NOW_MS) }, &Carry::default(), NOW_MS);
        let f = &alarms(&at)[0];
        assert_eq!((f.db.as_str(), f.repo.as_str()), ("db-under-test", "repo-under-test"));
    }

    #[test_id(tdm0p4c)]
    #[test]
    fn it_clears_the_held_alarm_once_the_reading_returns_below_its_threshold() {
        let raised = wake_at(&SweepData { drain: Drain::Draining { since: "since".into(), mins: Some(15) }, ..readings(NOW_MS) }, &Carry::default(), NOW_MS);
        let mut over = readings(NOW_MS);
        over.held = vec![format!("incident:{}", escalate::DRAINING)];
        let later = wake_at(&over, &raised.carry, NOW_MS + 60_000);
        assert_eq!(clears(&later), over.held, "{:?}", later.effects);
        assert!(alarms(&later).is_empty());
    }

    #[test_id(tbvn2mt)]
    #[test]
    fn it_does_not_clear_while_the_reading_is_still_over() {
        let mut still = SweepData { drain: Drain::Draining { since: "since".into(), mins: Some(15) }, ..readings(NOW_MS) };
        still.held = vec![format!("incident:{}", escalate::DRAINING)];
        let got = wake_at(&still, &Carry::default(), NOW_MS);
        assert!(clears(&got).is_empty(), "{:?}", got.effects);
    }

    #[test_id(tkpfr3t)]
    #[test]
    fn it_reminds_once_in_twenty_four_hours() {
        let first = wake_at(&SweepData { drain: Drain::Draining { since: "since".into(), mins: Some(15) }, ..readings(NOW_MS) }, &Carry::default(), NOW_MS);
        let held = wake_at(&SweepData { drain: Drain::Draining { since: "since".into(), mins: Some(15) }, ..readings(NOW_MS) }, &first.carry, NOW_MS + (REMIND_S - 1) * 1000);
        assert!(alarms(&held).is_empty(), "{:?}", held.effects);
        let remind = wake_at(&SweepData { drain: Drain::Draining { since: "since".into(), mins: Some(15) }, ..readings(NOW_MS) }, &first.carry, NOW_MS + REMIND_S * 1000);
        assert_eq!(alarms(&remind).len(), 1);
    }

    #[test_id(tp2o79l)]
    #[test]
    fn a_source_reported_down_raises_nothing_and_leaves_what_is_carried() {
        let first = wake_at(&SweepData { drain: Drain::Draining { since: "since".into(), mins: Some(15) }, ..readings(NOW_MS) }, &Carry::default(), NOW_MS);
        let down = wake(&Decide::default(), Err("source-tower exited"), &first.carry, NOW_MS + 1_000, &config());
        assert!(down.effects.is_empty(), "{:?}", down.effects);
        assert_eq!(down.carry, first.carry);
    }
}
