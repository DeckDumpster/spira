//! ROWLESS BEADS: an open bead with no lifecycle row can never be claimed. Each sweep after the
//! first full one looks only at beads created since the last check and those already missing; a
//! full sweep of every live bead runs once per full-sweep interval.

use decider::{Ask, Decider, Decision, Input, Values};
use serde::{Deserialize, Serialize};

use crate::host_checks_wire::{turn, Carry, Cond, Probe, Reading};
use crate::sentinel_wire::EVERY_MS;

pub const NAME: &str = "rowless-beads-check";
/// The message that sweeps the store for open beads with no lifecycle row.
pub const READ: &str = "source-disk.rowless.read";
pub const REFERENCE: &str = "incident:lifecycle-rowless-beads";
const MAX_FILE: &str = "SPIRA_CONDITIONS_MAX_FILE";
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
    pub cap: usize,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub max_file: usize,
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

pub fn cond(missing: &[String], cap: usize, sustain_secs: i64) -> Option<Cond> {
    if missing.is_empty() {
        return None;
    }
    let shown: Vec<&str> = missing
        .iter()
        .take(cap.max(1))
        .map(String::as_str)
        .collect();
    let more = missing.len() - shown.len();
    Some(Cond {
        key: "rowless-beads".into(),
        reference: REFERENCE.into(),
        title: "LIFECYCLE: open beads have no lifecycle row and can never be claimed".into(),
        body: format!(
            "{} open bead(s) have no lifecycle record so no builder can claim them: {}{}.\n\nA creation path did not run `spira-lc create-bead`. Create the rows (`spira-lc create-bead <id>`) and find the path that filed them.\n",
            missing.len(),
            shown.join(", "),
            if more > 0 { format!(" (+{more} more)") } else { String::new() }
        ),
        priority: 0,
        sustain_secs,
    })
}

/// The condition `seen` makes and the sweep it leaves; a store that did not answer is unknown.
pub fn reading(seen: Seen, own: &Own) -> (Reading, Own) {
    let Ok(missing) = seen.missing else {
        return (Reading::Unknown, own.clone());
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
    let standing = cond(&next.missing, seen.limits.cap, seen.limits.sustain_secs);
    (
        Reading::Standing(standing.into_iter().collect()),
        Own {
            sweep: Some(next),
            full_secs: seen.limits.full_secs,
        },
    )
}

#[derive(Clone, Debug, Default)]
pub struct Decide;

impl Probe for Decide {
    const FACT: &'static str = READ;
    const CAUSE: &'static str = "rowless-beads";
    type Config = Config;
    type Own = Own;

    fn ask(_: &Config, own: &Own, now_s: i64) -> String {
        serde_json::to_string(&plan(own, now_s)).unwrap_or_default()
    }

    fn reading(_: &Config, body: &str, own: &Own, _: i64) -> Result<(Reading, Own), String> {
        let seen: Seen = serde_json::from_str(body).map_err(|e| format!("{READ}: {e}"))?;
        Ok(reading(seen, own))
    }

    fn max_file(cfg: &Config) -> usize {
        cfg.max_file
    }

    /// A sweep that moved only its check time is not journaled: a restart that reads an older
    /// one only looks further back.
    fn unjournaled(was: &Own, next: &Own, _: i64) -> bool {
        match (&was.sweep, &next.sweep) {
            (Some(a), Some(b)) => {
                a.last_check != b.last_check
                    && was.full_secs == next.full_secs
                    && (a.last_full, a.watermark, &a.missing)
                        == (b.last_full, b.watermark, &b.missing)
            }
            _ => false,
        }
    }
}

impl Decider for Decide {
    type State = Carry<Own>;
    type Config = Config;

    fn min_gap_ms(_: &Config) -> u64 {
        EVERY_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let raw = values.get(MAX_FILE)?;
        let max_file = raw
            .trim()
            .parse::<i64>()
            .map_err(|e| format!("{MAX_FILE} must be a number, got {raw:?}: {e}"))?;
        Ok(Config {
            max_file: max_file.max(1) as usize,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry<Own>, Config>) -> Decision<Carry<Own>> {
        turn::<Decide>(input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_checks_wire::{CondAct, CONDITION, NOTED};
    use decider::{Asked, Effect, Event, Outcome};

    const SUSTAIN: i64 = 300;

    fn limits() -> Limits {
        Limits {
            cap: 20,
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

    fn swept(carried: &Carry<Own>, now_s: i64, missing: &[&str]) -> Event {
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

    fn turn_at(event: &Event, now_s: i64, carried: &Carry<Own>) -> Decision<Carry<Own>> {
        Decide.decide(&Input {
            event,
            now_ms: now_s as u64 * 1000,
            facts: Ok(&decider::Facts::default()),
            delivered: &[],
            carried,
            config: &Config { max_file: 3 },
        })
    }

    fn acts(d: &Decision<Carry<Own>>) -> Vec<CondAct> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == CONDITION => serde_json::from_str(&r.input).ok(),
                _ => None,
            })
            .collect()
    }

    #[test_id(trywyyc)]
    #[test]
    fn one_rowless_bead_raises_once_it_has_stood_the_sustain_and_not_a_second_before() {
        let t0 = 1_000_000;
        let first = turn_at(
            &swept(&Carry::default(), t0, &["sp-a"]),
            t0,
            &Carry::default(),
        );
        assert!(acts(&first).is_empty(), "{:?}", first.effects);
        let early = t0 + SUSTAIN - 1;
        let before = turn_at(&swept(&first.carry, early, &["sp-a"]), early, &first.carry);
        assert!(acts(&before).is_empty(), "{:?}", before.effects);
        let due = t0 + SUSTAIN;
        let at = turn_at(&swept(&before.carry, due, &["sp-a"]), due, &before.carry);
        let [CondAct::Raise {
            reference,
            body,
            priority,
            ..
        }] = &acts(&at)[..]
        else {
            panic!("{:?}", at.effects)
        };
        assert_eq!((reference.as_str(), *priority), (REFERENCE, 0));
        assert!(
            body.contains("1 open bead(s)") && body.contains("sp-a"),
            "{body}"
        );
    }

    #[test_id(tv4q8x3)]
    #[test]
    fn a_sweep_that_finds_none_clears_the_raised_condition() {
        let t0 = 1_000_000;
        let over = turn_at(
            &swept(&Carry::default(), t0, &["sp-a"]),
            t0,
            &Carry::default(),
        );
        let due = t0 + SUSTAIN;
        let raise = turn_at(&swept(&over.carry, due, &["sp-a"]), due, &over.carry);
        let [Effect::Request(r), Effect::CarryUnjournaled] = &raise.effects[..] else {
            panic!("{:?}", raise.effects)
        };
        let raised = turn_at(
            &answered(CONDITION, &r.input, Outcome::Succeeded(NOTED.into())),
            due,
            &raise.carry,
        );
        let none = turn_at(
            &swept(&raised.carry, due + 120, &[]),
            due + 120,
            &raised.carry,
        );
        let [CondAct::Clear { reference, .. }] = &acts(&none)[..] else {
            panic!("{:?}", none.effects)
        };
        assert_eq!(reference, REFERENCE);
    }

    #[test_id(taqk28t)]
    #[test]
    fn a_source_reported_down_or_a_store_that_did_not_answer_raises_clears_and_moves_nothing() {
        let t0 = 1_000_000;
        let raised = Carry {
            standing: crate::host_checks_wire::Standing {
                filed: [("rowless-beads".to_string(), REFERENCE.to_string())].into(),
                ..Default::default()
            },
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
            asked: plan(&raised.own, t0 + 120),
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
            let d = turn_at(&event, t0 + 120, &raised);
            assert!(d.effects.is_empty(), "{:?}", d.effects);
            assert_eq!(d.carry, raised);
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
        assert_eq!(woke.next_wake_ms, Some(1_000_000 + EVERY_MS));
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

    #[test_id(tq5bng9)]
    #[test]
    fn the_declared_key_is_read_as_a_number_and_one_that_is_not_is_refused_by_name() {
        let cfg = Decide::configure(&Values::of([(MAX_FILE, "4")])).unwrap();
        assert_eq!(cfg, Config { max_file: 4 });
        let refused = Decide::configure(&Values::of([(MAX_FILE, "x")])).unwrap_err();
        assert!(refused.contains(MAX_FILE), "{refused}");
    }
}
