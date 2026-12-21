//! What `hel.reap_stale` decides: which worktree under the run directory is stale (its bead
//! finished, its branch merged, or nothing touched it for the idle window) and is asked to be
//! removed, and when to look again. It does no input or output: the listing and the scan are the
//! `worker-housekeeping` program's, and the rows of the listed trees' beads arrive as a fact.

use std::collections::BTreeMap;

use decider::{
    Arg, Ask, Asked, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request, Root, Row, Values,
    Watch,
};
use serde::{Deserialize, Serialize};

pub mod rules;
use rules::{reason, verdict, MERGED_GRACE_SECS, UNBEADED_IDLE_SECS};

pub const NAME: &str = "hel.reap_stale";
pub const OBSERVE: &str = "hel.reap_stale.observe";
pub const DESTROY_WORKTREE: &str = "hel.reap_stale.destroy_worktree";
pub const PRUNE: &str = "hel.reap_stale.prune";
pub const EFFECTS: &[&str] = &[OBSERVE, DESTROY_WORKTREE, PRUNE];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_HEL_REAP_STALE_SECS";
pub const IDLE_HOURS_KEY: &str = "SPIRA_RUNTIME_HEL_REAP_STALE_IDLE_HOURS";
pub const KEYS: &[&str] = &[
    CADENCE_KEY,
    IDLE_HOURS_KEY,
    "SPIRA_RUN",
    "SPIRA_REAPLOG",
    "SPIRA_RELEASE",
];

/// Stands between the id and the reason in the answer of a removal that was refused.
pub const REFUSED: &str = " refused: ";

/// The holder records whose writing or removal wakes the row; `hel::reap::HOLDER_RECORDS` is the
/// list a holder is read from.
pub const HOLDER_RECORDS: [&str; 3] = ["dwarf-*.pid", "hold-*.pid", "hold-*.unit"];

/// The fact of the lifecycle rows of the listed trees' beads.
pub const STATES: &str = "states";
/// Stands for no id while no listed trees wait for their rows.
pub const NO_IDS: &str = "none";

const OBSERVE_DEADLINE_MS: u64 = 120_000;
const DESTROY_DEADLINE_MS: u64 = 120_000;
const PRUNE_DEADLINE_MS: u64 = 30_000;
/// The wake that follows a turn that only set what the next read needs.
const SETTLE_MS: u64 = 1_000;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Worktree {
    pub id: String,
    pub path: String,
    pub branch: String,
    /// What keeps the tree in use; a tree with one is never a candidate.
    pub holder: Option<String>,
    pub merged_into: Option<String>,
    pub idle_secs: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Repo {
    pub name: String,
    pub root: String,
    pub landrefs: Vec<String>,
    pub worktrees: Vec<Worktree>,
}

/// The scan of every registered repository's worktrees, asked with the rows of their beads.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub halted: bool,
    pub repos: Vec<Repo>,
}

/// The ids of the trees without a holder, which are the ones whose bead is read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Listing {
    pub halted: bool,
    pub ids: Vec<String>,
}

/// What the observe is asked: nothing for the listing, the trees' rows for the scan.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ObserveIn {
    pub rows: Option<BTreeMap<String, String>>,
}

/// The pass machine. `Observing` is read from older journals and never entered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Idle,
    Observing,
    Reaping,
    Halted,
}

/// What a pass carries: where it is, and the listed ids whose rows its next turn is handed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub phase: Phase,
    pub ids: String,
}

impl Default for Carry {
    fn default() -> Carry {
        Carry {
            phase: Phase::Idle,
            ids: NO_IDS.into(),
        }
    }
}

/// What of a carry a restart keeps: a change outside it is handed on unjournaled.
pub fn persisted(carry: &Carry) -> Carry {
    Carry {
        ids: NO_IDS.into(),
        ..carry.clone()
    }
}

/// The `destroy_worktree` request's input.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Destroy {
    pub id: String,
    pub path: String,
    pub root: String,
    pub why: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// The least gap between two wakes.
    pub every_ms: u64,
    pub idle_secs: Result<u64, String>,
}

/// A lifecycle state as `rules::decide` reads it: every terminal row is finished.
fn finished_as(state: &str) -> &str {
    match state {
        "SUPERSEDED" | "DONE" => "DROPPED",
        s => s,
    }
}

fn idle_secs(values: &Values) -> Result<u64, String> {
    let raw = values.get(IDLE_HOURS_KEY)?;
    raw.trim()
        .parse::<u64>()
        .ok()
        .filter(|h| *h > 0)
        .map(|h| h * 3_600)
        .ok_or_else(|| {
            format!("{IDLE_HOURS_KEY} must be a positive whole number of hours, got {raw:?}")
        })
}

fn probe(input: &ObserveIn) -> Effect {
    Effect::Probe(Request {
        name: OBSERVE.into(),
        key: OBSERVE.into(),
        input: serde_json::to_string(input).unwrap_or_default(),
        deadline_ms: OBSERVE_DEADLINE_MS,
    })
}

/// The earliest moment a tree the pass kept becomes removable: the end of its idle window, or the
/// merged grace at which its merge can first be judged. A held tree arms no time: its holder's end
/// wakes the row.
pub fn due(
    config: &Config,
    snap: &Snapshot,
    rows: &BTreeMap<String, String>,
    now_ms: u64,
) -> Option<u64> {
    let window = *config.idle_secs.as_ref().ok()?;
    if snap.halted {
        return None;
    }
    let mut due = None::<u64>;
    let mut at =
        |secs: u64| due = Some(due.map_or(now_ms + secs * 1000, |d| d.min(now_ms + secs * 1000)));
    for t in snap.repos.iter().flat_map(|r| r.worktrees.iter()) {
        if t.holder.is_some() {
            continue;
        }
        let state = rows.get(&t.id).map(|s| finished_as(s));
        if state.is_some_and(|s| matches!(s, "closed" | "LANDED" | "DROPPED")) {
            continue;
        }
        let window = if state.is_none() {
            window.min(UNBEADED_IDLE_SECS)
        } else {
            window
        };
        if t.idle_secs < window {
            at(window - t.idle_secs);
        }
        if !t.branch.is_empty() && t.idle_secs < MERGED_GRACE_SECS {
            at(MERGED_GRACE_SECS - t.idle_secs);
        }
    }
    due
}

/// The rows the store printed for the listed ids, by id.
fn rows_of(facts: Result<&Facts, &str>) -> Result<BTreeMap<String, String>, String> {
    let printed = facts.map_err(str::to_string)?.read(STATES)?;
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(printed).map_err(|e| format!("{STATES} is unreadable: {e}"))?;
    Ok(rows
        .iter()
        .filter_map(|r| Some((r["bead_id"].as_str()?, r["state"].as_str()?)))
        .map(|(id, state)| (id.to_string(), state.to_string()))
        .collect())
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![Ask::read(
                STATES,
                vec![
                    Arg::text("list"),
                    Arg::text("--ids"),
                    Arg::carried("/ids", NO_IDS), // not a path: a JSON pointer into the carry
                ],
            )],
        }
    }
}

impl Decide {
    fn turn(
        &self,
        input: &Input<'_, Carry, Config>,
        next: Carry,
        mut effects: Vec<Effect>,
        next_wake_ms: Option<u64>,
    ) -> Decision<Carry> {
        if next != *input.carried && persisted(&next) == persisted(input.carried) {
            effects.push(Effect::CarryUnjournaled);
        }
        Decision {
            effects,
            carry: next,
            next_wake_ms,
        }
    }

    fn unchanged(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        self.turn(input, input.carried.clone(), vec![], None)
    }

    fn woke(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        if input.carried.ids == NO_IDS {
            return self.turn(
                input,
                input.carried.clone(),
                vec![probe(&ObserveIn::default())],
                None,
            );
        }
        let next = Carry {
            ids: NO_IDS.into(),
            ..input.carried.clone()
        };
        match rows_of(input.facts) {
            Ok(rows) => {
                let asked = ObserveIn { rows: Some(rows) };
                self.turn(input, next, vec![probe(&asked)], None)
            }
            Err(why) => {
                eprintln!("{NAME}: the rows of the listed trees are unread: {why}");
                self.turn(input, next, vec![], None)
            }
        }
    }

    fn listed(&self, input: &Input<'_, Carry, Config>, body: &str) -> Decision<Carry> {
        let Ok(listing) = serde_json::from_str::<Listing>(body) else {
            eprintln!("{NAME}: the listing is not one");
            return self.unchanged(input);
        };
        let carried = input.carried;
        if carried.phase == Phase::Reaping {
            return self.turn(input, Carry::default(), vec![], None);
        }
        if listing.halted {
            let next = Carry {
                phase: Phase::Halted,
                ids: NO_IDS.into(),
            };
            return self.turn(input, next, vec![], None);
        }
        if listing.ids.is_empty() {
            return self.turn(input, Carry::default(), vec![], None);
        }
        let next = Carry {
            ids: listing.ids.join(","),
            ..carried.clone()
        };
        self.turn(input, next, vec![], Some(input.now_ms + SETTLE_MS))
    }

    fn scanned(
        &self,
        input: &Input<'_, Carry, Config>,
        asked: &Asked,
        body: &str,
    ) -> Decision<Carry> {
        let Ok(snap) = serde_json::from_str::<Snapshot>(body) else {
            eprintln!("{NAME}: the scan is not one");
            return self.unchanged(input);
        };
        let rows = serde_json::from_str::<ObserveIn>(&asked.input)
            .ok()
            .and_then(|a| a.rows)
            .unwrap_or_default();
        if input.carried.phase == Phase::Reaping {
            return self.turn(input, Carry::default(), vec![], None);
        }
        if snap.halted {
            let next = Carry {
                phase: Phase::Halted,
                ids: NO_IDS.into(),
            };
            return self.turn(input, next, vec![], None);
        }
        let window = match &input.config.idle_secs {
            Ok(w) => *w,
            Err(why) => {
                eprintln!("{NAME}: refused: {why}");
                return self.unchanged(input);
            }
        };
        let mut effects = vec![];
        for r in &snap.repos {
            for t in &r.worktrees {
                let state = rows.get(&t.id).map(|s| finished_as(s));
                let Some(why) = reason(&verdict(
                    state,
                    t.merged_into.as_deref(),
                    t.idle_secs,
                    t.holder.is_some(),
                    window,
                )) else {
                    continue;
                };
                let destroy = Destroy {
                    id: t.id.clone(),
                    path: t.path.clone(),
                    root: r.root.clone(),
                    why: format!("reaper: {why}"),
                };
                effects.push(Effect::Request(Request {
                    name: DESTROY_WORKTREE.into(),
                    key: format!("{}:{}", t.id, t.path),
                    input: serde_json::to_string(&destroy).unwrap_or_default(),
                    deadline_ms: DESTROY_DEADLINE_MS,
                }));
            }
        }
        let next = Carry {
            phase: if effects.is_empty() {
                Phase::Idle
            } else {
                Phase::Reaping
            },
            ids: NO_IDS.into(),
        };
        let wake = due(input.config, &snap, &rows, input.now_ms);
        self.turn(input, next, effects, wake)
    }

    fn answered(
        &self,
        input: &Input<'_, Carry, Config>,
        asked: &Asked,
        outcome: &Outcome,
    ) -> Decision<Carry> {
        match (asked.name.as_str(), outcome) {
            (_, Outcome::Shadowed) => self.unchanged(input),
            (OBSERVE, Outcome::Succeeded(body)) => {
                let rows = serde_json::from_str::<ObserveIn>(&asked.input)
                    .ok()
                    .and_then(|a| a.rows);
                match rows {
                    Some(_) => self.scanned(input, asked, body),
                    None => self.listed(input, body),
                }
            }
            (OBSERVE, _) => self.unchanged(input),
            (DESTROY_WORKTREE, Outcome::Succeeded(id)) if !id.contains(REFUSED) => {
                let prune = Effect::Request(Request {
                    name: PRUNE.into(),
                    key: format!("prune:{id}"),
                    input: id.clone(),
                    deadline_ms: PRUNE_DEADLINE_MS,
                });
                self.turn(input, input.carried.clone(), vec![prune], None)
            }
            (DESTROY_WORKTREE, _) => self.unchanged(input),
            (PRUNE, _) => self.turn(input, Carry::default(), vec![], None),
            (other, _) => {
                eprintln!("{NAME}: an answer to {other} is not expected");
                self.unchanged(input)
            }
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const ROWS: &'static [Row] = &[Row::Field("phase"), Row::Field("ids")];
    const WATCHES: &'static [Watch] = &[
        Watch::Worktrees,
        Watch::RepoMap,
        Watch::File(Root::Run, HOLDER_RECORDS[0]),
        Watch::File(Root::Run, HOLDER_RECORDS[1]),
        Watch::File(Root::Run, HOLDER_RECORDS[2]),
        Watch::EachDirFileUnder(Root::Run, "worktree", ".spira-keep"),
    ];
    const UNITS: &'static [&'static str] = &["*"];
    const TOPICS: &'static [&'static str] = &["ref/@land", "world/state"];

    fn min_gap_ms(config: &Config) -> u64 {
        config.every_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            every_ms: values
                .positive::<u64>(CADENCE_KEY)
                .map_or(0, |secs| secs * 1000),
            idle_secs: idle_secs(values),
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        match input.event {
            Event::Woke => self.woke(input),
            Event::Heard { .. } => self.unchanged(input),
            Event::Answered { asked, outcome } => self.answered(input, asked, outcome),
        }
    }
}

#[cfg(test)]
mod tests;
