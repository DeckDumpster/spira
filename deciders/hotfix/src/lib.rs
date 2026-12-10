//! HOTFIX: a release running a commit that has not landed, past its threshold. Raises an alarm for the commit a release status says runs unlanded past its threshold, clears it when the status no longer says so.

use decider::Ask;
use tower_readings::alarm::{self, Escalates};
use tower_readings::escalate::{self, Who};
use tower_readings::{fact, Finding, SweepData};

pub const NAME: &str = "hotfix";

pub struct Rule;

impl alarm::Rule for Rule {
    const NAME: &'static str = NAME;
    const FACT: &'static str = fact::RELEASE;
    const ASKS: &'static [Ask] = &[Ask::Published {
        fact: fact::RELEASE,
    }];

    fn findings(d: &SweepData, who: &Who) -> Vec<Finding> {
        escalate::hotfix(d, who)
    }

    fn ended(d: &SweepData, reference: &str) -> bool {
        escalate::hotfix_ended(d, reference)
    }
}

pub type Decide = Escalates<Rule>;

#[cfg(test)]
mod tests {
    use super::*;
    use tower_readings::testing::*;
    use tower_readings::alarm::{Carry, REMIND_S};
    

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

fn status(sha: &str) -> String {
    format!("ALERT hotfix standing\nRUNNING UNLANDED {sha}: 3 days\n")
}

    fn wake_at(d: &SweepData, carried: &Carry, now_ms: u64) -> decider::Decision<Carry> {
        turn(&Decide::default(), fact::RELEASE, d, carried, now_ms)
    }

    #[test_id(t9angxt)]
    #[test]
    fn it_raises_one_alarm_at_its_threshold_and_none_one_step_below() {
        let at = wake_at(&SweepData { release_status: Some(status(SHA)), ..readings(NOW_MS) }, &Carry::default(), NOW_MS);
        assert_eq!(alarms(&at).len(), 1, "{:?}", at.effects);
        let below = wake_at(&SweepData { release_status: Some(format!("RUNNING UNLANDED {SHA}: 3 days\n")), ..readings(NOW_MS) }, &Carry::default(), NOW_MS);
        assert!(alarms(&below).is_empty(), "{:?}", below.effects);
    }

    #[test_id(tkydi2s)]
    #[test]
    fn it_files_the_alarm_under_the_configured_database_and_repository() {
        let at = wake_at(&SweepData { release_status: Some(status(SHA)), ..readings(NOW_MS) }, &Carry::default(), NOW_MS);
        let f = &alarms(&at)[0];
        assert_eq!((f.db.as_str(), f.repo.as_str()), ("db-under-test", "repo-under-test"));
    }

    #[test_id(t2jx0iw)]
    #[test]
    fn it_clears_the_held_alarm_once_the_reading_returns_below_its_threshold() {
        let raised = wake_at(&SweepData { release_status: Some(status(SHA)), ..readings(NOW_MS) }, &Carry::default(), NOW_MS);
        let mut over = SweepData { release_status: Some("no hotfix".into()), ..readings(NOW_MS) };
        over.held = vec![format!("incident:hotfix-{SHA}")];
        let later = wake_at(&over, &raised.carry, NOW_MS + 60_000);
        assert_eq!(clears(&later), over.held, "{:?}", later.effects);
        assert!(alarms(&later).is_empty());
    }

    #[test_id(tfltfvj)]
    #[test]
    fn it_does_not_clear_while_the_reading_is_still_over() {
        let mut still = SweepData { release_status: Some(status(SHA)), ..readings(NOW_MS) };
        still.held = vec![format!("incident:hotfix-{SHA}")];
        let got = wake_at(&still, &Carry::default(), NOW_MS);
        assert!(clears(&got).is_empty(), "{:?}", got.effects);
    }

    #[test_id(tdecisx)]
    #[test]
    fn it_reminds_once_in_twenty_four_hours() {
        let first = wake_at(&SweepData { release_status: Some(status(SHA)), ..readings(NOW_MS) }, &Carry::default(), NOW_MS);
        let held = wake_at(&SweepData { release_status: Some(status(SHA)), ..readings(NOW_MS) }, &first.carry, NOW_MS + (REMIND_S - 1) * 1000);
        assert!(alarms(&held).is_empty(), "{:?}", held.effects);
        let remind = wake_at(&SweepData { release_status: Some(status(SHA)), ..readings(NOW_MS) }, &first.carry, NOW_MS + REMIND_S * 1000);
        assert_eq!(alarms(&remind).len(), 1);
    }

    #[test_id(tn5gpvk)]
    #[test]
    fn a_source_reported_down_raises_nothing_and_leaves_what_is_carried() {
        let first = wake_at(&SweepData { release_status: Some(status(SHA)), ..readings(NOW_MS) }, &Carry::default(), NOW_MS);
        let down = wake(&Decide::default(), Err("source-tower exited"), &first.carry, NOW_MS + 1_000, &config());
        assert!(down.effects.is_empty(), "{:?}", down.effects);
        assert_eq!(down.carry, first.carry);
    }
}
