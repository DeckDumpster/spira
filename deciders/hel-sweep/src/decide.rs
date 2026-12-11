//! `hel.sweep` on the decider contract: the live rows holding an ask arrive as a fact, the observe
//! request reads git, the pidfiles, the forge and the rows of the branches it lists, and each send,
//! archive, worktree free, prune and landing record is an effect asked for.

use std::collections::BTreeSet;

use decider::{
    Arg, Ask, Asked, Decider, Decision, Effect, Event, Facts, ForgeKind, Input, Outcome, Root, Row,
    Values, Watch,
};
use unit_model::{EventKind, UnitRan, UNIT_RAN};

use super::{
    budget_ms, job_of_request, mark_handled, observe_next, park_cursor, persisted, pruned, step,
    PULL_REQUEST_DELIVERY,
    Carry, Config, Phase, Pruned, Send, Snapshot, Step, Target, BUDGET_KEY, FREE_WORKTREE,
    MIN_GAP_MS, NAME, OBSERVE, PRUNE, SEND, SUBMITTED_LABEL_KEY,
};

/// The fact name of the live rows holding an ask.
pub const ASKING: &str = "asking";

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![Ask::read(
                ASKING,
                ["list", "--live", "--hold", "ask"].map(Arg::text).to_vec(),
            )],
        }
    }
}

/// The live beads holding an ask, as the store listed them.
fn asking(facts: Result<&Facts, &str>) -> Result<BTreeSet<String>, String> {
    let printed = facts.map_err(str::to_string)?.read(ASKING)?;
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(printed).map_err(|e| format!("{ASKING} is unreadable: {e}"))?;
    Ok(rows
        .iter()
        .filter_map(|r| r["bead_id"].as_str())
        .map(str::to_string)
        .collect())
}

/// When the pass must be looked at again: at once when its budget stopped it, else at the open
/// pass's budget end after an observe.
fn wake(config: &Config, next: &Carry, observed: bool, now_ms: u64) -> Option<u64> {
    let budget_end = next
        .pass
        .as_ref()
        .zip(config.budget_ms.as_ref().ok())
        .map(|(p, budget)| p.started + budget)
        .filter(|_| observed);
    let resume = (next.phase == Phase::BudgetSpent).then_some(now_ms);
    budget_end.into_iter().chain(resume).min()
}

/// The forge repositories the wake's `pull_request` deliveries name.
fn pulled_repos(delivered: &[String]) -> impl Iterator<Item = String> + '_ {
    delivered
        .iter()
        .filter_map(|d| d.strip_prefix(PULL_REQUEST_DELIVERY))
        .map(str::to_string)
}

impl Decide {
    fn unchanged(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        Decision {
            effects: vec![],
            carry: input.carried.clone(),
            next_wake_ms: None,
        }
    }

    /// The machine's turn from `carry` (the carried state with this turn's cursor moves); a turn it
    /// refuses asks for nothing and keeps the cursor moves.
    fn turn(&self, input: &Input<'_, Carry, Config>, carry: Carry, s: &Step) -> Decision<Carry> {
        let (next, mut effects) = match step(input.config, &carry, s, input.now_ms) {
            Ok(stepped) => stepped,
            Err(why) => {
                eprintln!("{NAME}: refused: {why}");
                (carry, vec![])
            }
        };
        let observed = matches!(s, Step::Observed(_));
        let next_wake_ms = wake(input.config, &next, observed, input.now_ms);
        if next != *input.carried && persisted(&next) == persisted(input.carried) {
            effects.push(Effect::CarryUnjournaled);
        }
        Decision {
            effects,
            carry: next,
            next_wake_ms,
        }
    }

    fn observed(&self, input: &Input<'_, Carry, Config>, body: &str) -> Decision<Carry> {
        let Ok(mut snap) = serde_json::from_str::<Snapshot>(body) else {
            eprintln!("{NAME}: observe answered something that is not a snapshot");
            return self.unchanged(input);
        };
        // Unlisted, no bead is known to hold an ask, and no input a refusal is judged from moved.
        match asking(input.facts) {
            Ok(asking) => snap.asking = asking,
            Err(why) => {
                eprintln!("{NAME}: {}: the asks are unread: {why}", snap.repo);
                snap.inputs_unread = true;
            }
        }
        let mut carry = input.carried.clone();
        carry.pulled.remove(&snap.forge);
        if let Err(why) = park_cursor(&input.config.submitted_label, &mut carry.cursors, &snap) {
            eprintln!("{NAME}: refused: {why}");
        }
        self.turn(input, carry, &Step::Observed(&snap))
    }

    fn answered(
        &self,
        input: &Input<'_, Carry, Config>,
        asked: &Asked,
        outcome: &Outcome,
    ) -> Decision<Carry> {
        let effect = asked.name.as_str();
        if effect == OBSERVE {
            return match outcome {
                Outcome::Succeeded(body) => self.observed(input, body),
                _ => self.unchanged(input),
            };
        }
        let mut carry = input.carried.clone();
        if let Outcome::Succeeded(body) = outcome {
            match effect {
                SEND => {
                    if let Ok(s) = serde_json::from_str::<Send>(&asked.input) {
                        mark_handled(&mut carry.cursors, &s.repo, &s.br);
                    }
                }
                FREE_WORKTREE => {
                    if let Ok(t) = serde_json::from_str::<Target>(&asked.input) {
                        mark_handled(&mut carry.cursors, &t.repo, &t.br);
                    }
                }
                PRUNE => {
                    if let Ok(p) = serde_json::from_str::<Pruned>(body) {
                        pruned(&mut carry.cursors, &p);
                    }
                }
                _ => {}
            }
        }
        let s = Step::Outcome {
            effect,
            ok: matches!(outcome, Outcome::Succeeded(_)),
            job: job_of_request(effect, &asked.input),
        };
        self.turn(input, carry, &s)
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;
    const ROWS: &'static [Row] = &[
        Row::Field("phase"),
        Row::Field("last_fired"),
        Row::Field("pass"),
        Row::Field("tally"),
        Row::Map("jobs"),
        Row::Map("refused"),
        Row::Map("cursors"),
        Row::Set("pulled"),
    ];
    const HEARS: &'static [&'static str] = &[UNIT_RAN];
    const WATCHES: &'static [Watch] = &[
        Watch::File(Root::Run, "dwarf-*.pid"),
        Watch::File(Root::Run, "hold-*.pid"),
        Watch::File(Root::Run, "hold-*.unit"),
        Watch::RepoMap,
        Watch::Worktrees,
    ];
    const TOPICS: &'static [&'static str] =
        &["ref/@land", "ref/+/refs/heads/spira/#", "world/state"];
    const FORGE: &'static [ForgeKind] = &[ForgeKind::PullRequest];

    fn min_gap_ms(_config: &Config) -> u64 {
        MIN_GAP_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            submitted_label: values.get(SUBMITTED_LABEL_KEY)?.to_string(),
            budget_ms: budget_ms(values.get(BUDGET_KEY)?),
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        match input.event {
            Event::Woke => {
                let mut carry = input.carried.clone();
                carry.pulled.extend(pulled_repos(input.delivered));
                Decision {
                    effects: vec![observe_next("", &carry)],
                    carry,
                    next_wake_ms: None,
                }
            }
            Event::Heard { tag, body } if tag == UNIT_RAN => {
                let ran = UnitRan::from_event_kind(&EventKind::new(UNIT_RAN, body));
                match ran.as_ref().and_then(|r| Some((r.key_for(NAME)?, r.exit))) {
                    Some((key, exit)) => {
                        self.turn(input, input.carried.clone(), &Step::Ran { key, exit })
                    }
                    None => self.unchanged(input),
                }
            }
            Event::Heard { .. } => self.unchanged(input),
            Event::Answered { asked, outcome } => self.answered(input, asked, outcome),
        }
    }
}

#[cfg(test)]
mod tests;
