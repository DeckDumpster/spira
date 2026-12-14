//! How an escalation decider turns the readings into alarm requests: one alarm for each finding,
//! once a reminder window; one clear for each held alarm of its own whose reading has ended.

use std::collections::BTreeMap;
use std::marker::PhantomData;

use decider::{
    Ask, Asked, Decider, Decision, Effect, Event, Facts, Input, Request, Root, Values, Watch,
};
use serde::{Deserialize, Serialize};

use crate::data::SweepData;
use crate::escalate::Who;
use crate::finding::Finding;
use crate::request;

/// How long an alarm already raised is left alone: `incident alarm`'s reminder interval.
pub const REMIND_S: u64 = 86_400;
/// The least time between two sweeps.
pub const CADENCE_MS: u64 = 30 * 60_000;
const REQUEST_DEADLINE_MS: u64 = 5_000;

/// A halted or draining world changes what is raised.
pub const WORLD: [Watch; 2] = [
    Watch::File(Root::Run, "world.halted"),
    Watch::File(Root::Run, "world.draining"),
];

pub const DB: &str = "SPIRA_DB";
pub const HOME_REPO: &str = "SPIRA_HOME_REPO";

/// Where the decider files what it raises.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub db: String,
    pub home_repo: String,
}

impl Config {
    pub fn of(values: &Values) -> Result<Config, String> {
        let key = |k: &str| {
            let v = values.get(k)?.trim();
            (!v.is_empty())
                .then(|| v.to_string())
                .ok_or_else(|| format!("{k} is empty"))
        };
        Ok(Config {
            db: key(DB)?,
            home_repo: key(HOME_REPO)?,
        })
    }

    pub fn who(&self) -> Who<'_> {
        Who {
            db: &self.db,
            repo: &self.home_repo,
        }
    }
}

/// Alarm reference → when it was last requested, in epoch seconds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub alarmed: BTreeMap<String, u64>,
}

impl Carry {
    fn due(&self, reference: &str, now: u64) -> bool {
        self.alarmed
            .get(reference)
            .is_none_or(|at| now.saturating_sub(*at) >= REMIND_S)
    }

    /// Forgets the alarm so that a condition that returns is raised at once.
    pub fn forget(&mut self, reference: &str) {
        self.alarmed.remove(reference);
        self.alarmed
            .remove(reference.strip_prefix("incident:").unwrap_or(reference));
    }

    pub fn trim(&mut self, now: u64) {
        self.alarmed
            .retain(|_, at| now.saturating_sub(*at) < REMIND_S);
    }
}

pub fn request(name: &str, key: String, input: String) -> Effect {
    Effect::Request(Request {
        name: name.to_string(),
        key,
        input,
        deadline_ms: REQUEST_DEADLINE_MS,
    })
}

/// A clear for each alarm the intake holds that `ended` says is over, and an alarm for each
/// finding not raised within the window; `carry` is updated to say so.
pub fn raise_and_clear(
    carry: &mut Carry,
    owner: &str,
    d: &SweepData,
    now_ms: u64,
    findings: &[Finding],
    ended: impl Fn(&SweepData, &str) -> bool,
) -> Vec<Effect> {
    let now = now_ms / 1000;
    let mut effects = vec![];
    for reference in d.held.iter().filter(|r| ended(d, r)) {
        effects.push(request(
            request::CLEAR,
            format!("{owner}:clear:{reference}:{now_ms}"),
            reference.clone(),
        ));
        carry.forget(reference);
    }
    for f in findings {
        let reference = f.held_under();
        if !carry.due(reference, now) {
            continue;
        }
        effects.push(request(
            request::ALARM,
            format!("{owner}:{reference}:{now}"),
            serde_json::to_string(f).unwrap_or_default(),
        ));
        carry.alarmed.insert(reference.to_string(), now);
    }
    carry.trim(now);
    effects
}

/// When the verdict next changes with no write, in epoch milliseconds: an alarm's window ending or
/// a reading the source says crosses a threshold.
pub fn next_wake_ms(carry: &Carry, d: &SweepData, now_ms: u64, extra: &[u64]) -> Option<u64> {
    let remind = carry.alarmed.values().map(|at| at.saturating_add(REMIND_S));
    let read = d.due_at.iter().filter_map(|due| u64::try_from(due.at).ok());
    remind
        .chain(read)
        .chain(extra.iter().copied())
        .map(|s| s.saturating_mul(1000))
        .filter(|at| *at > now_ms)
        .min()
}

/// Whether `asked` is the message that read the fact, not a request the decider made.
pub fn is_read(asked: &Asked) -> bool {
    asked
        .name
        .strip_prefix(crate::PROGRAM)
        .is_some_and(|rest| rest.starts_with(".sweep."))
}

/// One escalation: the fact it reads, what it finds in it and which held alarm of its own that
/// reading ends.
pub trait Rule: Send + Sync + 'static {
    const NAME: &'static str;
    const FACT: &'static str;
    const ASKS: &'static [Ask];
    /// What on disk wakes the decider; a rule that names its own keeps [`WORLD`]'s two.
    const WATCHES: &'static [decider::Watch] = &WORLD;
    fn findings(d: &SweepData, who: &Who) -> Vec<Finding>;
    fn ended(d: &SweepData, reference: &str) -> bool;
    /// What else it asks of the outside when the readings are in.
    fn also(_d: &SweepData, _owner: &str, _now_ms: u64) -> Vec<Effect> {
        vec![]
    }
}

pub struct Escalates<R>(PhantomData<R>);

impl<R> Default for Escalates<R> {
    fn default() -> Self {
        Escalates(PhantomData)
    }
}

/// The readings of the fact a turn was given: none when the source is down or sent nothing it can read.
pub fn read_fact(facts: &Result<&Facts, &str>, fact: &str) -> Option<SweepData> {
    facts.as_ref().ok()?.published::<SweepData>(fact).ok()
}

impl<R: Rule> Decider for Escalates<R> {
    type State = Carry;
    type Config = Config;
    const WATCHES: &'static [decider::Watch] = R::WATCHES;

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Config::of(values)
    }

    fn declares(&self) -> &[Ask] {
        R::ASKS
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let quiet = || Decision {
            effects: vec![],
            carry: input.carried.clone(),
            next_wake_ms: None,
        };
        match input.event {
            Event::Woke => {
                let Some(d) = read_fact(&input.facts, R::FACT) else {
                    return quiet();
                };
                if d.halted() {
                    return quiet();
                }
                let mut carry = input.carried.clone();
                let findings = R::findings(&d, &input.config.who());
                let mut effects =
                    raise_and_clear(&mut carry, R::NAME, &d, input.now_ms, &findings, R::ended);
                effects.extend(R::also(&d, R::NAME, input.now_ms));
                let next_wake_ms = next_wake_ms(&carry, &d, input.now_ms, &[]);
                Decision {
                    effects,
                    carry,
                    next_wake_ms,
                }
            }
            Event::Answered { .. } | Event::Heard { .. } => quiet(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{Drain, Halt};
    use crate::escalate;
    use crate::testing::*;

    struct Idle;

    impl Rule for Idle {
        const NAME: &'static str = "idle";
        const FACT: &'static str = crate::fact::DRAIN;
        const ASKS: &'static [Ask] = &[Ask::Published {
            fact: crate::fact::DRAIN,
        }];

        fn findings(d: &SweepData, who: &Who) -> Vec<Finding> {
            escalate::drain(d, who)
        }

        fn ended(d: &SweepData, reference: &str) -> bool {
            escalate::drain_ended(d, reference)
        }
    }

    fn draining(mins: i64) -> SweepData {
        SweepData {
            drain: Drain::Draining {
                since: "since".into(),
                mins: Some(mins),
            },
            ..readings(NOW_MS)
        }
    }

    fn wake_at(d: &SweepData, carried: &Carry, now_ms: u64) -> Decision<Carry> {
        turn(
            &Escalates::<Idle>::default(),
            crate::fact::DRAIN,
            d,
            carried,
            now_ms,
        )
    }

    #[test_id(tvm1zff)]
    #[test]
    fn a_finding_is_raised_once_and_again_only_when_the_reminder_window_has_passed() {
        let first = wake_at(&draining(20), &Carry::default(), NOW_MS);
        assert_eq!(alarms(&first).len(), 1);
        let soon = wake_at(&draining(20), &first.carry, NOW_MS + (REMIND_S - 1) * 1000);
        assert!(alarms(&soon).is_empty(), "{:?}", soon.effects);
        let later = wake_at(&draining(20), &first.carry, NOW_MS + REMIND_S * 1000);
        assert_eq!(alarms(&later).len(), 1);
    }

    #[test_id(t5evut7)]
    #[test]
    fn a_held_alarm_whose_reading_has_ended_is_cleared_and_forgotten_so_it_is_raised_at_once_if_it_returns(
    ) {
        let first = wake_at(&draining(20), &Carry::default(), NOW_MS);
        let mut over = readings(NOW_MS + 60_000);
        over.held = vec![format!("incident:{}", escalate::DRAINING)];
        let cleared = wake_at(&over, &first.carry, NOW_MS + 60_000);
        assert_eq!(clears(&cleared), over.held);
        assert!(cleared.carry.alarmed.is_empty());
        let back = wake_at(&draining(20), &cleared.carry, NOW_MS + 120_000);
        assert_eq!(alarms(&back).len(), 1);
    }

    #[test_id(tpty0tt)]
    #[test]
    fn a_held_alarm_of_another_decider_is_not_cleared_by_this_one() {
        let mut d = readings(NOW_MS);
        d.held = vec!["incident:gate-silent".into()];
        assert!(clears(&wake_at(&d, &Carry::default(), NOW_MS)).is_empty());
    }

    #[test_id(txwol4n)]
    #[test]
    fn a_halted_world_asks_for_nothing_and_carries_nothing_new() {
        let mut d = draining(20);
        d.halt = Some(Halt::default());
        d.held = vec![format!("incident:{}", escalate::DRAINING)];
        let carried = Carry {
            alarmed: [("old".to_string(), 1)].into(),
        };
        let got = wake_at(&d, &carried, NOW_MS);
        assert!(got.effects.is_empty(), "{:?}", got.effects);
        assert_eq!(got.carry, carried);
    }

    #[test_id(tyxeuyu)]
    #[test]
    fn a_source_that_is_down_asks_for_nothing_and_arms_no_wake() {
        let got = wake(
            &Escalates::<Idle>::default(),
            Err("source-tower exited"),
            &Carry::default(),
            NOW_MS,
            &config(),
        );
        assert!(got.effects.is_empty());
        assert_eq!(got.next_wake_ms, None);
    }

    #[test_id(tmegv3p)]
    #[test]
    fn the_decider_wakes_when_a_reading_crosses_with_no_write_or_an_alarm_window_ends_whichever_is_first(
    ) {
        let mut d = draining(5);
        d.due_at = vec![crate::Due {
            at: (NOW_MS / 1000) as i64 + 600,
            reading: "drain minutes".into(),
        }];
        let got = wake_at(&d, &Carry::default(), NOW_MS);
        assert_eq!(got.next_wake_ms, Some(NOW_MS + 600_000));
        let raised = wake_at(&draining(20), &Carry::default(), NOW_MS);
        assert_eq!(raised.next_wake_ms, Some(NOW_MS + REMIND_S * 1000));
        let quiet = wake_at(&readings(NOW_MS), &Carry::default(), NOW_MS);
        assert_eq!(quiet.next_wake_ms, None);
    }

    #[test_id(te5hgng)]
    #[test]
    fn an_answer_to_a_request_it_made_neither_wakes_it_again_nor_changes_what_it_carries() {
        let asked = Asked {
            name: crate::request::ALARM.into(),
            input: String::new(),
        };
        let event = Event::Answered {
            asked,
            outcome: decider::Outcome::Succeeded("noted".into()),
        };
        let carried = Carry {
            alarmed: [("r".to_string(), 7)].into(),
        };
        let got = Escalates::<Idle>::default().decide(&Input {
            event: &event,
            now_ms: NOW_MS,
            facts: Ok(&Facts::default()),
            delivered: &[],
            carried: &carried,
            config: &config(),
        });
        assert_eq!(
            (got.carry, got.effects.len(), got.next_wake_ms),
            (carried, 0, None)
        );
    }
}
