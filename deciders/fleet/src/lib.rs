//! FLEET: the dwarves that should be live are those live plus the work the claim view judged
//! claimable, within the ceiling's headroom. The claim view arrives as a fact and the live count
//! as the host program's answer; the step is a call asked of the sentinel call. What the sentinel call
//! left room to start bounds the work too: a full class or a refusal is no gap.

use decider::{
    Arg, Ask, Asked, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request, Row, Values,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use unit_model::{LiveDwarves, UNIT_LIVE_DWARVES};

use crate::row_hysteresis::{self as hysteresis, Keep, Limits, Reading};
use crate::sentinel_call::{Carry as SentinelCarry, CALL_WANTED, STREAM as SENTINEL_CALL_STREAM};

pub const NAME: &str = "fleet";
pub const CEILING_KEY: &str = "SPIRA_MAX_LIVE_DWARVES";
const SENTINEL_CALL_STREAM_TASK: &str = crate::sentinel_call::NAME;
const CLAIMABLE: &str = "claimable";
const CALL_BODY: &str = r#"{"rune":"reconciler"}"#;
/// How long the host program may take to count the live dwarves.
const LIVE_DEADLINE_MS: u64 = 5_000;
const ROW: hysteresis::Row = hysteresis::Row {
    name: NAME,
    resource: "fleet",
    verb: "fleet",
    frees: false,
};

/// The limits every row reads, and the most dwarves that may be live; unset is no ceiling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub limits: Limits,
    pub ceiling: i64,
}

#[derive(Clone, Debug)]
pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![
                Ask::read(CLAIMABLE, vec![Arg::text("claimable")]),
                Ask::carry(SENTINEL_CALL_STREAM_TASK),
            ],
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub keep: Keep,
}

/// The beads the claim view judged claimable, that hold nothing and that some rune takes.
fn judged_claimable(printed: &str) -> Result<i64, String> {
    let view: Value = serde_json::from_str(printed.trim())
        .map_err(|e| format!("spira-lc claimable: not JSON: {e}"))?;
    let beads = view["beads"]
        .as_array()
        .ok_or("spira-lc claimable: no beads list")?;
    let held = |b: &Value| b["row"]["holds"].as_array().is_some_and(|h| !h.is_empty());
    let taken = |b: &Value| b["runes"].as_array().is_some_and(|r| !r.is_empty());
    Ok(beads
        .iter()
        .filter(|b| b["verdict"].as_str() == Some("claimable") && !held(b) && taken(b))
        .count() as i64)
}

/// What is left of the ceiling after `live`, and the work that can start within it and within `room`.
fn gap(judged: i64, live: i64, ceiling: i64, room: i64) -> i64 {
    judged.min((ceiling - live).max(0)).min(room)
}

/// The sessions the sentinel call's last pass left room to start.
fn scheduler_room(facts: &Facts) -> Result<i64, String> {
    facts
        .carry::<SentinelCarry>(SENTINEL_CALL_STREAM_TASK)?
        .and_then(|c| c.open_room)
        .ok_or_else(|| format!("{SENTINEL_CALL_STREAM_TASK} has not said what room it has"))
}

fn live_count(outcome: &Outcome) -> Result<i64, String> {
    match outcome {
        Outcome::Succeeded(body) => serde_json::from_str::<LiveDwarves>(body)
            .map(|l| l.live as i64)
            .map_err(|e| format!("worker-host: {UNIT_LIVE_DWARVES} answered {body:?}: {e}")),
        Outcome::Failed(why) => Err(format!("worker-host: {UNIT_LIVE_DWARVES}: {why}")),
        Outcome::TimedOut { .. } | Outcome::Shadowed => {
            Err(format!("worker-host: {UNIT_LIVE_DWARVES} was not answered"))
        }
    }
}

impl Decide {
    fn woke(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let now = input.now_ms;
        Decision {
            effects: vec![Effect::Probe(Request {
                name: UNIT_LIVE_DWARVES.into(),
                key: format!("{NAME}:{now}"),
                input: String::new(),
                deadline_ms: LIVE_DEADLINE_MS,
            })],
            carry: input.carried.clone(),
            next_wake_ms: input.carried.keep.next_wake_ms(now, &input.config.limits),
        }
    }

    fn counted(&self, input: &Input<'_, Carry, Config>, outcome: &Outcome) -> Decision<Carry> {
        let (now, config) = (input.now_ms, input.config);
        let mut keep = input.carried.keep.clone();
        let reading = match (input.facts, live_count(outcome)) {
            (Err(why), _) => Reading::Unreadable(why.to_string()),
            (_, Err(why)) => Reading::Unreadable(why),
            (Ok(facts), Ok(live)) => match facts
                .read(CLAIMABLE)
                .and_then(judged_claimable)
                .and_then(|judged| Ok((judged, scheduler_room(facts)?)))
            {
                Ok((judged, room)) => {
                    let short = gap(judged, live, config.ceiling, room);
                    keep.what = format!("{short} fewer sessions live than ready work calls for");
                    Reading::Gap(short as f64)
                }
                Err(why) => Reading::Unreadable(why),
            },
        };
        let (effects, due) =
            hysteresis::advance(&mut keep, now, reading, &ROW, &config.limits, |_| {
                Some(Effect::Emit {
                    stream: SENTINEL_CALL_STREAM.into(),
                    tag: CALL_WANTED.into(),
                    body: CALL_BODY.into(),
                })
            });
        if keep.awaiting.as_ref().is_some_and(|a| a.taken_ms == now) {
            keep.expecting(0.0);
        }
        Decision {
            effects,
            carry: Carry { keep },
            next_wake_ms: due,
        }
    }

    fn answered(
        &self,
        input: &Input<'_, Carry, Config>,
        asked: &Asked,
        outcome: &Outcome,
    ) -> Decision<Carry> {
        if asked.name == UNIT_LIVE_DWARVES {
            return self.counted(input, outcome);
        }
        let mut keep = input.carried.keep.clone();
        if hysteresis::is_raise(&asked.input) && !matches!(outcome, Outcome::Succeeded(_)) {
            keep.handoff_refused();
        }
        Decision {
            effects: vec![],
            carry: Carry { keep },
            next_wake_ms: None,
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    fn period_ms(config: &Config) -> u64 {
        config.limits.backstop_ms
    }
    const ROWS: &'static [Row] = &[];

    fn configure(values: &Values) -> Result<Config, String> {
        let raw = values.get(CEILING_KEY)?;
        let ceiling = match raw.trim() {
            "" => i64::MAX,
            n => n
                .parse::<i64>()
                .map_err(|_| format!("{CEILING_KEY} is not a valid value: {raw:?}"))?,
        };
        Ok(Config {
            limits: Limits::configure(values)?,
            ceiling,
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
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


    use super::*;
    use crate::row_hysteresis::fixture::*;

    fn config(ceiling: &str) -> Config {
        Decide::configure(&values(&[
            (CEILING_KEY, ceiling),
            ("SPIRA_MAX_DWARVES", "9"),
        ]))
        .expect("the fixture's values are good")
    }

    fn view(judged: usize, held: usize) -> String {
        let mut beads: Vec<Value> = (0..judged)
            .map(|i| serde_json::json!({"bead_id": format!("sp-{i}"), "verdict": "claimable", "runes": ["builder"], "row": {"holds": []}}))
            .collect();
        beads.extend((0..held).map(|i| {
            serde_json::json!({"bead_id": format!("sp-h{i}"), "verdict": "claimable", "runes": ["builder"], "row": {"holds": ["wait"]}})
        }));
        beads.push(
            serde_json::json!({"bead_id": "sp-b", "verdict": "blocked", "row": {"holds": []}}),
        );
        serde_json::json!({"beads": beads}).to_string()
    }

    fn facts_with_room(judged: usize, room: Option<i64>) -> Facts {
        let carry = SentinelCarry {
            open_room: room,
            ..SentinelCarry::default()
        };
        Facts {
            reads: BTreeMap::from([(CLAIMABLE.into(), view(judged, 1))]),
            carries: BTreeMap::from([(
                SENTINEL_CALL_STREAM_TASK.into(),
                serde_json::to_string(&carry).unwrap(),
            )]),
            ..Facts::default()
        }
    }

    fn facts(judged: usize) -> Facts {
        facts_with_room(judged, Some(i64::MAX))
    }

    fn counted(
        now: u64,
        carried: &Carry,
        facts: Result<&Facts, &str>,
        outcome: Outcome,
        cfg: &Config,
    ) -> Decision<Carry> {
        Decide::default().decide(&Input {
            event: &Event::Answered {
                asked: Asked {
                    name: UNIT_LIVE_DWARVES.into(),
                    input: String::new(),
                },
                outcome,
            },
            now_ms: now,
            facts,
            delivered: &[],
            carried,
            config: cfg,
        })
    }

    fn live(n: usize) -> Outcome {
        Outcome::Succeeded(serde_json::to_string(&LiveDwarves { live: n }).unwrap())
    }

    fn emitted(d: &Decision<Carry>) -> Vec<(String, String, String)> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Emit { stream, tag, body } => {
                    Some((stream.clone(), tag.clone(), body.clone()))
                }
                _ => None,
            })
            .collect()
    }

    #[test_id(t1tsghq)]
    #[test]
    fn three_claimable_with_four_live_under_a_ceiling_of_six_asks_one_builder_call() {
        let d = counted(
            1_000,
            &Carry::default(),
            Ok(&facts(3)),
            live(4),
            &config("6"),
        );
        assert_eq!(
            emitted(&d),
            [(
                "task.sentinel-call".into(),
                "call.wanted".into(),
                r#"{"rune":"reconciler"}"#.into()
            )]
        );
        let awaiting = d
            .carry
            .keep
            .awaiting
            .expect("the step awaits its judgement");
        assert_eq!(awaiting.expected_gap, 0.0);
        assert_eq!(awaiting.by_ms, 1_000 + BACKSTOP_MS);
    }

    #[test_id(t0wubvt)]
    #[test]
    fn a_live_count_the_host_program_did_not_deliver_asks_for_nothing_and_names_the_program() {
        for outcome in [
            Outcome::Failed("worker-host is not running".into()),
            Outcome::TimedOut {
                lost_at_restart: false,
            },
            Outcome::Succeeded("{}".into()),
        ] {
            let d = counted(
                1_000,
                &Carry::default(),
                Ok(&facts(3)),
                outcome,
                &config("6"),
            );
            assert!(
                emitted(&d).is_empty() && d.carry.keep.awaiting.is_none(),
                "{:?}",
                d.effects
            );
            assert!(d.carry.keep.unreadable.is_some());
        }
        let unread = live_count(&Outcome::TimedOut {
            lost_at_restart: false,
        })
        .unwrap_err();
        assert!(unread.contains("worker-host"), "{unread}");
    }

    #[test_id(ta67m6g)]
    #[test]
    fn a_claimable_row_that_no_rune_takes_is_no_gap() {
        let decide = |runes: Option<&[&str]>| {
            let mut row = serde_json::json!({"verdict": "claimable", "row": {"holds": []}});
            if let Some(runes) = runes {
                row["runes"] = serde_json::json!(runes);
            }
            let mut facts = facts(0);
            facts
                .reads
                .insert(CLAIMABLE.into(), serde_json::json!({"beads": [row]}).to_string());
            counted(1_000, &Carry::default(), Ok(&facts), live(0), &config("6"))
        };
        for none in [Some(&[][..]), None] {
            let d = decide(none);
            assert!(emitted(&d).is_empty(), "{:?}", d.effects);
            assert_eq!(d.carry.keep, Keep::default(), "a measured gap of 0");
        }
        let taken = decide(Some(&["builder"]));
        assert_eq!(
            emitted(&taken),
            [(
                "task.sentinel-call".into(),
                "call.wanted".into(),
                r#"{"rune":"reconciler"}"#.into()
            )]
        );
    }

    #[test_id(td56ie1)]
    #[test]
    fn a_fleet_at_the_ceiling_asks_for_nothing() {
        let d = counted(
            1_000,
            &Carry::default(),
            Ok(&facts(3)),
            live(6),
            &config("6"),
        );
        assert!(
            emitted(&d).is_empty() && d.carry.keep.awaiting.is_none(),
            "{:?}",
            d.effects
        );
        let over = counted(
            1_000,
            &Carry::default(),
            Ok(&facts(3)),
            live(9),
            &config("6"),
        );
        assert!(emitted(&over).is_empty());
    }

    #[test_id(twl1uml)]
    #[test]
    fn no_ceiling_set_leaves_only_the_judged_claimable_work_to_start() {
        assert_eq!(config("").ceiling, i64::MAX);
        let d = counted(
            1_000,
            &Carry::default(),
            Ok(&facts(2)),
            live(40),
            &config(""),
        );
        assert_eq!(emitted(&d).len(), 1);
        assert!(Decide::configure(&values(&[(CEILING_KEY, "six")])).is_err());
    }

    #[test_id(tk5iblc)]
    #[test]
    fn a_scheduler_that_left_no_room_is_no_gap_and_one_that_has_not_said_is_unread() {
        let cfg = config("6");
        for room in [Some(0), Some(-1)] {
            let d = counted(1_000, &Carry::default(), Ok(&facts_with_room(3, room)), live(4), &cfg);
            assert!(emitted(&d).is_empty() && d.carry.keep.awaiting.is_none());
            assert!(d.carry.keep.unreadable.is_none());
        }
        let one = counted(1_000, &Carry::default(), Ok(&facts_with_room(3, Some(1))), live(4), &cfg);
        assert_eq!(emitted(&one).len(), 1);
        let unsaid = counted(1_000, &Carry::default(), Ok(&facts_with_room(3, None)), live(4), &cfg);
        assert!(emitted(&unsaid).is_empty() && unsaid.carry.keep.unreadable.is_some());
        let unseen = Facts { carries: BTreeMap::new(), ..facts(3) };
        let d = counted(1_000, &Carry::default(), Ok(&unseen), live(4), &cfg);
        assert!(emitted(&d).is_empty() && d.carry.keep.unreadable.is_some());
    }

    #[test_id(t7fd1c6)]
    #[test]
    fn a_claim_view_that_cannot_be_read_takes_no_step() {
        let bad = Facts {
            reads: BTreeMap::from([(CLAIMABLE.into(), "cannot tell".into())]),
            ..Facts::default()
        };
        let d = counted(1_000, &Carry::default(), Ok(&bad), live(1), &config("6"));
        assert!(emitted(&d).is_empty());
        let none = counted(
            1_000,
            &Carry::default(),
            Err("store down"),
            live(1),
            &config("6"),
        );
        assert!(emitted(&none).is_empty());
    }

    #[test_id(tur88by)]
    #[test]
    fn a_step_is_judged_effective_when_the_gap_is_gone_and_ineffectual_when_it_stands() {
        let cfg = config("6");
        let first = counted(1_000, &Carry::default(), Ok(&facts(3)), live(4), &cfg);
        let by = 1_000 + BACKSTOP_MS;
        let closed = counted(by, &first.carry, Ok(&facts(0)), live(6), &cfg);
        assert!(closed.carry.keep.steps.is_empty() && closed.carry.keep.ineffectual == 0);
        let stood = counted(by, &first.carry, Ok(&facts(3)), live(4), &cfg);
        assert_eq!(stood.carry.keep.ineffectual, 1);
        assert!(stood.carry.keep.steps[0]
            .judged
            .as_ref()
            .is_some_and(|j| !j.effective));
    }

    #[test_id(tn8s0f3)]
    #[test]
    fn a_wake_asks_the_host_program_to_count_the_live_dwarves() {
        let d = Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: 5_000,
            facts: Ok(&facts(3)),
            delivered: &[],
            carried: &Carry::default(),
            config: &config("6"),
        });
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, UNIT_LIVE_DWARVES);
        assert_eq!(d.next_wake_ms, None);
    }
}
