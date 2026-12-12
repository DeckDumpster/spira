//! RELEASE SKEW: live `spira-*` units spread over more than one release for longer than the bound
//! means something old is still spawning successors from itself.

use std::collections::BTreeMap;

use decider::{Ask, Decider, Decision, Effect, Input, Values};
use serde::{Deserialize, Serialize};

use crate::sentinel_wire::{heard, read, Alarm, Heard, EVERY_MS};

pub const NAME: &str = "release-skew-check";
/// The message that asks which release each active unit runs.
pub const READ: &str = "source-disk.units.releases";
const REFERENCE: &str = "incident:release-skew";

/// One active `spira-*` unit that names the release it runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unit {
    pub name: String,
    /// The release's last path segment, its link resolved.
    pub release: String,
    /// Epoch second it started.
    pub started: Option<i64>,
    pub dwarf: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub units: Vec<Unit>,
    /// When `current` was last repointed.
    pub activated: Option<i64>,
    pub max_secs: i64,
    pub dwarf_max_secs: i64,
    pub noted: Vec<String>,
}

/// When more than one release was first seen live; none while one is not.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub since: Option<i64>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Clear,
    Since(i64),
    Anomaly,
}

pub fn decide(releases: usize, since: Option<i64>, now: i64, max_secs: i64) -> Verdict {
    if releases < 2 {
        return Verdict::Clear;
    }
    match since {
        None => Verdict::Since(now),
        Some(s) if now - s > max_secs => Verdict::Anomaly,
        Some(s) => Verdict::Since(s),
    }
}

/// A dwarf started before the activation and within its lifetime finishes on the release it was
/// called from by design; it is not skew.
fn excused(u: &Unit, seen: &Seen, now: i64) -> bool {
    match (seen.activated, u.started) {
        (Some(act), Some(st)) => u.dwarf && st < act && now - st <= seen.dwarf_max_secs,
        _ => false,
    }
}

pub fn count_by_release(seen: &Seen, now: i64) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for u in seen.units.iter().filter(|u| !excused(u, seen, now)) {
        *counts.entry(u.release.clone()).or_insert(0) += 1;
    }
    counts
}

/// When skew passes its bound, or a dwarf's excuse for its old release ends.
fn next_change_ms(seen: &Seen, carry: &State, now_s: i64) -> Option<u64> {
    let bound = carry.since.map(|s| s + seen.max_secs + 1);
    let excuses = seen
        .units
        .iter()
        .filter(|u| excused(u, seen, now_s))
        .filter_map(|u| Some(u.started? + seen.dwarf_max_secs + 1));
    bound
        .into_iter()
        .chain(excuses)
        .filter(|at| *at > now_s)
        .min()
        .and_then(|at| u64::try_from(at.saturating_mul(1000)).ok())
}

/// What one reading does to the carried `since`, and the alarm it raises or clears.
pub fn pass(seen: &Seen, was: &State, now: i64) -> (State, Option<Alarm>) {
    let counts = count_by_release(seen, now);
    match decide(counts.len(), was.since, now, seen.max_secs) {
        Verdict::Clear => (
            State::default(),
            seen.noted
                .iter()
                .any(|r| r == REFERENCE)
                .then(|| Alarm::Clear {
                    references: vec![REFERENCE.into()],
                }),
        ),
        Verdict::Since(s) => (State { since: Some(s) }, None),
        Verdict::Anomaly => {
            let body = format!(
                "Live spira units have run from more than one release for over {}s: {counts:?}.\n\nA process from an old release keeps spawning successors (refills, landing passes) from itself, so landed fixes are not in force. Find the old-release units and stop them; `release status` names the current release.\n",
                seen.max_secs
            );
            (
                was.clone(),
                Some(Alarm::raise(
                    "RELEASE SKEW: live units span more than one release",
                    &body,
                    1,
                    REFERENCE,
                    "release-skew",
                )),
            )
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Decide;

impl Decider for Decide {
    type State = State;
    type Config = ();
    const WATCHES: &'static [decider::Watch] = &[decider::Watch::ReleaseDirs];
    const UNITS: &'static [&'static str] = &["*"];

    fn min_gap_ms(_: &()) -> u64 {
        EVERY_MS
    }

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, State, ()>) -> Decision<State> {
        let mut decision = Decision {
            effects: vec![],
            carry: input.carried.clone(),
            next_wake_ms: None,
        };
        match heard(input.event, READ) {
            Heard::Wake => {
                decision.effects = vec![read(READ, &())];
            }
            Heard::Read { body: Ok(body), .. } => {
                if let Ok(seen) = serde_json::from_str::<Seen>(body) {
                    let now_s = (input.now_ms / 1000) as i64;
                    let (carry, alarm) = pass(&seen, input.carried, now_s);
                    decision.next_wake_ms = next_change_ms(&seen, &carry, now_s);
                    decision.carry = carry;
                    decision.effects = alarm
                        .map(|a| a.effect(input.now_ms))
                        .into_iter()
                        .collect::<Vec<Effect>>();
                }
            }
            Heard::Read { body: Err(_), .. } | Heard::Other => {}
        }
        decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sentinel_wire::ALARM;
    use decider::{Asked, Event, Outcome};

    const NOW_S: i64 = 1_000_000;
    const MAX: i64 = 600;

    fn unit(name: &str, release: &str, started: i64, dwarf: bool) -> Unit {
        Unit {
            name: name.into(),
            release: release.into(),
            started: Some(started),
            dwarf,
        }
    }

    fn seen(units: Vec<Unit>, noted: &[&str]) -> Seen {
        Seen {
            units,
            activated: Some(NOW_S - 100),
            max_secs: MAX,
            dwarf_max_secs: 3_000,
            noted: noted.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn two_releases() -> Seen {
        seen(
            vec![
                unit("spira-a.service", "aaa", NOW_S - 50, false),
                unit("spira-b.service", "bbb", NOW_S - 5_000, false),
            ],
            &[],
        )
    }

    fn answered(outcome: Outcome) -> Event {
        Event::Answered {
            asked: Asked {
                name: READ.into(),
                input: String::new(),
            },
            outcome,
        }
    }

    fn read_as(s: &Seen) -> Event {
        answered(Outcome::Succeeded(serde_json::to_string(s).unwrap()))
    }

    fn turn(event: &Event, carried: &State) -> Decision<State> {
        Decide.decide(&Input {
            event,
            now_ms: NOW_S as u64 * 1000,
            facts: Ok(&decider::Facts::default()),
            delivered: &[],
            carried,
            config: &(),
        })
    }

    fn alarms(d: &Decision<State>) -> Vec<Alarm> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == ALARM => serde_json::from_str(&r.input).ok(),
                _ => None,
            })
            .collect()
    }

    #[test_id(thun0y7)]
    #[test]
    fn a_wake_asks_the_source_and_wakes_again_a_pass_later() {
        let d = turn(&Event::Woke, &State::default());
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, READ);
        assert_eq!(d.next_wake_ms, None);
    }

    #[test_id(teoijo9)]
    #[test]
    fn two_releases_first_seen_are_stamped_and_raise_nothing() {
        let d = turn(&read_as(&two_releases()), &State::default());
        assert!(d.effects.is_empty(), "{:?}", d.effects);
        assert_eq!(d.carry.since, Some(NOW_S));
    }

    #[test_id(tbm16w9)]
    #[test]
    fn skew_one_second_past_the_bound_raises_the_incident_and_at_the_bound_does_not() {
        let past = State {
            since: Some(NOW_S - MAX - 1),
        };
        let d = turn(&read_as(&two_releases()), &past);
        let [Alarm::Raise {
            title,
            body,
            priority,
            reference,
            cause,
            if_due,
            ..
        }] = &alarms(&d)[..]
        else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(title, "RELEASE SKEW: live units span more than one release");
        assert!(
            body.contains(r#"over 600s: {"aaa": 1, "bbb": 1}"#),
            "{body}"
        );
        assert_eq!(
            (*priority, reference.as_str(), cause.as_str(), *if_due),
            (1, REFERENCE, "release-skew", false)
        );
        assert_eq!(d.carry, past);
        let at = State {
            since: Some(NOW_S - MAX),
        };
        let held = turn(&read_as(&two_releases()), &at);
        assert!(held.effects.is_empty(), "{:?}", held.effects);
        assert_eq!(held.carry, at);
    }

    #[test_id(t64fvha)]
    #[test]
    fn one_release_again_clears_a_held_incident_and_drops_the_stamp() {
        let stamped = State {
            since: Some(NOW_S - 5_000),
        };
        let one = seen(
            vec![unit("spira-a.service", "aaa", NOW_S - 50, false)],
            &[REFERENCE, "incident:other"],
        );
        let d = turn(&read_as(&one), &stamped);
        assert_eq!(
            alarms(&d),
            [Alarm::Clear {
                references: vec![REFERENCE.into()]
            }]
        );
        assert_eq!(d.carry, State::default());
        let unheld = seen(one.units.clone(), &[]);
        assert!(turn(&read_as(&unheld), &stamped).effects.is_empty());
    }

    #[test_id(tr571lv)]
    #[test]
    fn a_dwarf_started_before_the_activation_within_its_lifetime_is_not_skew_and_past_it_is() {
        let with_dwarf = |started: i64| {
            seen(
                vec![
                    unit("spira-a.service", "aaa", NOW_S - 50, false),
                    unit("spira-dwarf-x.service", "bbb", started, true),
                ],
                &[],
            )
        };
        let within = turn(&read_as(&with_dwarf(NOW_S - 3_000)), &State::default());
        assert_eq!(within.carry.since, None);
        let past = turn(&read_as(&with_dwarf(NOW_S - 3_001)), &State::default());
        assert_eq!(past.carry.since, Some(NOW_S));
        let mut not_dwarf = with_dwarf(NOW_S - 3_000);
        not_dwarf.units[1].dwarf = false;
        assert_eq!(
            turn(&read_as(&not_dwarf), &State::default()).carry.since,
            Some(NOW_S)
        );
    }

    #[test_id(tu626gi)]
    #[test]
    fn a_source_reported_down_or_unreadable_raises_nothing_and_keeps_the_stamp() {
        let past = State {
            since: Some(NOW_S - MAX - 1),
        };
        for outcome in [
            Outcome::Failed("source-disk: cannot list units".into()),
            Outcome::TimedOut {
                lost_at_restart: false,
            },
            Outcome::Succeeded("garbled".into()),
        ] {
            let d = turn(&answered(outcome), &past);
            assert!(d.effects.is_empty(), "{:?}", d.effects);
            assert_eq!(d.carry, past);
        }
    }
}
