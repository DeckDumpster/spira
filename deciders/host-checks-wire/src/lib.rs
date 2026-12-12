//! What the sentinel's host checks, the `source-disk` readings they ask for and the worker-host
//! runners that act for them share: the standing-condition bookkeeping every conditions decider
//! runs, and the requests that restart a unit, note the sccache ledger, retry a deploy and publish
//! the host section. It declares no decider.

use std::collections::{BTreeMap, BTreeSet};

use decider::{Decision, Effect, Event, Input, Outcome, Request};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::sentinel_wire::{read, ACT_DEADLINE_MS, EVERY_MS};

/// The request that raises a standing condition unless an unfinished bead already holds its
/// reference, or clears one that stopped standing and closes the beads that held it.
pub const CONDITION: &str = "sentinel-pass.condition";
/// The request that restarts one unit.
pub const UNIT_RESTART: &str = "sentinel-pass.unit_restart";
/// The request that notes the sccache server's health in the gate-death ledger.
pub const SCCACHE_NOTE: &str = "sentinel-pass.sccache_note";
/// The request that retries a failed landing deploy, or clears a marker the release in force carries.
pub const DEPLOY: &str = "sentinel-pass.deploy";
/// The request that publishes the pressure band and the host section.
pub const HOST_SECTION: &str = "sentinel-pass.host_section";

/// The longest a deploy retry may run: a release build or activation is bounded at thirty minutes
/// by the runner, and this leaves it a minute over that to report.
pub const DEPLOY_DEADLINE_MS: u64 = 1_860_000;

/// What the condition runner answers for a raise the intake took as new.
pub const NOTED: &str = "noted";
/// What it answers for a raise the intake already held within its reminder interval.
pub const DEDUPED: &str = "deduped";
/// What it answers for a raise an unfinished bead already holds: nothing was raised.
pub const HELD: &str = "held";

/// One condition a probe found standing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cond {
    pub key: String,
    pub reference: String,
    pub title: String,
    pub body: String,
    pub priority: u32,
    pub sustain_secs: i64,
}

/// What a probe read. `Unknown` neither raises nor clears.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reading {
    Unknown,
    Standing(Vec<Cond>),
    /// As `Standing`, with the keys of conditions still crossed but accounted for: nothing new is
    /// raised for one and its sustain window restarts, and one already raised is not cleared.
    Holding {
        standing: Vec<Cond>,
        held: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CondAct {
    Raise {
        key: String,
        reference: String,
        title: String,
        body: String,
        priority: u32,
        cause: String,
    },
    Clear {
        key: String,
        reference: String,
    },
}

impl CondAct {
    pub fn effect(&self, now_ms: u64) -> Effect {
        let what = match self {
            CondAct::Raise { reference, .. } => format!("raise:{reference}"),
            CondAct::Clear { reference, .. } => format!("clear:{reference}"),
        };
        request(CONDITION, &what, self, now_ms)
    }
}

/// A request to `name`, keyed by what it names and when it was asked.
pub fn request(name: &str, what: &str, body: &impl Serialize, now_ms: u64) -> Effect {
    Effect::Request(Request {
        name: name.into(),
        key: format!("{name}:{what}:{now_ms}"),
        input: serde_json::to_string(body).unwrap_or_default(),
        deadline_ms: ACT_DEADLINE_MS,
    })
}

/// A unit to restart.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Restart {
    pub unit: String,
}

impl Restart {
    pub fn effect(&self, now_ms: u64) -> Effect {
        request(UNIT_RESTART, &self.unit, self, now_ms)
    }
}

/// The sccache server's health as one pass saw it, for the gate-death ledger.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SccacheNote {
    /// Epoch seconds.
    pub at: u64,
    pub wedged: bool,
    /// The flat build units, as the ledger names them.
    pub named: String,
}

impl SccacheNote {
    pub fn effect(&self, now_ms: u64) -> Effect {
        request(
            SCCACHE_NOTE,
            if self.wedged { "wedged" } else { "healthy" },
            self,
            now_ms,
        )
    }
}

/// What a condition decider keeps: since when each standing condition has stood, and the
/// reference each raised one was raised under.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Standing {
    pub pending: BTreeMap<String, i64>,
    pub filed: BTreeMap<String, String>,
}

/// A key as one file name, as the conditions directory kept it.
pub fn safe(key: &str) -> String {
    key.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// What a reading changes: each condition standing past its sustain window is raised (at most
/// `max_file` not already raised), and each raised one that no longer stands and is not held is
/// cleared. `None` for a reading that could not be made.
pub fn reconcile(
    now_s: i64,
    was: &Standing,
    cause: &str,
    reading: Reading,
    max_file: usize,
) -> Option<(Standing, Vec<CondAct>)> {
    let (conds, held) = match reading {
        Reading::Unknown => return None,
        Reading::Standing(conds) => (conds, vec![]),
        Reading::Holding { standing, held } => (standing, held),
    };
    let standing: BTreeSet<String> = conds.iter().map(|c| safe(&c.key)).collect();
    let held: BTreeSet<String> = held.iter().map(|k| safe(k)).collect();
    let mut next = Standing {
        pending: BTreeMap::new(),
        filed: was.filed.clone(),
    };
    let (mut acts, mut fresh) = (vec![], 0);
    for c in &conds {
        let k = safe(&c.key);
        let since = was.pending.get(&k).copied().unwrap_or(now_s);
        next.pending.insert(k.clone(), since);
        if now_s - since < c.sustain_secs {
            continue;
        }
        if !was.filed.contains_key(&k) {
            if fresh >= max_file {
                continue;
            }
            fresh += 1;
        }
        acts.push(CondAct::Raise {
            key: k,
            reference: c.reference.clone(),
            title: c.title.clone(),
            body: c.body.clone(),
            priority: c.priority,
            cause: cause.into(),
        });
    }
    for (k, reference) in &was.filed {
        if !standing.contains(k) && !held.contains(k) {
            acts.push(CondAct::Clear {
                key: k.clone(),
                reference: reference.clone(),
            });
        }
    }
    Some((next, acts))
}

/// What the end of a condition request changes: a raise the intake took is held as raised, and a
/// clear that ended it is forgotten. A failure changes nothing, so the next reading asks again.
pub fn answered(was: &Standing, act: &CondAct, outcome: &Outcome) -> Standing {
    let mut next = was.clone();
    match (act, outcome) {
        (CondAct::Raise { key, reference, .. }, Outcome::Succeeded(said))
            if said == NOTED || said == DEDUPED =>
        {
            next.filed.insert(key.clone(), reference.clone());
        }
        (CondAct::Clear { key, .. }, Outcome::Succeeded(_)) => {
            next.filed.remove(key);
        }
        _ => {}
    }
    next
}

/// What a conditions decider carries: its conditions and what its own probe keeps.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry<O> {
    pub standing: Standing,
    #[serde(default)]
    pub own: O,
}

/// One condition probe: what it asks the source, and the conditions it reads in the answer.
pub trait Probe {
    /// The source message it reads through.
    const FACT: &'static str;
    /// The cause its conditions are raised under.
    const CAUSE: &'static str;
    type Config;
    type Own: Clone + Default + PartialEq + Serialize + DeserializeOwned;

    /// What the source is asked with.
    fn ask(config: &Self::Config, own: &Self::Own, now_s: i64) -> String;

    /// The conditions the answer `body` shows, and what the probe keeps for its next turn.
    fn reading(
        config: &Self::Config,
        body: &str,
        own: &Self::Own,
        now_s: i64,
    ) -> Result<(Reading, Self::Own), String>;

    fn max_file(config: &Self::Config) -> usize;

    /// Whether the duty is sampling what no event reports, so a pass is armed a period after the last.
    const SAMPLED: bool = false;

    /// When, in epoch seconds, the clock alone next changes what the answer `body` shows, past
    /// the sustain windows of its conditions.
    fn due(_body: &str, _own: &Self::Own, _now_s: i64) -> Option<i64> {
        None
    }

    /// Whether a changed carry may skip the journal; a restart then reads the last one journaled.
    fn unjournaled(_was: &Self::Own, _next: &Self::Own, _now_s: i64) -> bool {
        false
    }
}

/// When a condition not yet past its sustain window would be.
fn sustain_ends(now_s: i64, pending: &BTreeMap<String, i64>, conds: &[Cond]) -> Option<i64> {
    conds
        .iter()
        .filter_map(|c| Some(pending.get(&safe(&c.key))? + c.sustain_secs))
        .filter(|end| *end > now_s)
        .min()
}

/// One turn of a conditions decider: a wake asks the source; the answer is reconciled into
/// condition requests and arms the next moment the clock alone changes it; a condition request's
/// end updates what is raised.
/// A source that did not answer, or an answer that cannot be read, changes nothing.
pub fn turn<P: Probe>(input: &Input<'_, Carry<P::Own>, P::Config>) -> Decision<Carry<P::Own>> {
    let now_s = (input.now_ms / 1000) as i64;
    let mut d = Decision {
        effects: vec![],
        carry: input.carried.clone(),
        next_wake_ms: None,
    };
    match input.event {
        Event::Woke => {
            d.next_wake_ms = P::SAMPLED.then_some(input.now_ms + EVERY_MS);
            d.effects = vec![Effect::Probe(Request {
                input: P::ask(input.config, &input.carried.own, now_s),
                ..probe_of(read(P::FACT, &()))
            })];
        }
        Event::Answered { asked, outcome } if asked.name == P::FACT => {
            let Outcome::Succeeded(body) = outcome else {
                return d;
            };
            let Ok((reading, own)) = P::reading(input.config, body, &input.carried.own, now_s)
            else {
                return d;
            };
            let unjournaled = P::unjournaled(&input.carried.own, &own, now_s);
            let conds = match &reading {
                Reading::Unknown => vec![],
                Reading::Standing(conds) | Reading::Holding { standing: conds, .. } => conds.clone(),
            };
            let other = P::due(body, &own, now_s);
            d.carry.own = own;
            if let Some((standing, acts)) = reconcile(
                now_s,
                &input.carried.standing,
                P::CAUSE,
                reading,
                P::max_file(input.config),
            ) {
                d.carry.standing = standing;
                d.effects = acts.iter().map(|a| a.effect(input.now_ms)).collect();
                let due = sustain_ends(now_s, &d.carry.standing.pending, &conds)
                    .into_iter()
                    .chain(other.filter(|t| *t > now_s))
                    .min()
                    .and_then(|s| u64::try_from(s.saturating_mul(1000)).ok());
                // A sampler's armed period is never pushed later by what else is due.
                d.next_wake_ms = match P::SAMPLED {
                    true => due.map(|at| at.min(input.now_ms + EVERY_MS)),
                    false => due,
                };
            }
            if unjournaled && d.carry.standing == input.carried.standing {
                d.effects.push(Effect::CarryUnjournaled);
            }
        }
        Event::Answered { asked, outcome } if asked.name == CONDITION => {
            if let Ok(act) = serde_json::from_str::<CondAct>(&asked.input) {
                d.carry.standing = answered(&input.carried.standing, &act, outcome);
            }
        }
        _ => {}
    }
    d
}

fn probe_of(effect: Effect) -> Request {
    match effect {
        Effect::Probe(r) | Effect::Request(r) => r,
        _ => unreachable!("read makes a probe"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use decider::Asked;

    fn cond(key: &str, sustain_secs: i64) -> Cond {
        Cond {
            key: key.into(),
            reference: format!("incident:{key}"),
            title: format!("T {key}"),
            body: "b".into(),
            priority: 1,
            sustain_secs,
        }
    }

    fn raised(acts: &[CondAct]) -> Vec<String> {
        acts.iter()
            .filter_map(|a| match a {
                CondAct::Raise { reference, .. } => Some(reference.clone()),
                CondAct::Clear { .. } => None,
            })
            .collect()
    }

    fn cleared(acts: &[CondAct]) -> Vec<String> {
        acts.iter()
            .filter_map(|a| match a {
                CondAct::Clear { reference, .. } => Some(reference.clone()),
                CondAct::Raise { .. } => None,
            })
            .collect()
    }

    #[test_id(toplvl4)]
    #[test]
    fn a_condition_is_raised_once_it_has_stood_its_sustain_window_and_not_a_second_before() {
        let (first, acts) = reconcile(
            100,
            &Standing::default(),
            "c",
            Reading::Standing(vec![cond("a", 60)]),
            5,
        )
        .unwrap();
        assert!(acts.is_empty());
        assert_eq!(first.pending["a"], 100);
        let (_, early) =
            reconcile(159, &first, "c", Reading::Standing(vec![cond("a", 60)]), 5).unwrap();
        assert!(early.is_empty());
        let (kept, due) =
            reconcile(160, &first, "c", Reading::Standing(vec![cond("a", 60)]), 5).unwrap();
        assert_eq!(raised(&due), ["incident:a"]);
        assert_eq!(kept.pending["a"], 100);
    }

    #[test_id(tu3qhtz)]
    #[test]
    fn a_raised_condition_that_stops_standing_is_cleared_and_a_held_one_is_not() {
        let was = Standing {
            pending: BTreeMap::new(),
            filed: [("a".to_string(), "incident:a".to_string())].into(),
        };
        let (_, acts) = reconcile(1, &was, "c", Reading::Standing(vec![]), 5).unwrap();
        assert_eq!(cleared(&acts), ["incident:a"]);
        let (_, kept) = reconcile(
            1,
            &was,
            "c",
            Reading::Holding {
                standing: vec![],
                held: vec!["a".into()],
            },
            5,
        )
        .unwrap();
        assert!(kept.is_empty());
        assert!(reconcile(1, &was, "c", Reading::Unknown, 5).is_none());
    }

    #[test_id(tnr9g0l)]
    #[test]
    fn the_cap_holds_back_new_raises_and_never_one_already_raised() {
        let was = Standing {
            pending: BTreeMap::new(),
            filed: [("z".to_string(), "incident:z".to_string())].into(),
        };
        let conds = vec![cond("a", 0), cond("b", 0), cond("z", 0)];
        let (_, acts) = reconcile(1, &was, "c", Reading::Standing(conds), 1).unwrap();
        assert_eq!(raised(&acts), ["incident:a", "incident:z"]);
    }

    #[test_id(tvtpptx)]
    #[test]
    fn a_raise_the_intake_took_is_held_as_raised_and_a_clear_that_ended_it_forgets_it() {
        let raise = CondAct::Raise {
            key: "a".into(),
            reference: "incident:a".into(),
            title: String::new(),
            body: String::new(),
            priority: 1,
            cause: "c".into(),
        };
        for said in [NOTED, DEDUPED] {
            let s = answered(
                &Standing::default(),
                &raise,
                &Outcome::Succeeded(said.into()),
            );
            assert_eq!(s.filed["a"], "incident:a");
        }
        for not in [Outcome::Succeeded(HELD.into()), Outcome::Failed("x".into())] {
            assert!(answered(&Standing::default(), &raise, &not)
                .filed
                .is_empty());
        }
        let was = answered(
            &Standing::default(),
            &raise,
            &Outcome::Succeeded(NOTED.into()),
        );
        let clear = CondAct::Clear {
            key: "a".into(),
            reference: "incident:a".into(),
        };
        assert!(answered(&was, &clear, &Outcome::Succeeded(String::new()))
            .filed
            .is_empty());
        assert_eq!(
            answered(&was, &clear, &Outcome::Failed("x".into())).filed,
            was.filed
        );
    }

    struct Fixed;

    impl Probe for Fixed {
        const FACT: &'static str = "source-disk.fixed";
        const CAUSE: &'static str = "fixed";
        type Config = ();
        type Own = u32;

        fn ask(_: &(), own: &u32, _: i64) -> String {
            own.to_string()
        }

        fn reading(_: &(), body: &str, own: &u32, _: i64) -> Result<(Reading, u32), String> {
            match body {
                "up" => Ok((Reading::Standing(vec![cond("a", 0)]), own + 1)),
                "clear" => Ok((Reading::Standing(vec![]), own + 1)),
                _ => Err("unreadable".into()),
            }
        }

        fn max_file(_: &()) -> usize {
            5
        }
    }

    fn at(event: &Event, carried: &Carry<u32>) -> Decision<Carry<u32>> {
        turn::<Fixed>(&Input {
            event,
            now_ms: 7_000,
            facts: Err("unused"),
            delivered: &[],
            carried,
            config: &(),
        })
    }

    fn answer(name: &str, input: &str, outcome: Outcome) -> Event {
        Event::Answered {
            asked: Asked {
                name: name.into(),
                input: input.into(),
            },
            outcome,
        }
    }

    #[test_id(txz00k5)]
    #[test]
    fn a_turn_asks_on_its_wake_raises_on_the_answer_and_a_source_reported_down_changes_nothing() {
        let woke = at(&Event::Woke, &Carry::default());
        let [Effect::Probe(p)] = &woke.effects[..] else {
            panic!("{:?}", woke.effects)
        };
        assert_eq!((p.name.as_str(), p.input.as_str()), (Fixed::FACT, "0"));
        assert_eq!(woke.next_wake_ms, None);
        let up = at(
            &answer(Fixed::FACT, "0", Outcome::Succeeded("up".into())),
            &Carry::default(),
        );
        assert_eq!(up.carry.own, 1);
        let [Effect::Request(r)] = &up.effects[..] else {
            panic!("{:?}", up.effects)
        };
        assert_eq!(r.name, CONDITION);
        for down in [
            Outcome::Failed("source-disk exited".into()),
            Outcome::TimedOut {
                lost_at_restart: false,
            },
            Outcome::Succeeded("garbled".into()),
        ] {
            let d = at(&answer(Fixed::FACT, "0", down), &Carry::default());
            assert!(d.effects.is_empty());
            assert_eq!(d.carry, Carry::default());
        }
        let ended = at(
            &answer(CONDITION, &r.input, Outcome::Succeeded(NOTED.into())),
            &up.carry,
        );
        assert_eq!(ended.carry.standing.filed["a"], "incident:a");
        let gone = at(
            &answer(Fixed::FACT, "1", Outcome::Succeeded("clear".into())),
            &ended.carry,
        );
        let [Effect::Request(c)] = &gone.effects[..] else {
            panic!("{:?}", gone.effects)
        };
        assert!(c.input.contains("clear"), "{}", c.input);
    }
}
