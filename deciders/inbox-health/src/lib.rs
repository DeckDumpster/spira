//! HEALTH ASK: an `extern` row whose unit is not running or whose health assertion fails for
//! `SPIRA_NOTIFY_AGE` produces no events. Each such row is offered to the SOP match, and what it
//! did not handle is asked of the operator once. A halted world clears the clocks: a stopped
//! world is no watcher's fault.

use std::collections::BTreeMap;

use decider::{Ask, Decider, Decision, Effect, Event, Input, Outcome, Request, Row, Values};
use serde::{Deserialize, Serialize};
use watcher_pure::age::format_age;
use watcher_pure::ask::{ask_for, moved};
use watcher_pure::facts::{
    AskKind, Candidate, Health, HealthFacts, Offer, Verdicts, CADENCE_MS, DEADLINE_MS,
    HEALTH,
};

use crate::inbox_sop::{asked_of, asking, offered};

pub const NAME: &str = watcher_pure::facts::HEALTH_DECIDER;
const NOTIFY_AGE: &str = "SPIRA_NOTIFY_AGE";
const VERDICTS: &str = "inbox-health.verdicts";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub notify_age_s: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

/// Carried between turns: the second each degraded row was first seen so, and the fingerprint of
/// the last accepted ask.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub unhealthy: BTreeMap<String, u64>,
    pub stamp: Option<String>,
}

/// The unit a row's health is read from, as the facts name it: the `spira-<row>` unit of an
/// extern row.
fn unit_of<'a>(facts: &'a HealthFacts, row: &str) -> Option<(&'a String, &'a (String, u64))> {
    facts.units.iter().find(|(u, _)| {
        u.starts_with(&format!("spira-{row}-")) || u.as_str() == format!("spira-{row}.service")
    })
}

fn pass(carry: &Carry, facts: &HealthFacts, now_ms: u64, age_limit: u64) -> (Carry, Vec<Candidate>) {
    let now = (now_ms / 1000) as i64;
    let mut next = carry.clone();
    let mut candidates = vec![];
    if facts.halted {
        next.unhealthy.clear();
    } else {
        for (row, h) in &facts.health {
            let Health::Degraded(why) = h else {
                next.unhealthy.remove(row);
                continue;
            };
            let Some(prev_at) = carry.unhealthy.get(row).copied() else {
                next.unhealthy.insert(row.clone(), now.max(0) as u64);
                continue;
            };
            let age = (now - prev_at as i64).max(0);
            if age < age_limit as i64 {
                continue;
            }
            let mut evidence = format!("\n{row} — DEGRADED for {}: {why}\n", format_age(age));
            let unit = unit_of(facts, row);
            if let Some((u, (_, restarts))) = unit {
                evidence.push_str(&format!("  {u}, restarted {restarts} time(s) by systemd\n"));
            }
            let state = unit.map_or("unknown", |(_, (s, _))| s.as_str());
            candidates.push(Candidate {
                kind: AskKind::Health,
                row: row.clone(),
                key: format!("{row}|{why}\n"),
                payload: format!(
                    "{row} — DEGRADED: {why}\nunit {} is {state}",
                    unit.map_or("?", |(u, _)| u.as_str())
                ),
                evidence,
            });
        }
        next.unhealthy.retain(|row, _| facts.health.contains_key(row));
    }
    if candidates.is_empty() {
        next.stamp = None;
    }
    (next, candidates)
}

/// The first moment after `now_ms` a degraded row's clock reaches the age limit, epoch milliseconds.
fn due(next: &Carry, facts: &HealthFacts, now_ms: u64, age_limit: u64) -> Option<u64> {
    if facts.halted {
        return None;
    }
    facts
        .health
        .iter()
        .filter(|(_, h)| matches!(h, Health::Degraded(_)))
        .filter_map(|(row, _)| next.unhealthy.get(row))
        .map(|from| (from + age_limit).saturating_mul(1000))
        .filter(|t| *t > now_ms)
        .min()
}

impl Decide {
    fn on_health(&self, input: &Input<'_, Carry, Config>, body: &str) -> Decision<Carry> {
        let carried = input.carried;
        let Ok(facts) = serde_json::from_str::<HealthFacts>(body) else {
            return Decision {
                effects: vec![],
                carry: carried.clone(),
                next_wake_ms: None,
            };
        };
        let age = input.config.notify_age_s;
        let (carry, candidates) = pass(carried, &facts, input.now_ms, age);
        let effects = moved(carried.stamp.as_deref(), &candidates, AskKind::Health)
            .then(|| {
                offered(&Offer {
                    from: AskKind::Health,
                    candidates,
                })
            })
            .into_iter()
            .collect();
        let cadence = input.now_ms + CADENCE_MS;
        Decision {
            effects,
            next_wake_ms: Some(due(&carry, &facts, input.now_ms, age).map_or(cadence, |d| d.min(cadence))),
            carry,
        }
    }

    fn on_verdicts(&self, input: &Input<'_, Carry, Config>, body: &str) -> Vec<Effect> {
        let Ok(Verdicts { offer, tried }) = serde_json::from_str(body) else {
            return vec![];
        };
        ask_for(AskKind::Health, input.carried.stamp.as_deref(), &offer, &tried)
            .map(|ask| asking(&ask))
            .into_iter()
            .collect()
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const ROWS: &'static [Row] = &[Row::Map("unhealthy"), Row::Field("stamp")];
    const HEARS: &'static [&'static str] = &[VERDICTS];

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn period_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let raw = values.get(NOTIFY_AGE)?;
        Ok(Config {
            notify_age_s: raw
                .trim()
                .parse()
                .map_err(|_| format!("{NOTIFY_AGE} must be a whole number of seconds, got {raw:?}"))?,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let unchanged = |effects: Vec<Effect>, next_wake_ms| Decision {
            effects,
            carry: input.carried.clone(),
            next_wake_ms,
        };
        match input.event {
            Event::Woke => unchanged(
                vec![Effect::Probe(Request {
                    name: HEALTH.into(),
                    key: String::new(),
                    input: String::new(),
                    deadline_ms: DEADLINE_MS,
                })],
                Some(input.now_ms + CADENCE_MS),
            ),
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(body),
            } if asked.name == HEALTH => self.on_health(input, body),
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(_),
            } => match asked_of(asked) {
                Some(ask) if ask.kind == AskKind::Health => Decision {
                    effects: vec![],
                    carry: Carry {
                        stamp: Some(ask.fingerprint),
                        ..input.carried.clone()
                    },
                    next_wake_ms: None,
                },
                _ => unchanged(vec![], None),
            },
            Event::Heard { tag, body } if tag == VERDICTS => {
                unchanged(self.on_verdicts(input, body), None)
            }
            Event::Heard { .. } | Event::Answered { .. } => unchanged(vec![], None),
        }
    }
}

#[cfg(test)]
mod tests {
    use decider::{Asked, Facts};

    use super::*;

    const AGE: u64 = 1_800;
    const NOW_S: u64 = 1_000_000;

    fn cfg() -> Config {
        Config { notify_age_s: AGE }
    }

    fn facts(halted: bool, health: &[(&str, Health)]) -> String {
        let mut f = HealthFacts {
            halted,
            ..HealthFacts::default()
        };
        for (row, h) in health {
            f.health.insert(row.to_string(), h.clone());
            f.units
                .insert(format!("spira-{row}-prod.service"), ("inactive".into(), 0));
        }
        serde_json::to_string(&f).unwrap()
    }

    fn degraded(why: &str) -> Health {
        Health::Degraded(why.into())
    }

    fn turn(event: &Event, carried: &Carry, now_s: u64) -> Decision<Carry> {
        Decide.decide(&Input {
            event,
            now_ms: now_s * 1000,
            facts: Ok(&Facts::default()),
            delivered: &[],
            carried,
            config: &cfg(),
        })
    }

    fn seen(body: String) -> Event {
        Event::Answered {
            asked: Asked {
                name: HEALTH.into(),
                input: String::new(),
            },
            outcome: Outcome::Succeeded(body),
        }
    }

    fn offer_of(d: &Decision<Carry>) -> Option<Offer> {
        d.effects.iter().find_map(|e| match e {
            Effect::Emit { body, .. } => serde_json::from_str(body).ok(),
            _ => None,
        })
    }

    fn down() -> String {
        facts(false, &[("pool", degraded("unit is inactive — no writer"))])
    }

    #[test_id(t24otqw)]
    #[test]
    fn a_wake_asks_the_source_for_the_health_and_arms_the_next_look_a_cadence_ahead() {
        let d = turn(&Event::Woke, &Carry::default(), NOW_S);
        let [Effect::Probe(r)] = &d.effects[..] else {
            panic!("one read: {:?}", d.effects);
        };
        assert_eq!(r.name, "source-watchers.health");
        assert_eq!(d.next_wake_ms, Some(NOW_S * 1000 + CADENCE_MS));
    }

    #[test_id(tglrn60)]
    #[test]
    fn a_degraded_row_seen_for_the_first_time_starts_its_clock_and_asks_nothing() {
        let d = turn(&seen(down()), &Carry::default(), NOW_S);
        assert!(d.effects.is_empty());
        assert_eq!(d.carry.unhealthy["pool"], NOW_S);
        assert_eq!(d.next_wake_ms, Some(NOW_S * 1000 + CADENCE_MS));
    }

    #[test_id(tlqxvfc)]
    #[test]
    fn a_clock_that_runs_out_before_the_next_look_wakes_the_decider_when_it_does() {
        let carried = Carry {
            unhealthy: [("pool".to_string(), NOW_S + 100 - AGE)].into(),
            stamp: None,
        };
        let d = turn(&seen(down()), &carried, NOW_S);
        assert_eq!(d.next_wake_ms, Some((NOW_S + 100) * 1000));
    }

    #[test_id(tu1jym2)]
    #[test]
    fn a_row_degraded_for_the_notify_age_is_offered_with_its_unit_in_the_evidence() {
        let first = turn(&seen(down()), &Carry::default(), NOW_S);
        let d = turn(&seen(down()), &first.carry, NOW_S + AGE);
        let offer = offer_of(&d).expect("offered");
        assert_eq!(offer.from, AskKind::Health);
        let c = &offer.candidates[0];
        assert!(c.evidence.contains("pool — DEGRADED for 30m: unit is inactive — no writer"));
        assert!(c.evidence.contains("spira-pool-prod.service, restarted 0 time(s) by systemd"));
        assert!(c.payload.contains("unit spira-pool-prod.service is inactive"));
        assert!(offer_of(&turn(&seen(down()), &first.carry, NOW_S + AGE - 1)).is_none());
    }

    #[test_id(t8ud7wq)]
    #[test]
    fn a_row_that_is_well_again_clears_its_clock_and_its_stamp() {
        let carried = Carry {
            unhealthy: [("pool".to_string(), 1)].into(),
            stamp: Some("s".into()),
        };
        let d = turn(&seen(facts(false, &[("pool", Health::Ok)])), &carried, NOW_S);
        assert!(d.carry.unhealthy.is_empty() && d.carry.stamp.is_none());
    }

    #[test_id(tz2dpcr)]
    #[test]
    fn a_halt_clears_the_unhealthy_clocks_and_offers_nothing() {
        let carried = Carry {
            unhealthy: [("pool".to_string(), 1)].into(),
            stamp: None,
        };
        let d = turn(
            &seen(facts(true, &[("pool", degraded("unit is inactive — no writer"))])),
            &carried,
            NOW_S + 10 * AGE,
        );
        assert!(d.carry.unhealthy.is_empty());
        assert!(d.effects.is_empty());
        assert_eq!(d.next_wake_ms, Some((NOW_S + 10 * AGE) * 1000 + CADENCE_MS));
    }

    #[test_id(tjvf0bj)]
    #[test]
    fn an_unhealthy_row_is_asked_about_once_while_it_stands_and_again_when_its_reason_changes() {
        let first = turn(&seen(down()), &Carry::default(), NOW_S);
        let offer = offer_of(&turn(&seen(down()), &first.carry, NOW_S + AGE)).unwrap();
        let ask = ask_for(AskKind::Health, None, &offer, &[]).unwrap();
        let accepted = turn(
            &Event::Answered {
                asked: Asked {
                    name: watcher_pure::facts::ASK.into(),
                    input: serde_json::to_string(&ask).unwrap(),
                },
                outcome: Outcome::Succeeded("asked".into()),
            },
            &first.carry,
            NOW_S + AGE,
        );
        assert_eq!(accepted.carry.stamp.as_deref(), Some(ask.fingerprint.as_str()));
        assert!(offer_of(&turn(&seen(down()), &accepted.carry, NOW_S + AGE + 300)).is_none());
        let changed = facts(false, &[("pool", degraded("the probe was still running"))]);
        assert!(offer_of(&turn(&seen(changed), &accepted.carry, NOW_S + AGE + 300)).is_some());
    }

    #[test_id(tg90lnm)]
    #[test]
    fn an_ask_that_was_refused_is_asked_again_and_its_verdicts_become_one_ask() {
        let first = turn(&seen(down()), &Carry::default(), NOW_S);
        let offer = offer_of(&turn(&seen(down()), &first.carry, NOW_S + AGE)).unwrap();
        let heard = Event::Heard {
            tag: VERDICTS.into(),
            body: serde_json::to_string(&Verdicts { offer: offer.clone(), tried: vec![] }).unwrap(),
        };
        let d = turn(&heard, &first.carry, NOW_S + AGE);
        let [Effect::Request(r)] = &d.effects[..] else {
            panic!("one ask: {:?}", d.effects);
        };
        assert_eq!(r.name, "source-watchers.ask");
        let ask: watcher_pure::facts::Ask = serde_json::from_str(&r.input).unwrap();
        assert_eq!(ask.subject, watcher_pure::text::HEALTH_SUBJECT);
        let refused = turn(
            &Event::Answered {
                asked: Asked { name: r.name.clone(), input: r.input.clone() },
                outcome: Outcome::Failed("mail refused".into()),
            },
            &first.carry,
            NOW_S + AGE,
        );
        assert_eq!(refused.carry, first.carry);
        assert!(offer_of(&turn(&seen(down()), &refused.carry, NOW_S + AGE + 300)).is_some());
    }

    #[test_id(tswt6ii)]
    #[test]
    fn a_source_reported_down_asks_nothing_and_changes_nothing() {
        let carried = Carry {
            unhealthy: [("pool".to_string(), 1)].into(),
            stamp: Some("s".into()),
        };
        for outcome in [
            Outcome::Failed("source-watchers exited: exit status: 1".into()),
            Outcome::TimedOut { lost_at_restart: true },
        ] {
            let d = turn(
                &Event::Answered {
                    asked: Asked { name: HEALTH.into(), input: String::new() },
                    outcome,
                },
                &carried,
                NOW_S,
            );
            assert!(d.effects.is_empty());
            assert_eq!(d.carry, carried);
        }
    }

    #[test_id(t239g2w)]
    #[test]
    fn a_row_that_leaves_the_facts_takes_its_clock_with_it() {
        let carried = Carry {
            unhealthy: [("gone".to_string(), 1)].into(),
            stamp: None,
        };
        let d = turn(&seen(facts(false, &[])), &carried, NOW_S);
        assert!(d.carry.unhealthy.is_empty());
    }
}
