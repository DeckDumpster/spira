//! READINESS DEPENDENTS: the records that wait on, or sit under, a record that changed are judged
//! again. A woken turn is given what moved in the store since the revision it carried; the
//! changed records leave as store calls of `republish-dependents`, and the revision moves only
//! once every call took.

use decider::{
    store_argv, Arg, Ask, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request, Row,
    Values, STORE_CALL,
};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "readiness-dependents";
const INTERVAL_SECS: &str = "SPIRA_RUNTIME_READINESS_DEPENDENTS_SECS";
const VERB: &str = "republish-dependents";
const CALL_DEADLINE_MS: u64 = 120_000;
const HEAD: &str = "head";
const MOVED: &str = "moved";
/// The most revisions one read of what moved covers, as the store's other readers take.
pub const EVENT_SEQ_SPAN: u64 = 10_000;
/// The most records one `republish-dependents` call names.
pub const MOST_PER_CALL: usize = 100;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub interval_ms: u64,
}

/// A slice being judged: the revision it reads to, and the calls not yet answered, each the ids it
/// names; the first is in flight.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Judging {
    pub to: u64,
    pub calls: Vec<String>,
}

/// The store revision the dependents are judged through, `None` before the baseline, and the
/// arguments of the read of what moved after it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub through: Option<u64>,
    pub since: String,
    pub until: String,
    pub judging: Option<Judging>,
}

impl Carry {
    /// A carry journaled before its reads were kept: its reads would settle to their defaults.
    fn lacks_reads(&self) -> bool {
        self.through.is_some() && (self.since.is_empty() || self.until.is_empty())
    }

    fn with_reads(mut self) -> Carry {
        self.since = self.through.unwrap_or(0).to_string();
        self.until = self
            .through
            .map_or(0, |t| t.saturating_add(EVENT_SEQ_SPAN))
            .to_string();
        self
    }
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        let text = |words: &[&str]| words.iter().map(|w| Arg::text(w)).collect::<Vec<_>>();
        let mut moved = text(&["event-seq", "--since"]);
        moved.push(Arg::carried("/since", "0")); // not a path: a JSON pointer into the carry
        moved.push(Arg::text("--through"));
        moved.push(Arg::carried("/until", "0")); // not a path: a JSON pointer into the carry
        Decide {
            asks: vec![
                Ask::read(HEAD, text(&["event-seq", "--head"])),
                Ask::read(MOVED, moved),
            ],
        }
    }
}

/// `event-seq`'s answer: the revision read through, and the keys that moved.
fn seq(fact: &str, printed: &str) -> Result<(u64, Vec<String>), String> {
    let seen: serde_json::Value =
        serde_json::from_str(printed).map_err(|e| format!("{fact} unparsed: {e}"))?;
    let through = seen["seq"]
        .as_u64()
        .ok_or_else(|| format!("{fact}: no seq"))?;
    let keys = seen["keys"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|k| k.as_str().map(str::to_string))
        .collect();
    Ok((through, keys))
}

fn call(to: u64, ids: &str) -> Effect {
    let first = ids.split(',').next().unwrap_or_default();
    Effect::Request(Request::store_call(
        &format!("{NAME}:run:{to}:{first}"),
        &[VERB, "--changed", ids],
        CALL_DEADLINE_MS,
    ))
}

impl Decide {
    fn unchanged(carry: &Carry, next_wake_ms: Option<u64>) -> Decision<Carry> {
        Decision {
            effects: vec![],
            carry: carry.clone(),
            next_wake_ms,
        }
    }

    /// The carry `next` after `carry`, kept in memory: a journaled write would move the head the
    /// next look reads.
    fn kept(
        carry: &Carry,
        next: Carry,
        mut effects: Vec<Effect>,
        wake: Option<u64>,
    ) -> Decision<Carry> {
        if next != *carry {
            effects.push(Effect::CarryUnjournaled);
        }
        Decision {
            effects,
            carry: next,
            next_wake_ms: wake,
        }
    }

    /// A look the scheduler could not make: a carry that lacks the arguments of its read is made
    /// whole and asked again at once, any other failure after the interval.
    fn unread(input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        let whole = carry.clone().with_reads();
        if whole != *carry {
            return Self::kept(carry, whole, vec![], Some(input.now_ms));
        }
        Self::unchanged(carry, Some(input.now_ms + input.config.interval_ms))
    }

    fn woke(input: &Input<'_, Carry, Config>, facts: &Facts) -> Result<Decision<Carry>, String> {
        let (carry, now) = (input.carried, input.now_ms);
        let Some(from) = carry.through else {
            let (head, _) = seq(HEAD, facts.read(HEAD)?)?;
            let next = Carry {
                through: Some(head),
                ..carry.clone()
            }
            .with_reads();
            return Ok(Decision {
                effects: vec![],
                carry: next,
                next_wake_ms: None,
            });
        };
        let (to, keys) = seq(MOVED, facts.read(MOVED)?)?;
        if to < from {
            return Ok(Self::unchanged(carry, None));
        }
        if keys.is_empty() {
            let next = Carry {
                through: Some(to),
                ..carry.clone()
            }
            .with_reads();
            let full = to == from.saturating_add(EVENT_SEQ_SPAN);
            return Ok(Self::kept(
                carry,
                next,
                vec![],
                full.then_some(now + input.config.interval_ms),
            ));
        }
        let calls: Vec<String> = keys.chunks(MOST_PER_CALL).map(|c| c.join(",")).collect();
        let first = call(to, &calls[0]);
        let next = Carry {
            judging: Some(Judging { to, calls }),
            ..carry.clone()
        };
        Ok(Self::kept(carry, next, vec![first], None))
    }

    /// The step after the store answered a call of the slice under way.
    fn answered(input: &Input<'_, Carry, Config>, took: bool) -> Decision<Carry> {
        let (carry, now) = (input.carried, input.now_ms);
        let Some(Judging { to, calls }) = &carry.judging else {
            return Self::unchanged(carry, None);
        };
        let again = now + input.config.interval_ms;
        if !took {
            let next = Carry {
                judging: None,
                ..carry.clone()
            };
            return Self::kept(carry, next, vec![], Some(again));
        }
        let left = &calls[1..];
        if let Some(ids) = left.first() {
            let next = Carry {
                judging: Some(Judging {
                    to: *to,
                    calls: left.to_vec(),
                }),
                ..carry.clone()
            };
            return Self::kept(carry, next, vec![call(*to, ids)], None);
        }
        let full = carry
            .through
            .is_some_and(|from| *to == from.saturating_add(EVENT_SEQ_SPAN));
        let next = Carry {
            through: Some(*to),
            judging: None,
            ..carry.clone()
        }
        .with_reads();
        Decision {
            effects: vec![],
            carry: next,
            next_wake_ms: full.then_some(again),
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const ROWS: &'static [Row] = &[
        Row::Field("through"),
        Row::Field("since"),
        Row::Field("until"),
        Row::Field("judging"),
    ];

    fn min_gap_ms(config: &Config) -> u64 {
        config.interval_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            interval_ms: values.positive::<u64>(INTERVAL_SECS)? * 1000,
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        match input.event {
            Event::Woke if carry.judging.is_some() => Self::unchanged(carry, None),
            Event::Woke if carry.lacks_reads() => Self::unread(input),
            Event::Woke => input
                .facts
                .map_err(str::to_string)
                .and_then(|facts| Self::woke(input, facts))
                .unwrap_or_else(|_| Self::unread(input)),
            Event::Answered { asked, outcome } if asked.name == STORE_CALL => {
                let verb = store_argv(&asked.input).and_then(|argv| argv.into_iter().next());
                if verb.as_deref() == Some(VERB) {
                    Self::answered(input, matches!(outcome, Outcome::Succeeded(_)))
                } else {
                    Self::unchanged(carry, None)
                }
            }
            Event::Answered { .. } | Event::Heard { .. } => Self::unchanged(carry, None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use decider::Asked;

    const GAP_MS: u64 = 45_000;
    const NOW: u64 = 1_000_000;

    fn config() -> Config {
        Config { interval_ms: GAP_MS }
    }

    fn facts(head: u64, to: u64, keys: &[&str]) -> Facts {
        Facts {
            reads: [
                (HEAD.to_string(), format!(r#"{{"seq":{head},"keys":[]}}"#)),
                (
                    MOVED.to_string(),
                    serde_json::json!({"seq": to, "keys": keys}).to_string(),
                ),
            ]
            .into(),
            ..Facts::default()
        }
    }

    fn at(through: u64) -> Carry {
        Carry {
            through: Some(through),
            ..Carry::default()
        }
        .with_reads()
    }

    fn turn(event: &Event, facts: Result<&Facts, &str>, carried: &Carry) -> Decision<Carry> {
        Decide::default().decide(&Input {
            event,
            now_ms: NOW,
            facts,
            delivered: &[],
            carried,
            config: &config(),
        })
    }

    fn woke(facts: &Facts, carried: &Carry) -> Decision<Carry> {
        turn(&Event::Woke, Ok(facts), carried)
    }

    fn calls(d: &Decision<Carry>) -> Vec<Vec<String>> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == STORE_CALL => store_argv(&r.input),
                _ => None,
            })
            .collect()
    }

    fn unjournaled(d: &Decision<Carry>) -> bool {
        d.effects.contains(&Effect::CarryUnjournaled)
    }

    fn answered(ids: &str, outcome: Outcome) -> Event {
        Event::Answered {
            asked: Asked {
                name: STORE_CALL.into(),
                input: serde_json::json!({"argv": [VERB, "--changed", ids]}).to_string(),
            },
            outcome,
        }
    }

    fn judged(carry: &Carry, ids: &str, outcome: Outcome) -> Decision<Carry> {
        turn(&answered(ids, outcome), Ok(&facts(0, 0, &[])), carry)
    }

    fn named(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("sp-{i:03}")).collect()
    }

    fn judging(from: u64, keys: &[String]) -> Carry {
        let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
        woke(&facts(0, from + 10, &keys), &at(from)).carry
    }

    #[test_id(tuisdpz)]
    #[test]
    fn with_no_revision_yet_the_head_is_the_baseline_and_journaled_and_nothing_is_judged() {
        let d = woke(&facts(500, 0, &["sp-a"]), &Carry::default().with_reads());
        assert_eq!(d.carry.through, Some(500));
        assert_eq!((d.carry.since.as_str(), d.carry.until.as_str()), ("500", "10500"));
        assert!(calls(&d).is_empty() && !unjournaled(&d));
        assert_eq!(d.next_wake_ms, None);
    }

    #[test_id(t14cwma)]
    #[test]
    fn a_look_that_names_records_has_them_judged_by_one_call_and_leaves_the_revision() {
        let d = woke(&facts(0, 80, &["sp-a", "sp-b"]), &at(70));
        assert_eq!(
            calls(&d),
            [["republish-dependents", "--changed", "sp-a,sp-b"].map(String::from)]
        );
        assert_eq!(d.carry.through, Some(70));
        assert_eq!(d.carry.judging.as_ref().map(|j| j.to), Some(80));
        assert!(unjournaled(&d));
    }

    #[test_id(tqjog8k)]
    #[test]
    fn a_quiet_look_moves_the_revision_in_memory_only_and_asks_for_no_wake() {
        let d = woke(&facts(0, 90, &[]), &at(70));
        assert_eq!(d.carry.through, Some(90));
        assert_eq!(d.carry.since, "90");
        assert!(unjournaled(&d) && calls(&d).is_empty());
        assert_eq!(d.next_wake_ms, None);
        assert_eq!(woke(&facts(0, 60, &[]), &at(70)).carry, at(70));
    }

    #[test_id(tqhoul5)]
    #[test]
    fn a_look_that_read_a_whole_slice_looks_again_after_the_interval() {
        let d = woke(&facts(0, 70 + EVENT_SEQ_SPAN, &[]), &at(70));
        assert_eq!(d.next_wake_ms, Some(NOW + GAP_MS));
        let quiet = woke(&facts(0, 80, &[]), &at(70));
        assert_eq!(quiet.next_wake_ms, None);
    }

    #[test_id(t6q9x54)]
    #[test]
    fn a_look_that_failed_or_timed_out_is_asked_again_after_the_interval_and_moves_nothing() {
        for why in ["store down", "event-seq timed out after 5s"] {
            let d = turn(&Event::Woke, Err(why), &at(70));
            assert_eq!(d.carry, at(70), "{why}");
            assert_eq!(d.next_wake_ms, Some(NOW + GAP_MS), "{why}");
            assert!(d.effects.is_empty(), "{why}");
        }
    }

    #[test_id(t7fa1rl)]
    #[test]
    fn a_judgement_that_succeeded_moves_the_revision_and_journals_it() {
        let carry = judging(70, &["sp-a".to_string()]);
        let d = judged(&carry, "sp-a", Outcome::Succeeded("1\n".into()));
        assert_eq!(d.carry, at(80));
        assert!(!unjournaled(&d) && d.effects.is_empty());
        assert_eq!(d.next_wake_ms, None);
    }

    #[test_id(tkg3sf4)]
    #[test]
    fn a_judgement_that_failed_or_timed_out_keeps_the_revision_and_is_asked_again_after_the_interval() {
        let carry = judging(70, &["sp-a".to_string()]);
        for outcome in [
            Outcome::Failed("cannot tell".into()),
            Outcome::TimedOut {
                lost_at_restart: false,
            },
        ] {
            let d = judged(&carry, "sp-a", outcome.clone());
            assert_eq!(d.carry.through, Some(70), "{outcome:?}");
            assert_eq!(d.carry.judging, None, "{outcome:?}");
            assert_eq!(d.next_wake_ms, Some(NOW + GAP_MS), "{outcome:?}");
            assert!(unjournaled(&d));
        }
    }

    #[test_id(tyaewui)]
    #[test]
    fn more_changed_records_than_one_call_takes_are_judged_a_call_at_a_time_and_the_revision_moves_after_the_last() {
        let keys = named(MOST_PER_CALL * 2 + 5);
        let carry = judging(70, &keys);
        let first = &carry.judging.as_ref().unwrap().calls;
        assert_eq!(first.len(), 3);
        assert_eq!(first[0].split(',').count(), MOST_PER_CALL);
        let second = judged(&carry, &first[0], Outcome::Succeeded(String::new()));
        assert_eq!(calls(&second)[0][2], first[1]);
        assert_eq!(second.carry.through, Some(70));
        let third = judged(&second.carry, &first[1], Outcome::Succeeded(String::new()));
        assert_eq!(calls(&third)[0][2], first[2]);
        let last = judged(&third.carry, &first[2], Outcome::Succeeded(String::new()));
        assert_eq!(last.carry, at(80));
    }

    #[test_id(t4yi0ol)]
    #[test]
    fn a_failure_in_any_call_of_a_slice_leaves_the_revision_and_forgets_the_calls_left() {
        let carry = judging(70, &named(MOST_PER_CALL * 2));
        let first = carry.judging.as_ref().unwrap().calls.clone();
        let second = judged(&carry, &first[0], Outcome::Succeeded(String::new()));
        let failed = judged(&second.carry, &first[1], Outcome::Failed("boom".into()));
        assert_eq!(failed.carry.through, Some(70));
        assert_eq!(failed.carry.judging, None);
        assert_eq!(failed.next_wake_ms, Some(NOW + GAP_MS));
        let again = woke(&facts(0, 80, &named(MOST_PER_CALL * 2).iter().map(String::as_str).collect::<Vec<_>>()), &failed.carry);
        assert_eq!(calls(&again).len(), 1, "the same slice is asked for again");
    }

    #[test_id(tfpr30v)]
    #[test]
    fn a_wake_while_a_slice_is_being_judged_asks_for_nothing_more() {
        let carry = judging(70, &["sp-a".to_string()]);
        let d = woke(&facts(0, 90, &["sp-b"]), &carry);
        assert_eq!((d.effects.len(), d.carry.clone(), d.next_wake_ms), (0, carry, None));
    }

    #[test_id(t1i3k26)]
    #[test]
    fn a_carry_journaled_before_its_reads_were_kept_is_made_whole_in_memory_at_the_same_revision() {
        let old = Carry {
            through: Some(70),
            ..Carry::default()
        };
        let d = turn(&Event::Woke, Err("since is absent from the carry"), &old);
        assert_eq!(d.carry, at(70));
        assert!(unjournaled(&d));
        assert_eq!(d.next_wake_ms, Some(NOW));
        let parsed: Carry = serde_json::from_str(r#"{"through":70}"#).unwrap();
        assert_eq!(parsed, old);
        let none: Carry = serde_json::from_str(r#"{"through":null}"#).unwrap();
        assert_eq!(none.through, None);
    }

    #[test_id(tx24d4m)]
    #[test]
    fn the_interval_is_the_least_gap_and_a_value_that_is_no_positive_number_stops_the_start() {
        let config = Decide::configure(&Values::of([(INTERVAL_SECS, "45")])).unwrap();
        assert_eq!(Decide::min_gap_ms(&config), GAP_MS);
        let why = Decide::configure(&Values::of([(INTERVAL_SECS, "0")])).unwrap_err();
        assert!(why.contains(INTERVAL_SECS), "{why}");
    }
}
