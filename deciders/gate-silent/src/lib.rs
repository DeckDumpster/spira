//! GATE SILENT: gate jobs waiting unclaimed in the gate queue past the silence window. Raises an alarm while a gate job has sat unclaimed in the queue past the silence window, clears it once the queue was read and holds none.

use decider::{Root, Watch};
use decider::Ask;
use tower_readings::alarm::{self, Escalates};
use tower_readings::escalate::{self, Who};
use tower_readings::{fact, Finding, SweepData};

pub const NAME: &str = "gate-silent";

pub struct Rule;

impl alarm::Rule for Rule {
    const NAME: &'static str = NAME;
    const FACT: &'static str = fact::GATE;
    const ASKS: &'static [Ask] = &[Ask::Published {
        fact: fact::GATE,
    }];
    const WATCHES: &'static [Watch] = &[
        Watch::File(Root::Run, "gate.log"),
        alarm::WORLD[0],
        alarm::WORLD[1],
    ];

    fn findings(d: &SweepData, who: &Who) -> Vec<Finding> {
        escalate::gate_silent(d, who)
    }

    fn ended(d: &SweepData, reference: &str) -> bool {
        escalate::gate_silent_ended(d, reference)
    }
}

pub type Decide = Escalates<Rule>;

#[cfg(test)]
mod tests {
    use super::*;
    use tower_readings::testing::*;
    use tower_readings::alarm::{Carry, REMIND_S};
    use tower_readings::Silence;

    fn wake_at(d: &SweepData, carried: &Carry, now_ms: u64) -> decider::Decision<Carry> {
        turn(&Decide::default(), fact::GATE, d, carried, now_ms)
    }

    #[test_id(tkkpdhx)]
    #[test]
    fn it_raises_one_alarm_at_its_threshold_and_none_one_step_below() {
        let at = wake_at(&SweepData { gate_read: true, gate_silence: Some(Silence { waiting: vec![("sp-a".into(), "repo".into(), 3601)], last_gate: None, host_round_open: false }), ..readings(NOW_MS) }, &Carry::default(), NOW_MS);
        assert_eq!(alarms(&at).len(), 1, "{:?}", at.effects);
        let below = wake_at(&SweepData { gate_read: true, gate_silence: None, ..readings(NOW_MS) }, &Carry::default(), NOW_MS);
        assert!(alarms(&below).is_empty(), "{:?}", below.effects);
    }

    #[test_id(tsnn0of)]
    #[test]
    fn it_files_the_alarm_under_the_configured_database_and_repository() {
        let at = wake_at(&SweepData { gate_read: true, gate_silence: Some(Silence { waiting: vec![("sp-a".into(), "repo".into(), 3601)], last_gate: None, host_round_open: false }), ..readings(NOW_MS) }, &Carry::default(), NOW_MS);
        let f = &alarms(&at)[0];
        assert_eq!((f.db.as_str(), f.repo.as_str()), ("db-under-test", "repo-under-test"));
    }

    #[test_id(t25mswf)]
    #[test]
    fn it_clears_the_held_alarm_once_the_reading_returns_below_its_threshold() {
        let raised = wake_at(&SweepData { gate_read: true, gate_silence: Some(Silence { waiting: vec![("sp-a".into(), "repo".into(), 3601)], last_gate: None, host_round_open: false }), ..readings(NOW_MS) }, &Carry::default(), NOW_MS);
        let mut over = SweepData { gate_read: true, gate_silence: None, ..readings(NOW_MS) };
        over.held = vec!["incident:gate-silent".to_string()];
        let later = wake_at(&over, &raised.carry, NOW_MS + 60_000);
        assert_eq!(clears(&later), over.held, "{:?}", later.effects);
        assert!(alarms(&later).is_empty());
    }

    #[test_id(tckzw9a)]
    #[test]
    fn it_does_not_clear_while_the_reading_is_still_over() {
        let mut still = SweepData { gate_read: true, gate_silence: Some(Silence { waiting: vec![("sp-a".into(), "repo".into(), 3601)], last_gate: None, host_round_open: false }), ..readings(NOW_MS) };
        still.held = vec!["incident:gate-silent".to_string()];
        let got = wake_at(&still, &Carry::default(), NOW_MS);
        assert!(clears(&got).is_empty(), "{:?}", got.effects);
    }

    #[test_id(t8ttb7x)]
    #[test]
    fn it_reminds_once_in_twenty_four_hours() {
        let first = wake_at(&SweepData { gate_read: true, gate_silence: Some(Silence { waiting: vec![("sp-a".into(), "repo".into(), 3601)], last_gate: None, host_round_open: false }), ..readings(NOW_MS) }, &Carry::default(), NOW_MS);
        let held = wake_at(&SweepData { gate_read: true, gate_silence: Some(Silence { waiting: vec![("sp-a".into(), "repo".into(), 3601)], last_gate: None, host_round_open: false }), ..readings(NOW_MS) }, &first.carry, NOW_MS + (REMIND_S - 1) * 1000);
        assert!(alarms(&held).is_empty(), "{:?}", held.effects);
        let remind = wake_at(&SweepData { gate_read: true, gate_silence: Some(Silence { waiting: vec![("sp-a".into(), "repo".into(), 3601)], last_gate: None, host_round_open: false }), ..readings(NOW_MS) }, &first.carry, NOW_MS + REMIND_S * 1000);
        assert_eq!(alarms(&remind).len(), 1);
    }

    #[test_id(tiwpd4p)]
    #[test]
    fn a_source_reported_down_raises_nothing_and_leaves_what_is_carried() {
        let first = wake_at(&SweepData { gate_read: true, gate_silence: Some(Silence { waiting: vec![("sp-a".into(), "repo".into(), 3601)], last_gate: None, host_round_open: false }), ..readings(NOW_MS) }, &Carry::default(), NOW_MS);
        let down = wake(&Decide::default(), Err("source-tower exited"), &first.carry, NOW_MS + 1_000, &config());
        assert!(down.effects.is_empty(), "{:?}", down.effects);
        assert_eq!(down.carry, first.carry);
    }
}
