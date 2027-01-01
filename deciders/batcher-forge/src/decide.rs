//! `batcher.forge` on the decider contract: the store reads arrive as facts, the observe request
//! reads what is outside the store, and each forge, git and container action and each write is
//! an effect asked for.

use std::collections::BTreeMap;

use decider::{
    Arg, Asked, Decider, Decision, Effect, Event, Facts, ForgeKind, Input, Outcome, Request, Row,
    Values, Watch,
};
use task_names::{CUT_WANTED, LOST_AT_RESTART, SHADOWED, WORK_SUBMITTED};

use super::{
    decide_with, on_outcome, Act, ASSEMBLE, BATCH_OPEN, Batch, Carry, Leg, NOTE_LEFT_OUT, Policy, Snapshot, ACTS, CADENCE_MS, WITHDRAW,
    EFFECTS, EMITS, KEYS, NAME, OBSERVE, OBSERVE_DEADLINE_MS, STREAM,
};
pub use crate::batcher_local::{work_waits, Flight, OPEN_EFFECTS, POOL};

/// The fact name of every repository's open rounds, read as `queue.step` reads them.
pub const BATCHES: &str = crate::queue_step::BATCHES;

/// What the observe request is asked: the turn's time and the pool rows the store listed.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ObserveIn {
    pub now_ms: u64,
    /// The rows of SUBMITTED and CERTIFIED beads as the store listed them; `None` when it could not.
    pub pool: Option<String>,
}

/// The carry, and the requests asked for and not yet answered: a request a halt holds is in none
/// of the store's open effects, and is asked for again if only they are read.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Kept {
    #[serde(flatten)]
    pub carry: Carry,
    #[serde(default)]
    pub asked: BTreeMap<String, Flight>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub policy: Policy,
    /// `SPIRA_BATCHER_FORGE_ENABLE` is not `0`.
    pub enabled: bool,
}

pub struct Decide {
    asks: Vec<decider::Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        let read = |fact: &str, argv: &[&str]| {
            decider::Ask::read(fact, argv.iter().map(|a| Arg::text(a)).collect())
        };
        let batches = crate::queue_step::Decide::default()
            .declares()
            .iter()
            .find(|a| matches!(a, decider::Ask::Read { fact, .. } if fact == BATCHES))
            .cloned()
            .expect("queue.step declares the open rounds read");
        Decide {
            asks: vec![
                read(POOL, &["list", "--state", "SUBMITTED,CERTIFIED"]),
                batches,
                read(OPEN_EFFECTS, &["journal", "open-effects"]),
            ],
        }
    }
}

fn deadline_of(effect: &str) -> u64 {
    ACTS.iter()
        .find(|(name, _)| *name == effect)
        .map(|(_, ms)| *ms)
        .unwrap_or_else(|| {
            panic!("{NAME}: decide asked for {effect}, which its Act table does not name")
        })
}

fn effect(act: Act) -> Effect {
    if EMITS.contains(&act.effect.as_str()) {
        return Effect::Emit {
            stream: crate::queue_step::STREAM.into(),
            tag: act.effect,
            body: act.input,
        };
    }
    let deadline_ms = deadline_of(&act.effect);
    Effect::Request(Request {
        name: act.effect,
        key: act.key,
        input: act.input,
        deadline_ms,
    })
}

/// Each repository's open batch as the store records it; refused when the store could not say,
/// since a picture it cannot vouch for is never read as no batch.
pub fn open_batches(facts: Result<&Facts, &str>) -> Result<BTreeMap<String, Batch>, String> {
    let listed = facts.map_err(str::to_string)?.read(BATCHES)?;
    Ok(crate::queue_step::open_batches(listed)?
        .into_iter()
        .map(|(repo, (b, _))| {
            let batch = Batch {
                pr: b.pr.unwrap_or_default(),
                head: b.sealed_head,
                members: b.members,
            };
            (repo, batch)
        })
        .collect())
}

/// What names a request in the carry: an answer names its request by effect and input.
fn flight_key(effect: &str, input: &str) -> String {
    format!("{effect}:{}", crate::batcher_local::digest(input))
}

/// The names of the effects of this task asked for and not answered, by the repo each one's
/// input names.
fn flying(facts: &Facts) -> Result<BTreeMap<String, Vec<String>>, String> {
    let body = facts.read(OPEN_EFFECTS)?;
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(body).map_err(|e| format!("{OPEN_EFFECTS} is unreadable: {e}"))?;
    let mut by_repo: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for row in rows.iter().filter(|r| r["stream"] == STREAM) {
        let (Some(name), Some(input)) =
            (row["spec"]["name"].as_str(), row["spec"]["input"].as_str())
        else {
            continue;
        };
        if let Ok(leg) = serde_json::from_str::<Leg>(input) {
            by_repo.entry(leg.repo).or_default().push(name.to_string());
        }
    }
    Ok(by_repo)
}

impl Decide {
    fn unchanged(&self, input: &Input<'_, Kept, Config>) -> Decision<Kept> {
        Decision {
            effects: vec![],
            carry: input.carried.clone(),
            next_wake_ms: None,
        }
    }

    /// A look that saw nothing is owed another while work waits on it: the work has had its wake.
    fn look_again(&self, input: &Input<'_, Kept, Config>) -> Decision<Kept> {
        Decision {
            next_wake_ms: work_waits(input.facts).then_some(input.now_ms + CADENCE_MS),
            ..self.unchanged(input)
        }
    }

    fn observe(&self, input: &Input<'_, Kept, Config>) -> Decision<Kept> {
        let ask = ObserveIn {
            now_ms: input.now_ms,
            pool: input
                .facts
                .ok()
                .and_then(|f| f.read(POOL).ok())
                .map(str::to_string),
        };
        let mut decision = self.unchanged(input);
        decision.effects.push(Effect::Probe(Request {
            name: OBSERVE.into(),
            key: OBSERVE.into(),
            input: serde_json::to_string(&ask).unwrap_or_default(),
            deadline_ms: OBSERVE_DEADLINE_MS,
        }));
        decision
    }

    fn stepped(
        &self,
        input: &Input<'_, Kept, Config>,
        next: Carry,
        acts: Vec<Act>,
    ) -> Decision<Kept> {
        let mut asked = input.carried.asked.clone();
        for act in acts.iter().filter(|a| !EMITS.contains(&a.effect.as_str())) {
            let repo = serde_json::from_str::<Leg>(&act.input).map(|l| l.repo);
            asked.insert(
                flight_key(&act.effect, &act.input),
                Flight {
                    repo: repo.unwrap_or_default(),
                    effect: act.effect.clone(),
                },
            );
        }
        Decision {
            effects: acts.into_iter().map(effect).collect(),
            carry: Kept { carry: next, asked },
            next_wake_ms: None,
        }
    }

    fn observed(&self, input: &Input<'_, Kept, Config>, body: &str) -> Decision<Kept> {
        let Ok(mut snap) = serde_json::from_str::<Snapshot>(body) else {
            eprintln!("{NAME}: observe answered something that is not a snapshot");
            return self.look_again(input);
        };
        let mut open = match open_batches(input.facts) {
            Ok(open) => open,
            Err(why) => {
                eprintln!("{NAME}: the open batches are unknown: {why}");
                return self.look_again(input);
            }
        };
        let mut flying = match input.facts.map_err(str::to_string).and_then(flying) {
            Ok(f) => Some(f),
            Err(why) => {
                eprintln!("{NAME}: the effects in flight are unknown: {why}");
                None
            }
        };
        if let Some(f) = flying.as_mut() {
            for flight in input.carried.asked.values() {
                f.entry(flight.repo.clone())
                    .or_default()
                    .push(flight.effect.clone());
            }
        }
        snap.enabled = input.config.enabled;
        for (name, repo) in &mut snap.repos {
            repo.open_batch = open.remove(name);
            repo.in_flight = flying.as_mut().map(|f| f.remove(name).unwrap_or_default());
        }
        let (next, acts) = decide_with(&input.config.policy, &input.carried.carry, &snap);
        let waits_on_verdict = snap.enabled
            && snap.repos.values().any(|repo| {
                repo.left_out
                    .iter()
                    .any(|l| matches!(l.cause, super::cut::Cause::Uncertified))
            });
        let holds = snap.enabled && next.repos.values().any(|r| r.holding);
        let mut decision = self.stepped(input, next, acts);
        decision.next_wake_ms = (waits_on_verdict || holds).then_some(input.now_ms + CADENCE_MS);
        decision
    }

    fn answered(
        &self,
        input: &Input<'_, Kept, Config>,
        asked: &Asked,
        outcome: &Outcome,
    ) -> Decision<Kept> {
        let name = asked.name.as_str();
        let mut decision = match (name, outcome) {
            (OBSERVE, Outcome::Succeeded(body)) => self.observed(input, body),
            (OBSERVE, _) => {
                eprintln!("{NAME}: observe did not succeed: {outcome:?}");
                self.look_again(input)
            }
            (effect, _) if EFFECTS.contains(&effect) => {
                match serde_json::from_str::<Leg>(&asked.input) {
                    Ok(leg) => {
                        let (ok, body) = match outcome {
                            Outcome::Succeeded(body) => (true, body.as_str()),
                            Outcome::Failed(why) => (false, why.as_str()),
                            Outcome::TimedOut { lost_at_restart } => (
                                false,
                                if *lost_at_restart {
                                    LOST_AT_RESTART
                                } else {
                                    "timed out"
                                },
                            ),
                            Outcome::Shadowed => (false, SHADOWED),
                        };
                        let open = open_batches(input.facts);
                        let recorded = match &open {
                            Ok(o) => Ok(o.get(&leg.repo)),
                            Err(why) => Err(why.as_str()),
                        };
                        let (next, acts) = on_outcome(
                            &input.carried.carry,
                            effect,
                            ok,
                            body,
                            &leg,
                            input.now_ms,
                            recorded,
                        );
                        let mut stepped = self.stepped(input, next, acts);
                        let held = stepped.carry.carry.repos.get(&leg.repo).is_some_and(|r| r.holding);
                        if (!ok && [ASSEMBLE, NOTE_LEFT_OUT, WITHDRAW].contains(&effect)) || (effect == BATCH_OPEN && (!ok || held)) {
                            stepped.next_wake_ms = self.look_again(input).next_wake_ms;
                        }
                        stepped
                    }
                    Err(_) => self.unchanged(input),
                }
            }
            _ => self.unchanged(input),
        };
        decision
            .carry
            .asked
            .remove(&flight_key(&asked.name, &asked.input));
        decision
    }
}

impl Decider for Decide {
    type State = Kept;
    type Config = Config;
    const ROWS: &'static [Row] = &[Row::Map("repos"), Row::Map("asked")];
    const WATCHES: &'static [Watch] = &[Watch::RepoMap];
    const TOPICS: &'static [&'static str] = &["ref/#"];
    const FORGE: &'static [ForgeKind] = &[ForgeKind::PullRequest];
    const HEARS: &'static [&'static str] = &[WORK_SUBMITTED, CUT_WANTED];

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let pinned: BTreeMap<String, String> = KEYS
            .iter()
            .map(|k| values.get(k).map(|v| (k.to_string(), v.to_string())))
            .collect::<Result<_, _>>()?;
        Ok(Config {
            policy: Policy::pinned(&pinned),
            enabled: pinned
                .get("SPIRA_BATCHER_FORGE_ENABLE")
                .is_some_and(|v| v.trim() != "0"),
        })
    }

    fn declares(&self) -> &[decider::Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Kept, Config>) -> Decision<Kept> {
        match input.event {
            Event::Woke => self.observe(input),
            Event::Heard { tag, .. } if tag == WORK_SUBMITTED || tag == CUT_WANTED => {
                self.observe(input)
            }
            Event::Heard { .. } => self.unchanged(input),
            Event::Answered { asked, outcome } => self.answered(input, asked, outcome),
        }
    }
}

#[cfg(test)]
mod tests;
