//! IDLE WHILE READY: a rune with ready work whose last calls all came back idle. Raises one alarm for each rune that has ready work, no dwarf alive and nothing but idle calls, clears the rune's alarm when the ledger was read and the rune is no longer idle.

use decider::{Root, Watch};
use decider::Ask;
use tower_readings::alarm::{self, Escalates};
use tower_readings::escalate::{self, Who};
use tower_readings::{fact, Finding, SweepData};

pub const NAME: &str = "idle-while-ready";

pub struct Rule;

impl alarm::Rule for Rule {
    const NAME: &'static str = NAME;
    const FACT: &'static str = fact::IDLE;
    const ASKS: &'static [Ask] = &[Ask::Published {
        fact: fact::IDLE,
    }];
    const WATCHES: &'static [Watch] = &[
        Watch::File(Root::Run, "dwarf-ledger.log"),
        alarm::WORLD[0],
        alarm::WORLD[1],
    ];

    fn findings(d: &SweepData, who: &Who) -> Vec<Finding> {
        escalate::idle_while_ready(d, who)
    }

    fn ended(d: &SweepData, reference: &str) -> bool {
        escalate::idle_ended(d, reference)
    }
}

pub type Decide = Escalates<Rule>;

#[cfg(test)]
mod tests {
    use super::*;
    use tower_readings::testing::*;
    use tower_readings::alarm::{Carry, REMIND_S};
    

    fn wake_at(d: &SweepData, carried: &Carry, now_ms: u64) -> decider::Decision<Carry> {
        turn(&Decide::default(), fact::IDLE, d, carried, now_ms)
    }

    #[test_id(t51okef)]
    #[test]
    fn it_raises_one_alarm_at_its_threshold_and_none_one_step_below() {
        let at = wake_at(&SweepData { idle_read: true, idle_while_ready: vec![("rune-a".into(), 2, "idle".into())], ..readings(NOW_MS) }, &Carry::default(), NOW_MS);
        assert_eq!(alarms(&at).len(), 1, "{:?}", at.effects);
        let below = wake_at(&SweepData { idle_read: true, idle_while_ready: vec![], ..readings(NOW_MS) }, &Carry::default(), NOW_MS);
        assert!(alarms(&below).is_empty(), "{:?}", below.effects);
    }

    #[test_id(tzomoa3)]
    #[test]
    fn it_files_the_alarm_under_the_configured_database_and_repository() {
        let at = wake_at(&SweepData { idle_read: true, idle_while_ready: vec![("rune-a".into(), 2, "idle".into())], ..readings(NOW_MS) }, &Carry::default(), NOW_MS);
        let f = &alarms(&at)[0];
        assert_eq!((f.db.as_str(), f.repo.as_str()), ("db-under-test", "repo-under-test"));
    }

    #[test_id(t3x0ceo)]
    #[test]
    fn it_clears_the_held_alarm_once_the_reading_returns_below_its_threshold() {
        let raised = wake_at(&SweepData { idle_read: true, idle_while_ready: vec![("rune-a".into(), 2, "idle".into())], ..readings(NOW_MS) }, &Carry::default(), NOW_MS);
        let mut over = SweepData { idle_read: true, idle_while_ready: vec![], ..readings(NOW_MS) };
        over.held = vec!["incident:idle-while-ready:rune-a".to_string()];
        let later = wake_at(&over, &raised.carry, NOW_MS + 60_000);
        assert_eq!(clears(&later), over.held, "{:?}", later.effects);
        assert!(alarms(&later).is_empty());
    }

    #[test_id(tixh7jk)]
    #[test]
    fn it_does_not_clear_while_the_reading_is_still_over() {
        let mut still = SweepData { idle_read: true, idle_while_ready: vec![("rune-a".into(), 2, "idle".into())], ..readings(NOW_MS) };
        still.held = vec!["incident:idle-while-ready:rune-a".to_string()];
        let got = wake_at(&still, &Carry::default(), NOW_MS);
        assert!(clears(&got).is_empty(), "{:?}", got.effects);
    }

    #[test_id(ttfao1o)]
    #[test]
    fn it_reminds_once_in_twenty_four_hours() {
        let first = wake_at(&SweepData { idle_read: true, idle_while_ready: vec![("rune-a".into(), 2, "idle".into())], ..readings(NOW_MS) }, &Carry::default(), NOW_MS);
        let held = wake_at(&SweepData { idle_read: true, idle_while_ready: vec![("rune-a".into(), 2, "idle".into())], ..readings(NOW_MS) }, &first.carry, NOW_MS + (REMIND_S - 1) * 1000);
        assert!(alarms(&held).is_empty(), "{:?}", held.effects);
        let remind = wake_at(&SweepData { idle_read: true, idle_while_ready: vec![("rune-a".into(), 2, "idle".into())], ..readings(NOW_MS) }, &first.carry, NOW_MS + REMIND_S * 1000);
        assert_eq!(alarms(&remind).len(), 1);
    }

    #[test_id(tmy0a63)]
    #[test]
    fn a_source_reported_down_raises_nothing_and_leaves_what_is_carried() {
        let first = wake_at(&SweepData { idle_read: true, idle_while_ready: vec![("rune-a".into(), 2, "idle".into())], ..readings(NOW_MS) }, &Carry::default(), NOW_MS);
        let down = wake(&Decide::default(), Err("source-tower exited"), &first.carry, NOW_MS + 1_000, &config());
        assert!(down.effects.is_empty(), "{:?}", down.effects);
        assert_eq!(down.carry, first.carry);
    }
}
