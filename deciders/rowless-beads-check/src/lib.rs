//! ROWLESS BEADS: an open bead with no lifecycle row can never be claimed. Each sweep after the
//! first full one looks only at beads created since the last check and those already missing; a
//! full sweep of every live bead runs once per full-sweep interval. The check raises nothing:
//! `spira-rowless-items` reads the count each sweep's read pushes.

use decider::{Ask, Decider, Decision, Effect, Event, Input, Outcome, Values};
use serde::{Deserialize, Serialize};

use crate::sentinel_wire::{read, EVERY_MS};

pub const NAME: &str = "rowless-beads-check";
/// The message that sweeps the store for open beads with no lifecycle row.
pub const READ: &str = "source-disk.rowless.read";
/// How far before the last check a partial sweep reaches back, for clock skew.
const OVERLAP_SECS: i64 = 120;

/// What the source is asked to sweep.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    /// Epoch seconds the sweep was asked at; the sweep is dated by it.
    pub at: i64,
    /// `None`: every live bead; `Some(t)`: only beads created after `t`.
    pub created_after: Option<i64>,
    /// The beads the last sweep found missing, looked at again.
    pub carried: Vec<String>,
    /// The planning watermark the last sweep read.
    pub watermark: Option<u64>,
}

/// The configuration the source reads from its environment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    pub sustain_secs: i64,
    pub full_secs: i64,
}

/// What a sweep found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub asked: Plan,
    pub watermark: Option<u64>,
    /// The watermark did not move since the last sweep, so no new bead was listed: only the
    /// carried ones were looked at again.
    pub unmoved: bool,
    /// The candidates with no lifecycle row, sorted; Err when the store did not answer.
    pub missing: Result<Vec<String>, String>,
    pub limits: Limits,
}

/// The last sweep.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sweep {
    pub last_full: i64,
    pub last_check: i64,
    pub watermark: Option<u64>,
    pub missing: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Own {
    pub sweep: Option<Sweep>,
    /// The full-sweep interval the last reading carried.
    pub full_secs: i64,
}

/// What the check keeps.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub own: Own,
    /// Since when a bead has been missing, while one is.
    pub missing_since: Option<i64>,
}

/// The sweep due at `now` after `own`'s.
pub fn plan(own: &Own, now: i64) -> Plan {
    match &own.sweep {
        Some(p)
            if now >= p.last_full && now - p.last_full < own.full_secs && now >= p.last_check =>
        {
            Plan {
                at: now,
                created_after: Some(p.last_check - OVERLAP_SECS),
                carried: p.missing.clone(),
                watermark: p.watermark,
            }
        }
        _ => Plan {
            at: now,
            created_after: None,
            carried: vec![],
            watermark: own.sweep.as_ref().and_then(|p| p.watermark),
        },
    }
}

/// The sweep `seen` leaves; a store that did not answer leaves the last one.
pub fn swept_to(seen: Seen, own: &Own) -> Own {
    let Ok(missing) = seen.missing else {
        return own.clone();
    };
    let now = seen.asked.at;
    let prior = own.sweep.as_ref();
    let next = Sweep {
        last_full: match seen.asked.created_after {
            None => now,
            Some(_) => prior.map_or(now, |p| p.last_full),
        },
        last_check: match prior {
            Some(p) if seen.unmoved => p.last_check,
            _ => now,
        },
        watermark: seen.watermark,
        missing,
    };
    Own {
        sweep: Some(next),
        full_secs: seen.limits.full_secs,
    }
}

/// When to sweep again with no event: once, when a missing bead has stood the sustain window. A
/// row written meanwhile then leaves the pushed count.
fn look_again(carry: &mut Carry, sustain_secs: i64, now_ms: u64) -> Option<u64> {
    let now_s = (now_ms / 1000) as i64;
    if carry.own.sweep.as_ref().is_none_or(|s| s.missing.is_empty()) {
        carry.missing_since = None;
        return None;
    }
    let since = *carry.missing_since.get_or_insert(now_s);
    let at = since.saturating_add(sustain_secs);
    (at > now_s).then(|| at as u64 * 1000)
}

/// A sweep that moved only its check time is not journaled: a restart that reads an older one
/// only looks further back.
fn unjournaled(was: &Own, next: &Own) -> bool {
    match (&was.sweep, &next.sweep) {
        (Some(a), Some(b)) => {
            a.last_check != b.last_check
                && was.full_secs == next.full_secs
                && (a.last_full, a.watermark, &a.missing) == (b.last_full, b.watermark, &b.missing)
        }
        _ => false,
    }
}

#[derive(Clone, Debug, Default)]
pub struct Decide;

impl Decider for Decide {
    type State = Carry;
    type Config = ();

    fn min_gap_ms(_: &()) -> u64 {
        EVERY_MS
    }

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, ()>) -> Decision<Carry> {
        let mut d = Decision {
            effects: vec![],
            carry: input.carried.clone(),
            next_wake_ms: None,
        };
        match input.event {
            Event::Woke => {
                let asked = plan(&input.carried.own, (input.now_ms / 1000) as i64);
                d.effects = vec![read(READ, &asked)];
            }
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(body),
            } if asked.name == READ => {
                let Ok(seen) = serde_json::from_str::<Seen>(body) else {
                    return d;
                };
                let answered = seen.missing.is_ok();
                let sustain_secs = seen.limits.sustain_secs;
                d.carry.own = swept_to(seen, &input.carried.own);
                if unjournaled(&input.carried.own, &d.carry.own) {
                    d.effects.push(Effect::CarryUnjournaled);
                }
                if answered {
                    d.next_wake_ms = look_again(&mut d.carry, sustain_secs, input.now_ms);
                }
            }
            _ => {}
        }
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use decider::Asked;

    const SUSTAIN: i64 = 300;

    fn limits() -> Limits {
        Limits {
            sustain_secs: SUSTAIN,
            full_secs: 3600,
        }
    }

    fn answered(name: &str, input: &str, outcome: Outcome) -> Event {
        Event::Answered {
            asked: Asked {
                name: name.into(),
                input: input.into(),
            },
            outcome,
        }
    }

    fn swept(carried: &Carry, now_s: i64, missing: &[&str]) -> Event {
        let asked = plan(&carried.own, now_s);
        let seen = Seen {
            asked: asked.clone(),
            watermark: Some(7),
            unmoved: false,
            missing: Ok(missing.iter().map(|s| s.to_string()).collect()),
            limits: limits(),
        };
        answered(
            READ,
            &serde_json::to_string(&asked).unwrap(),
            Outcome::Succeeded(serde_json::to_string(&seen).unwrap()),
        )
    }

    fn turn_at(event: &Event, now_s: i64, carried: &Carry) -> Decision<Carry> {
        Decide.decide(&Input {
            event,
            now_ms: now_s as u64 * 1000,
            facts: Ok(&decider::Facts::default()),
            delivered: &[],
            carried,
            config: &(),
        })
    }

    #[test_id(t93rqrw)]
    #[test]
    fn a_missing_bead_is_swept_again_once_when_it_has_stood_the_sustain_window() {
        let t0 = 1_000_000;
        let first = turn_at(
            &swept(&Carry::default(), t0, &["sp-a"]),
            t0,
            &Carry::default(),
        );
        let due = t0 + SUSTAIN;
        assert_eq!(first.next_wake_ms, Some(due as u64 * 1000));
        let early = turn_at(
            &swept(&first.carry, t0 + 100, &["sp-a"]),
            t0 + 100,
            &first.carry,
        );
        assert_eq!(early.next_wake_ms, first.next_wake_ms);
        let woke = turn_at(&Event::Woke, due, &early.carry);
        let [Effect::Probe(p)] = &woke.effects[..] else {
            panic!("{:?}", woke.effects)
        };
        assert_eq!(p.name, READ);
        let at = turn_at(&swept(&early.carry, due, &["sp-a"]), due, &early.carry);
        assert_eq!(at.next_wake_ms, None);
        let filled = turn_at(&swept(&at.carry, due + 1, &[]), due + 1, &at.carry);
        let again = turn_at(
            &swept(&filled.carry, due + 2, &["sp-b"]),
            due + 2,
            &filled.carry,
        );
        assert_eq!(
            again.next_wake_ms,
            Some((due + 2 + SUSTAIN) as u64 * 1000),
            "a later missing bead starts its own window"
        );
    }

    #[test_id(taqk28t)]
    #[test]
    fn a_source_reported_down_or_a_store_that_did_not_answer_moves_nothing() {
        let t0 = 1_000_000;
        let held = Carry {
            missing_since: Some(t0),
            own: Own {
                sweep: Some(Sweep {
                    last_full: t0,
                    last_check: t0,
                    watermark: Some(3),
                    missing: vec!["sp-a".into()],
                }),
                full_secs: 3600,
            },
        };
        let unanswered = Seen {
            asked: plan(&held.own, t0 + 120),
            watermark: None,
            unmoved: false,
            missing: Err("store unreachable".into()),
            limits: limits(),
        };
        for event in [
            answered(READ, "", Outcome::Failed("source-disk exited".into())),
            answered(
                READ,
                "",
                Outcome::TimedOut {
                    lost_at_restart: false,
                },
            ),
            answered(
                READ,
                "",
                Outcome::Succeeded(serde_json::to_string(&unanswered).unwrap()),
            ),
        ] {
            let d = turn_at(&event, t0 + 120, &held);
            assert!(d.effects.is_empty(), "{:?}", d.effects);
            assert_eq!(d.carry, held);
        }
    }

    #[test_id(tk2u7xw)]
    #[test]
    fn the_first_sweep_is_full_and_the_next_looks_only_since_the_last_check_with_what_was_missing()
    {
        let woke = turn_at(&Event::Woke, 1_000, &Carry::default());
        let [Effect::Probe(p)] = &woke.effects[..] else {
            panic!("{:?}", woke.effects)
        };
        assert_eq!(p.name, READ);
        assert_eq!(woke.next_wake_ms, None);
        let first: Plan = serde_json::from_str(&p.input).unwrap();
        assert_eq!(first.created_after, None);
        let after = turn_at(
            &swept(&Carry::default(), 1_000, &["sp-a"]),
            1_000,
            &Carry::default(),
        );
        let next = plan(&after.carry.own, 1_200);
        assert_eq!(next.created_after, Some(1_000 - OVERLAP_SECS));
        assert_eq!(
            (next.carried, next.watermark),
            (vec!["sp-a".to_string()], Some(7))
        );
        assert_eq!(plan(&after.carry.own, 1_000 + 3600).created_after, None);
    }

    #[test_id(tbpfrrj)]
    #[test]
    fn an_unmoved_watermark_keeps_the_last_check_and_a_sweep_that_moved_only_its_check_skips_the_journal(
    ) {
        let after = turn_at(
            &swept(&Carry::default(), 1_000, &[]),
            1_000,
            &Carry::default(),
        );
        let asked = plan(&after.carry.own, 1_200);
        let seen = Seen {
            asked: asked.clone(),
            watermark: Some(7),
            unmoved: true,
            missing: Ok(vec![]),
            limits: limits(),
        };
        let d = turn_at(
            &answered(
                READ,
                &serde_json::to_string(&asked).unwrap(),
                Outcome::Succeeded(serde_json::to_string(&seen).unwrap()),
            ),
            1_200,
            &after.carry,
        );
        assert_eq!(d.carry.own.sweep.as_ref().unwrap().last_check, 1_000);
        let moved = turn_at(&swept(&after.carry, 1_200, &[]), 1_200, &after.carry);
        assert_eq!(moved.carry.own.sweep.as_ref().unwrap().last_check, 1_200);
        assert_eq!(moved.effects, [Effect::CarryUnjournaled]);
        let found = turn_at(&swept(&after.carry, 1_200, &["sp-b"]), 1_200, &after.carry);
        assert!(!found.effects.contains(&Effect::CarryUnjournaled));
    }
}
