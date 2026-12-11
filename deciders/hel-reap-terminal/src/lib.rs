//! What `hel.reap_terminal` decides: which entry under the run directory's worktree root is a
//! terminal bead's worktree or unclaimed scratch, and is asked to be removed, and when to look
//! again. It does no input or output: the listing and the scan are the `worker-housekeeping`
//! program's, and the rows of the listed entries' beads arrive as a fact.

use std::collections::BTreeMap;
use std::time::Duration;

use decider::calendar::Calendar;
use decider::{
    Arg, Ask, Asked, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request, Root, Row,
    Values, Watch,
};
use serde::{Deserialize, Serialize};

pub mod rules;

pub const NAME: &str = "hel.reap_terminal";
pub const OBSERVE: &str = "hel.reap_terminal.observe";
pub const DESTROY_WORKTREE: &str = "hel.reap_terminal.destroy_worktree";
pub const REMOVE_SCRATCH: &str = "hel.reap_terminal.remove_scratch";
pub const PRUNE: &str = "hel.reap_terminal.prune";
pub const EFFECTS: &[&str] = &[OBSERVE, DESTROY_WORKTREE, REMOVE_SCRATCH, PRUNE];

pub const CALENDAR_KEY: &str = "SPIRA_RUNTIME_HEL_REAP_TERMINAL_CALENDAR";
pub const JITTER_KEY: &str = "SPIRA_RUNTIME_HEL_REAP_TERMINAL_JITTER_SECS";
pub const MAX_AGE_KEY: &str = "SPIRA_SCRATCH_MAX_AGE_HOURS";
pub const KEYS: &[&str] = &[
    CALENDAR_KEY,
    JITTER_KEY,
    MAX_AGE_KEY,
    "SPIRA_RUN",
    "SPIRA_REAPLOG",
    "SPIRA_RELEASE",
];

/// The fact of every live lifecycle row: with none, the store has lost its rows and nothing is reaped.
pub const LIVE: &str = "live";
/// The fact of the lifecycle rows of the listed entries' names.
pub const STATES: &str = "states";
/// Stands for no name while no listed entries wait for their rows.
pub const NO_IDS: &str = "none";

const OBSERVE_DEADLINE_MS: u64 = 120_000;
const DESTROY_DEADLINE_MS: u64 = 120_000;
const SCRATCH_DEADLINE_MS: u64 = 60_000;
const PRUNE_DEADLINE_MS: u64 = 30_000;
/// The wake that follows a turn that only set what the next read needs.
const SETTLE_MS: u64 = 1_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unsaved {
    No,
    Yes,
    #[default]
    Unknown,
}

fn unsaved_of(u: Unsaved) -> rules::Unsaved {
    match u {
        Unsaved::No => rules::Unsaved::No,
        Unsaved::Yes => rules::Unsaved::Yes,
        Unsaved::Unknown => rules::Unsaved::Unknown,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub is_git: bool,
    pub repo: Option<String>,
    pub unsaved: Unsaved,
    pub age_secs: u64,
    /// Why a keep marker or a holder record holds the entry.
    pub held: Option<String>,
}

/// The scan of every entry under the worktree root, asked with the rows of their beads.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub entries: Vec<Entry>,
}

/// The names of the entries under the worktree root.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Listing {
    pub halted: bool,
    pub names: Vec<String>,
}

/// What the observe is asked: nothing for the listing, the entries' rows for the scan.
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
    Refused,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub phase: Phase,
    pub last_fired: Option<u64>,
    /// Removals asked and not yet answered, by entry name.
    pub open: Vec<String>,
    /// Each open checkout's repository, so a removal that succeeds prunes it.
    pub roots: BTreeMap<String, String>,
    /// Repositories that lost a worktree this pass: pruned once the last removal answers.
    pub prune: Vec<String>,
    /// Set while the listed names wait for their rows, which the next turn is handed.
    pub listed: bool,
    pub ids: String,
}

impl Default for Carry {
    fn default() -> Carry {
        Carry {
            phase: Phase::Idle,
            last_fired: None,
            open: vec![],
            roots: BTreeMap::new(),
            prune: vec![],
            listed: false,
            ids: NO_IDS.into(),
        }
    }
}

impl Carry {
    /// What a pass leaves: nothing but when it last removed something.
    fn ended(&self) -> Carry {
        Carry {
            last_fired: self.last_fired,
            ..Carry::default()
        }
    }
}

/// What of a carry a restart keeps: a change outside it is handed on unjournaled.
pub fn persisted(carry: &Carry) -> Carry {
    Carry {
        listed: false,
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

#[derive(Clone, Debug)]
pub struct Config {
    pub calendar: Calendar,
    pub jitter_ms: u64,
    pub max_age: Result<Duration, String>,
}

fn max_age(values: &Values) -> Result<Duration, String> {
    let raw = values.get(MAX_AGE_KEY)?;
    raw.trim()
        .parse::<u64>()
        .map(|h| Duration::from_secs(h * 3_600))
        .map_err(|_| format!("{MAX_AGE_KEY} must be a whole number of hours, got {raw:?}"))
}

fn jitter_ms(values: &Values) -> Result<u64, String> {
    let raw = values.get(JITTER_KEY)?;
    raw.trim()
        .parse::<u64>()
        .ok()
        .and_then(|s| s.checked_mul(1000))
        .ok_or_else(|| {
            format!("{JITTER_KEY} must be a non-negative integer of seconds, got {raw:?}")
        })
}

/// The jitter of a slot: the same for every turn that arms it, below the bound.
fn jitter_of(slot_ms: u64, bound_ms: u64) -> u64 {
    if bound_ms == 0 {
        return 0;
    }
    let mut x = slot_ms.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    (x ^ (x >> 31)) % bound_ms
}

/// When the next pass of the calendar falls: its next elapse after `now_ms`, and the slot's jitter.
pub fn slot_ms(config: &Config, now_ms: u64) -> u64 {
    let elapse = config.calendar.next_after(now_ms);
    elapse + jitter_of(elapse, config.jitter_ms)
}

fn probe(input: &ObserveIn) -> Effect {
    Effect::Probe(Request {
        name: OBSERVE.into(),
        key: OBSERVE.into(),
        input: serde_json::to_string(input).unwrap_or_default(),
        deadline_ms: OBSERVE_DEADLINE_MS,
    })
}

fn request(name: &str, key: String, input: String, deadline_ms: u64) -> Effect {
    Effect::Request(Request {
        name: name.into(),
        key,
        input,
        deadline_ms,
    })
}

/// The earliest moment an entry the pass kept stops being kept: a row-less one when it passes the
/// scratch age, and an entry a keep marker or holder record holds, looked at again a cadence on.
pub fn due(
    config: &Config,
    snap: &Snapshot,
    rows: &BTreeMap<String, String>,
    now_ms: u64,
) -> Option<u64> {
    let max_age = config.max_age.as_ref().ok()?.as_secs();
    let ageing = snap
        .entries
        .iter()
        .filter(|e| {
            e.held.is_none()
                && !e.name.starts_with('.')
                && !rows.contains_key(&e.name)
                && e.age_secs < max_age
        })
        .map(|e| now_ms + (max_age - e.age_secs) * 1000);
    let held = snap
        .entries
        .iter()
        .any(|e| e.held.is_some())
        .then(|| now_ms + config.calendar.next_after(0));
    ageing.chain(held).min()
}

/// The rows of the listed names, and none when the store holds no live row at all.
fn rows_of(facts: Result<&Facts, &str>) -> Result<BTreeMap<String, String>, String> {
    let facts = facts.map_err(str::to_string)?;
    let rows = |fact: &str| -> Result<Vec<serde_json::Value>, String> {
        serde_json::from_str(facts.read(fact)?).map_err(|e| format!("{fact} is unreadable: {e}"))
    };
    if rows(LIVE)?.is_empty() {
        return Err("the store lists no live row".into());
    }
    Ok(rows(STATES)?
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
            asks: vec![
                Ask::read(LIVE, vec![Arg::text("list"), Arg::text("--live")]),
                Ask::read(
                    STATES,
                    vec![
                        Arg::text("list"),
                        Arg::text("--ids"),
                        Arg::carried("/ids", NO_IDS), // not a path: a JSON pointer into the carry
                    ],
                ),
            ],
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
        let carried = input.carried;
        let slot = Some(slot_ms(input.config, input.now_ms));
        if !carried.listed {
            if carried.phase == Phase::Reaping {
                eprintln!(
                    "{NAME}: a wake in state reaping: {} removal(s) have not answered",
                    carried.open.len()
                );
            }
            return self.turn(
                input,
                carried.clone(),
                vec![probe(&ObserveIn::default())],
                slot,
            );
        }
        let waiting = Carry {
            listed: false,
            ids: NO_IDS.into(),
            ..carried.clone()
        };
        match rows_of(input.facts) {
            Ok(rows) => {
                let asked = ObserveIn { rows: Some(rows) };
                self.turn(input, waiting, vec![probe(&asked)], slot)
            }
            Err(why) => {
                eprintln!("{NAME}: the rows are unread, the pass is refused: {why}");
                let refused = Carry {
                    phase: Phase::Refused,
                    ..carried.ended()
                };
                self.turn(input, refused, vec![], slot)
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
            return self.turn(input, carried.ended(), vec![], None);
        }
        if listing.halted {
            return self.unchanged(input);
        }
        let next = Carry {
            listed: true,
            ids: if listing.names.is_empty() {
                NO_IDS.into()
            } else {
                listing.names.join(",")
            },
            ..carried.clone()
        };
        self.turn(input, next, vec![], Some(input.now_ms + SETTLE_MS))
    }

    /// One answered removal: the entry leaves `open`; a checkout that went marks its repository
    /// for the pass's prune; the last answer ends the pass and prunes.
    fn removed(&self, input: &Input<'_, Carry, Config>, body: &str, ok: bool) -> Decision<Carry> {
        let mut next = input.carried.clone();
        let name = next
            .open
            .iter()
            .position(|n| n == body.trim())
            .or(if next.open.is_empty() { None } else { Some(0) })
            .map(|i| next.open.remove(i));
        if let Some(root) = name.and_then(|n| next.roots.remove(&n)) {
            if ok && !next.prune.contains(&root) {
                next.prune.push(root);
            }
        }
        if !next.open.is_empty() {
            return self.turn(input, next, vec![], None);
        }
        let prunes = next
            .prune
            .iter()
            .map(|r| request(PRUNE, format!("prune:{r}"), r.clone(), PRUNE_DEADLINE_MS))
            .collect();
        let ended = next.ended();
        self.turn(input, ended, prunes, None)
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
        let carried = input.carried;
        if carried.phase == Phase::Reaping {
            return self.turn(input, carried.ended(), vec![], None);
        }
        let max_age = match &input.config.max_age {
            Ok(m) => *m,
            Err(why) => {
                eprintln!("{NAME}: refused: {why}");
                return self.unchanged(input);
            }
        };
        let mut next = carried.ended();
        let mut effects = vec![];
        for e in &snap.entries {
            let held = e.held.as_ref().map(|_| "held");
            let d = rules::decide(
                &e.name,
                rows.get(&e.name).map(String::as_str),
                e.is_git,
                if e.is_git {
                    unsaved_of(e.unsaved)
                } else {
                    rules::Unsaved::No
                },
                Duration::from_secs(e.age_secs),
                max_age,
                held,
            );
            let rules::Decision::Remove(why) = d else {
                continue;
            };
            let tag = if why == rules::Why::Terminal {
                "terminal"
            } else {
                "scratch"
            };
            match &e.repo {
                Some(root) => {
                    let destroy = Destroy {
                        id: e.name.clone(),
                        path: String::new(),
                        root: root.clone(),
                        why: format!("reap-terminal: {tag}"),
                    };
                    effects.push(request(
                        DESTROY_WORKTREE,
                        format!("{}:destroy", e.name),
                        serde_json::to_string(&destroy).unwrap_or_default(),
                        DESTROY_DEADLINE_MS,
                    ));
                    next.roots.insert(e.name.clone(), root.clone());
                }
                // A checkout whose repository does not resolve cannot go through the chokepoint.
                None if e.is_git => continue,
                None => effects.push(request(
                    REMOVE_SCRATCH,
                    e.name.clone(),
                    e.name.clone(),
                    SCRATCH_DEADLINE_MS,
                )),
            }
            next.open.push(e.name.clone());
        }
        if !effects.is_empty() {
            next.phase = Phase::Reaping;
            next.last_fired = Some(input.now_ms);
        }
        let slot = slot_ms(input.config, input.now_ms);
        let wake = due(input.config, &snap, &rows, input.now_ms).map_or(slot, |d| d.min(slot));
        self.turn(input, next, effects, Some(wake))
    }

    fn answered(
        &self,
        input: &Input<'_, Carry, Config>,
        asked: &Asked,
        outcome: &Outcome,
    ) -> Decision<Carry> {
        let (body, ok) = match outcome {
            Outcome::Shadowed => return self.unchanged(input),
            Outcome::Succeeded(body) => (body.as_str(), true),
            Outcome::Failed(why) => (why.as_str(), false),
            Outcome::TimedOut { .. } => ("", false),
        };
        match asked.name.as_str() {
            OBSERVE if !ok => self.unchanged(input),
            OBSERVE => {
                let rows = serde_json::from_str::<ObserveIn>(&asked.input)
                    .ok()
                    .and_then(|a| a.rows);
                match rows {
                    Some(_) => self.scanned(input, asked, body),
                    None => self.listed(input, body),
                }
            }
            DESTROY_WORKTREE | REMOVE_SCRATCH if input.carried.phase == Phase::Reaping => {
                self.removed(input, body, ok)
            }
            // A prune answers after its pass ended, as does a removal that outlived its pass.
            DESTROY_WORKTREE | REMOVE_SCRATCH | PRUNE => self.unchanged(input),
            other => {
                eprintln!("{NAME}: an answer to {other} is not expected");
                self.unchanged(input)
            }
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const ROWS: &'static [Row] = &[
        Row::Field("phase"),
        Row::Field("last_fired"),
        Row::Field("open"),
        Row::Map("roots"),
        Row::Field("prune"),
        Row::Field("listed"),
        Row::Field("ids"),
    ];
    const WATCHES: &'static [Watch] = &[Watch::UnderTo(Root::Run, "worktree", 1)];
    const TOPICS: &'static [&'static str] = &["world/state"];

    fn min_gap_ms(config: &Config) -> u64 {
        config.calendar.next_after(0)
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let raw = values.get(CALENDAR_KEY)?;
        Ok(Config {
            calendar: Calendar::parse(raw).map_err(|e| format!("{CALENDAR_KEY}: {e}"))?,
            jitter_ms: jitter_ms(values)?,
            max_age: max_age(values),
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
