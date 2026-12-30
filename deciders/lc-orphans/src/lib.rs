//! LC ORPHANS: a bead IN_DELIVERY that no open batch names. The store's dry run of the requeue
//! arrives as a fact; the live rounds are the host program's answer, and the step is the apply
//! for the first orphan that spares every round that is live or whose liveness was not delivered.

use decider::{Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Row, Values};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use unit_model::{RoundAsk, RoundsAsk, RoundsLive, UNIT_LIVE_ROUNDS};

use crate::row_hysteresis::{self as hysteresis, Keep, Limits, Reading};

pub const NAME: &str = "lc-orphans";
const DRY_RUN: &str = "dry-run";
const ACTOR: &str = "reconciler";
/// How long the host program may take to say which rounds are live.
const LIVE_DEADLINE_MS: u64 = 5_000;
const ROW: hysteresis::Row = hysteresis::Row {
    name: NAME,
    resource: "delivery-items",
    verb: "requeue-item",
    frees: false,
};

#[derive(Clone, Debug)]
pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![Ask::read(
                DRY_RUN,
                ["requeue-orphans", "--actor", ACTOR]
                    .map(decider::Arg::text)
                    .to_vec(),
            )],
        }
    }
}

/// The orphan a probe of the host program was asked for, and the probe's input, which its answer
/// repeats.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pending {
    pub only: String,
    pub asked: String,
}

/// Carried between turns: the row's history, and the probe whose answer is awaited.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub keep: Keep,
    pub pending: Option<Pending>,
}

/// The orphans the dry run named, and the rounds they are in, each with its repository.
#[derive(Debug, PartialEq)]
struct Orphans {
    ids: Vec<String>,
    rounds: Vec<RoundAsk>,
}

fn dry_run(printed: &str) -> Result<Orphans, String> {
    let seen: Value = serde_json::from_str(printed.trim())
        .map_err(|_| "spira-lc requeue-orphans gave no readable answer".to_string())?;
    let orphans = seen["orphans"]
        .as_array()
        .ok_or("spira-lc requeue-orphans named no orphans field")?;
    let rounds = seen["repos"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(batch, repo)| {
            Some(RoundAsk {
                repo: repo.as_str()?.to_string(),
                batch: batch.clone(),
            })
        })
        .collect();
    Ok(Orphans {
        ids: orphans
            .iter()
            .filter_map(|o| o.as_str().map(str::to_string))
            .collect(),
        rounds,
    })
}

fn apply(now: u64, only: &str, spared: &[&str]) -> Effect {
    let mut argv = vec![
        "requeue-orphans",
        "--actor",
        ACTOR,
        "--apply",
        "--only",
        only,
    ];
    for batch in spared {
        argv.extend(["--live-round", batch]);
    }
    Effect::Request(Request::store_call(
        &format!("{NAME}:{now}"),
        &argv,
        hysteresis::CALL_DEADLINE_MS,
    ))
}

/// The rounds not delivered as idle: a round the host program said nothing of is spared.
fn spared<'a>(asked: &'a RoundsAsk, outcome: &Outcome) -> Vec<&'a str> {
    let delivered: Option<RoundsLive> = match outcome {
        Outcome::Succeeded(body) => serde_json::from_str(body).ok(),
        _ => None,
    };
    asked
        .rounds
        .iter()
        .filter(|r| {
            delivered.as_ref().is_none_or(|d| {
                d.rounds
                    .iter()
                    .find(|l| l.batch == r.batch)
                    .is_none_or(|l| l.live)
            })
        })
        .map(|r| r.batch.as_str())
        .collect()
}

impl Decide {
    fn woke(&self, input: &Input<'_, Carry, Limits>) -> Decision<Carry> {
        let (now, limits) = (input.now_ms, input.config);
        let mut keep = input.carried.keep.clone();
        let mut pending = input.carried.pending.clone();
        let mut first = None;
        let reading = match input.facts {
            Err(why) => Reading::Unreadable(why.to_string()),
            Ok(facts) => match facts.read(DRY_RUN).and_then(dry_run) {
                Ok(found) => {
                    keep.what = format!("orphaned rows: {}", hysteresis::named(&found.ids));
                    first = found.ids.first().cloned().map(|id| (id, found.rounds));
                    Reading::Gap(found.ids.len() as f64)
                }
                Err(why) => Reading::Unreadable(why),
            },
        };
        let (effects, due) = hysteresis::advance(&mut keep, now, reading, &ROW, limits, |_| {
            let (id, rounds) = first?;
            if rounds.is_empty() {
                return Some(apply(now, &id, &[]));
            }
            let asked = serde_json::to_string(&RoundsAsk { rounds }).unwrap_or_default();
            pending = Some(Pending {
                only: id,
                asked: asked.clone(),
            });
            Some(Effect::Probe(Request {
                name: UNIT_LIVE_ROUNDS.into(),
                key: format!("{NAME}:{now}:live"),
                input: asked,
                deadline_ms: LIVE_DEADLINE_MS,
            }))
        });
        Decision {
            effects,
            carry: Carry { keep, pending },
            next_wake_ms: due,
        }
    }

    fn answered(
        &self,
        input: &Input<'_, Carry, Limits>,
        asked: &Asked,
        outcome: &Outcome,
    ) -> Decision<Carry> {
        let mut keep = input.carried.keep.clone();
        let mut effects = vec![];
        if asked.name == UNIT_LIVE_ROUNDS {
            let rounds: RoundsAsk = serde_json::from_str(&asked.input).unwrap_or_default();
            if let Some(p) = input
                .carried
                .pending
                .as_ref()
                .filter(|p| p.asked == asked.input)
            {
                effects.push(apply(input.now_ms, &p.only, &spared(&rounds, outcome)));
            }
        } else if hysteresis::is_raise(&asked.input) && !matches!(outcome, Outcome::Succeeded(_)) {
            keep.handoff_refused();
        }
        Decision {
            effects,
            carry: Carry {
                keep,
                pending: input
                    .carried
                    .pending
                    .clone()
                    .filter(|p| p.asked != asked.input),
            },
            next_wake_ms: None,
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Limits;

    fn period_ms(config: &Limits) -> u64 {
        config.backstop_ms
    }
    const ROWS: &'static [Row] = &[];

    fn configure(values: &Values) -> Result<Limits, String> {
        Limits::configure(values)
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Limits>) -> Decision<Carry> {
        match input.event {
            Event::Woke => self.woke(input),
            Event::Answered { asked, outcome } => self.answered(input, asked, outcome),
            Event::Heard { .. } => Decision {
                effects: vec![],
                carry: input.carried.clone(),
                next_wake_ms: None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use decider::Facts;

    use super::*;
    use crate::row_hysteresis::fixture::*;

    fn facts(dry_run: &str) -> Facts {
        Facts {
            reads: BTreeMap::from([(DRY_RUN.into(), dry_run.into())]),
            ..Facts::default()
        }
    }

    fn one_orphan() -> String {
        r#"{"orphans":["sp-a"],"repos":{"b1":"r"}}"#.into()
    }

    fn woke(now: u64, carried: &Carry, facts: Result<&Facts, &str>) -> Decision<Carry> {
        Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: now,
            facts,
            delivered: &[],
            carried,
            config: &limits(),
        })
    }

    fn live_asked() -> Asked {
        Asked {
            name: UNIT_LIVE_ROUNDS.into(),
            input: serde_json::to_string(&RoundsAsk {
                rounds: vec![RoundAsk {
                    repo: "r".into(),
                    batch: "b1".into(),
                }],
            })
            .unwrap(),
        }
    }

    /// The turn that hears the host program's answer, with the first turn's carry.
    fn heard(outcome: Outcome) -> Vec<Vec<String>> {
        let first = woke(1_000, &Carry::default(), Ok(&facts(&one_orphan())));
        let d = Decide::default().decide(&Input {
            event: &Event::Answered {
                asked: live_asked(),
                outcome,
            },
            now_ms: 1_001,
            facts: Ok(&Facts::default()),
            delivered: &[],
            carried: &first.carry,
            config: &limits(),
        });
        calls(&d.effects)
    }

    fn answer(live: Option<bool>) -> Outcome {
        let rounds = live
            .map(|live| {
                vec![unit_model::RoundLive {
                    batch: "b1".into(),
                    live,
                    unread: None,
                }]
            })
            .unwrap_or_default();
        Outcome::Succeeded(serde_json::to_string(&RoundsLive { rounds }).unwrap())
    }

    fn argv(words: &[&str]) -> Vec<Vec<String>> {
        vec![words.iter().map(|w| w.to_string()).collect()]
    }

    const APPLY: [&str; 6] = [
        "requeue-orphans",
        "--actor",
        "reconciler",
        "--apply",
        "--only",
        "sp-a",
    ];

    #[test_id(tpsa6rv)]
    #[test]
    fn a_wake_with_an_orphan_asks_the_host_program_which_of_its_rounds_are_live() {
        let d = woke(1_000, &Carry::default(), Ok(&facts(&one_orphan())));
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, UNIT_LIVE_ROUNDS);
        let asked: RoundsAsk = serde_json::from_str(&p.input).unwrap();
        assert_eq!(
            asked.rounds,
            [RoundAsk {
                repo: "r".into(),
                batch: "b1".into()
            }]
        );
        assert_eq!(
            d.carry.pending.as_ref().map(|p| p.only.as_str()),
            Some("sp-a")
        );
    }

    #[test_id(t0iuz49)]
    #[test]
    fn a_second_wake_before_the_answer_leaves_the_orphan_the_answer_is_for_in_the_carry() {
        let first = woke(1_000, &Carry::default(), Ok(&facts(&one_orphan())));
        let other = facts(r#"{"orphans":["sp-z","sp-a"],"repos":{"b1":"r"}}"#);
        let second = woke(1_500, &first.carry, Ok(&other));
        assert!(second.effects.is_empty(), "{:?}", second.effects);
        assert_eq!(second.carry.pending, first.carry.pending);
        let answered = Decide::default().decide(&Input {
            event: &Event::Answered {
                asked: live_asked(),
                outcome: answer(Some(false)),
            },
            now_ms: 1_501,
            facts: Ok(&Facts::default()),
            delivered: &[],
            carried: &second.carry,
            config: &limits(),
        });
        assert_eq!(calls(&answered.effects), argv(&APPLY));
        assert_eq!(answered.carry.pending, None);
    }

    #[test_id(tf2dx8r)]
    #[test]
    fn an_answer_to_a_probe_other_than_the_one_awaited_applies_nothing() {
        let first = woke(1_000, &Carry::default(), Ok(&facts(&one_orphan())));
        let stale = Asked {
            name: UNIT_LIVE_ROUNDS.into(),
            input: r#"{"rounds":[]}"#.into(),
        };
        let d = Decide::default().decide(&Input {
            event: &Event::Answered {
                asked: stale,
                outcome: answer(Some(false)),
            },
            now_ms: 1_001,
            facts: Ok(&Facts::default()),
            delivered: &[],
            carried: &first.carry,
            config: &limits(),
        });
        assert!(d.effects.is_empty(), "{:?}", d.effects);
        assert_eq!(d.carry.pending, first.carry.pending);
    }

    #[test_id(t6gsdo9)]
    #[test]
    fn a_round_the_host_program_says_is_live_is_spared_by_the_apply() {
        let mut want = APPLY.to_vec();
        want.extend(["--live-round", "b1"]);
        assert_eq!(heard(answer(Some(true))), argv(&want));
    }

    #[test_id(tsfoxfa)]
    #[test]
    fn a_round_the_host_program_said_nothing_of_is_spared_by_the_apply() {
        let mut want = APPLY.to_vec();
        want.extend(["--live-round", "b1"]);
        assert_eq!(heard(answer(None)), argv(&want));
        assert_eq!(
            heard(Outcome::Failed("worker-host is not running".into())),
            argv(&want)
        );
        assert_eq!(
            heard(Outcome::TimedOut {
                lost_at_restart: false
            }),
            argv(&want)
        );
    }

    #[test_id(teo4o16)]
    #[test]
    fn a_round_the_host_program_says_is_idle_carries_no_live_round() {
        assert_eq!(heard(answer(Some(false))), argv(&APPLY));
    }

    #[test_id(tjuypui)]
    #[test]
    fn an_orphan_in_no_known_round_is_applied_with_no_probe() {
        let d = woke(
            1_000,
            &Carry::default(),
            Ok(&facts(r#"{"orphans":["sp-a"],"repos":{}}"#)),
        );
        assert_eq!(calls(&d.effects), argv(&APPLY));
    }

    #[test_id(tix9efc)]
    #[test]
    fn a_dry_run_that_cannot_be_read_applies_nothing_and_is_handed_on_past_the_grace() {
        for printed in ["", "not json", r#"{"repos":{}}"#] {
            let d = woke(1_000, &Carry::default(), Ok(&facts(printed)));
            assert!(
                d.effects.is_empty() && d.carry.keep.awaiting.is_none(),
                "{printed}: {:?}",
                d.effects
            );
            let later = woke(1_000 + GRACE_MS, &d.carry, Ok(&facts(printed)));
            assert_eq!(incidents(&later.effects).len(), 1, "{printed}");
        }
        let none = woke(1_000, &Carry::default(), Err("store down"));
        assert!(none.effects.is_empty());
    }

    #[test_id(ts5ewm1)]
    #[test]
    fn no_orphan_is_no_step() {
        let d = woke(
            1_000,
            &Carry::default(),
            Ok(&facts(r#"{"orphans":[],"repos":{}}"#)),
        );
        assert!(d.effects.is_empty() && d.carry.keep == Keep::default());
    }

    #[test_id(tsg8z5q)]
    #[test]
    fn steps_that_leave_the_orphan_in_place_are_handed_to_an_incident_at_the_count() {
        let f = facts(&one_orphan());
        let mut carried = Carry::default();
        let mut at = 1_000;
        let mut raised = vec![];
        for _ in 0..4 * HANDOFF as usize {
            let d = woke(at, &carried, Ok(&f));
            raised.extend(incidents(&d.effects));
            carried = Carry {
                pending: None,
                ..d.carry
            };
            at += 10 * BACKSTOP_MS;
        }
        assert_eq!(raised.len(), 1, "{raised:?}");
        assert_eq!(raised[0].0, "reconciler:lc-orphans");
    }
}
