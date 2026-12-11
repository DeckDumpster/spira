//! What `sweep.archive` decides: a wake asks `worker-housekeeping` which transcripts changed since
//! they were archived, stores them one at a time, asks for the index once every store has ended
//! and names the retired worktrees' project directories to reclaim.

use std::collections::{BTreeMap, HashSet};

use decider::{
    Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Values, Watch,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const NAME: &str = "sweep.archive";
pub const OBSERVE: &str = "sweep.archive.observe";
pub const STORE: &str = "sweep.archive.store";
pub const INDEX: &str = "sweep.archive.index";
pub const RECLAIM: &str = "sweep.archive.reclaim";

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_SWEEP_ARCHIVE_SECS";
pub const WINDOW_KEY: &str = "SPIRA_TOKEN_WINDOW_H";
pub const ARCHIVE_KEY: &str = "SPIRA_ARCHIVE";
pub const PROJECTS_KEY: &str = "SPIRA_TOKEN_PROJECTS";
pub const RUN_KEY: &str = "SPIRA_RUN";

pub const OBSERVE_DEADLINE_MS: u64 = 60_000;
pub const STORE_DEADLINE_MS: u64 = 300_000;
pub const INDEX_DEADLINE_MS: u64 = 60_000;
pub const RECLAIM_DEADLINE_MS: u64 = 300_000;

/// The most transcripts one pass stores: the carry names each in flight and is journaled as one
/// record, which the store refuses past its string limit.
pub const PASS_MAX: usize = 200;
/// The most carry bytes one pass names, half the store's string limit.
pub const PASS_CARRY_BYTES: usize = 32 * 1024;
/// The most directories one pass reclaims, so a backlog clears over hours with no burst on the disk.
pub const RECLAIM_PASS_MAX: usize = 100;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Source {
    pub rel: String,
    pub size: u64,
    pub mtime: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IndexRow {
    pub bytes: u64,
    pub mtime: u64,
    pub body_exists: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub sources: Vec<Source>,
    pub index: BTreeMap<String, IndexRow>,
    pub projects_dir_exists: bool,
    /// A configured (not default) projects dir that is missing decides nothing.
    pub projects_dir_configured: bool,
    /// Slugs of the live entries of the worktree root.
    pub live: Vec<String>,
    /// `slug(worktree root)-`; empty when the worktree root could not be read, which reclaims nothing.
    pub prefix: String,
    pub dirs: Vec<WorktreeDir>,
    /// Wall-clock seconds at the observe.
    pub now: u64,
    /// Rows a store left in `pending/` that no index pass has merged.
    pub unindexed: bool,
}

/// A project directory shaped like a worktree's: its source key, its name, and the newest mtime of anything in it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorktreeDir {
    pub key: String,
    pub name: String,
    pub newest: u64,
}

/// What [`RECLAIM`] carries: the directories named, and the window they must be older than.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reclaim {
    pub keys: Vec<String>,
    pub window_secs: u64,
}

/// What [`STORE`] carries: one transcript, at the size and mtime the observe saw.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Store {
    pub rel: String,
    pub size: u64,
    pub mtime: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Unseen,
    Changed,
    Storing,
    Stored,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Index {
    #[default]
    Current,
    Stale,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub rels: BTreeMap<String, Phase>,
    /// Stores of the pass not yet requested, reversed: one is requested per ended store, so the host pool never holds the pass.
    pub queue: Vec<Store>,
    pub index: Index,
    /// The pass named fewer transcripts than were unstored; kept in memory only.
    pub more: bool,
}

/// The cadence is the least time between two wakes; the window is how long a retired worktree's
/// directory must have been quiet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub cadence_ms: u64,
    pub window_secs: u64,
}

/// A directory named like a worktree's that no live worktree's slug equals or begins.
pub fn retired(name: &str, prefix: &str, live: &[String]) -> bool {
    !prefix.is_empty()
        && name.starts_with(prefix)
        && !live.iter().any(|l| {
            name == l
                || name
                    .strip_prefix(l.as_str())
                    .is_some_and(|r| r.starts_with('-'))
        })
}

fn request(name: &str, key: &str, input: String, deadline_ms: u64) -> Request {
    Request {
        name: name.to_string(),
        key: key.to_string(),
        input,
        deadline_ms,
    }
}

/// The next queued store, marked storing.
fn next_store(c: &mut Carry) -> Option<Effect> {
    let body = c.queue.pop()?;
    c.rels.insert(body.rel.clone(), Phase::Storing);
    Some(Effect::Request(request(
        STORE,
        &format!("archive/{}/{}/{}", body.rel, body.size, body.mtime),
        serde_json::to_string(&body).unwrap_or_default(),
        STORE_DEADLINE_MS,
    )))
}

fn index_request() -> Effect {
    Effect::Request(request(
        INDEX,
        "archive/index",
        String::new(),
        INDEX_DEADLINE_MS,
    ))
}

fn current(s: &Snapshot, src: &Source) -> bool {
    s.index
        .get(&src.rel)
        .is_some_and(|r| r.bytes == src.size && r.mtime == src.mtime && r.body_exists)
}

/// The retired worktrees' directories every transcript of which is archived and none touched in the window, at most one pass's worth.
fn reclaimable(window_secs: u64, s: &Snapshot) -> Vec<String> {
    if s.dirs.is_empty() {
        return vec![];
    }
    let cutoff = s.now.saturating_sub(window_secs);
    let mut unarchived = HashSet::new();
    for src in s.sources.iter().filter(|src| !current(s, src)) {
        for (i, _) in src.rel.match_indices('/') {
            unarchived.insert(&src.rel[..i]);
        }
    }
    let mut keys: Vec<&str> = s
        .dirs
        .iter()
        .filter(|d| {
            retired(&d.name, &s.prefix, &s.live)
                && !unarchived.contains(d.key.as_str())
                && d.newest < cutoff
        })
        .map(|d| d.key.as_str())
        .collect();
    keys.sort();
    let mut named = 0;
    let mut out = vec![];
    for k in keys.into_iter().take(RECLAIM_PASS_MAX) {
        named += k.len() + 4;
        if named > PASS_CARRY_BYTES && !out.is_empty() {
            break;
        }
        out.push(k.to_string());
    }
    out
}

fn observed(config: &Config, carry: &Carry, s: &Snapshot) -> Decision<Carry> {
    let mut decision = Decision {
        effects: vec![],
        carry: carry.clone(),
        next_wake_ms: None,
    };
    if !s.projects_dir_exists {
        if !s.projects_dir_configured {
            decision.carry = Carry {
                index: carry.index,
                ..Carry::default()
            };
        }
        return decision;
    }
    let next = &mut decision.carry;
    next.rels.clear();
    next.queue.clear();
    let mut named = 0;
    for src in s
        .sources
        .iter()
        .filter(|src| !current(s, src))
        .take(PASS_MAX)
    {
        named += src.rel.len() + 80;
        if named > PASS_CARRY_BYTES && !next.queue.is_empty() {
            break;
        }
        next.queue.push(Store {
            rel: src.rel.clone(),
            size: src.size,
            mtime: src.mtime,
        });
    }
    next.more = s.sources.iter().filter(|src| !current(s, src)).count() > next.queue.len();
    next.queue.reverse();
    decision.effects.extend(next_store(next));
    if s.unindexed && decision.effects.is_empty() {
        next.index = Index::Stale;
        decision.effects.push(index_request());
    }
    let keys = reclaimable(config.window_secs, s);
    if !keys.is_empty() {
        let sha: String = Sha256::digest(keys.join("\n").as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        decision.effects.push(Effect::Request(request(
            RECLAIM,
            &format!("archive/reclaim/{sha}"),
            serde_json::to_string(&Reclaim {
                keys,
                window_secs: config.window_secs,
            })
            .unwrap_or_default(),
            RECLAIM_DEADLINE_MS,
        )));
    }
    decision
}

/// The transcript a store's answer is about: a success names it, a failure names it before the
/// first `: `, and an ended request with no answer names none.
fn rel_of(outcome: &Outcome) -> (&str, bool) {
    match outcome {
        Outcome::Succeeded(body) => (body.trim(), true),
        Outcome::Failed(body) => (body.split(": ").next().unwrap_or_default(), false),
        Outcome::TimedOut { .. } | Outcome::Shadowed => ("", false),
    }
}

fn stored(carry: &Carry, outcome: &Outcome) -> Decision<Carry> {
    let mut next = carry.clone();
    let (rel, ok) = rel_of(outcome);
    let unchanged = |carry: &Carry| Decision {
        effects: vec![],
        carry: carry.clone(),
        next_wake_ms: None,
    };
    match carry.rels.get(rel) {
        Some(Phase::Storing) => {}
        Some(_) => return unchanged(carry),
        None if !ok => {
            let effects = next_store(&mut next).into_iter().collect();
            return Decision {
                effects,
                carry: next,
                next_wake_ms: None,
            };
        }
        None => return unchanged(carry),
    }
    next.rels.insert(
        rel.to_string(),
        if ok { Phase::Stored } else { Phase::Changed },
    );
    if ok {
        next.index = Index::Stale;
    }
    let mut effects: Vec<Effect> = next_store(&mut next).into_iter().collect();
    if effects.is_empty()
        && !next.rels.values().any(|p| *p == Phase::Storing)
        && next.index == Index::Stale
    {
        effects.push(index_request());
    }
    Decision {
        effects,
        carry: next,
        next_wake_ms: None,
    }
}

fn indexed(carry: &Carry, outcome: &Outcome, now_ms: u64) -> Decision<Carry> {
    let mut decision = Decision {
        effects: vec![],
        carry: carry.clone(),
        next_wake_ms: None,
    };
    if carry.rels.values().any(|p| *p == Phase::Storing) {
        return decision;
    }
    if matches!(outcome, Outcome::Succeeded(_)) {
        decision.carry.index = Index::Current;
        decision.next_wake_ms = carry.more.then_some(now_ms);
    }
    decision
}

#[derive(Default)]
pub struct Decide;

impl Decider for Decide {
    type State = Carry;
    type Config = Config;
    const ROWS: &'static [decider::Row] = &[
        decider::Row::Map("rels"),
        decider::Row::Field("queue"),
        decider::Row::Field("index"),
    ];
    const WATCHES: &'static [Watch] = &[
        Watch::PathTreeTo(PROJECTS_KEY, 1),
        Watch::PersonaTreeTo("projects", 1),
        Watch::PathUnder(ARCHIVE_KEY, "heard.log"),
    ];

    fn min_gap_ms(config: &Config) -> u64 {
        config.cadence_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        for key in [ARCHIVE_KEY, PROJECTS_KEY, RUN_KEY] {
            values.get(key)?;
        }
        let raw = values.get(WINDOW_KEY)?;
        let hours: f64 = raw
            .trim()
            .parse()
            .map_err(|e| format!("{WINDOW_KEY} = {raw:?} does not parse: {e}"))?;
        if !hours.is_finite() || hours <= 0.0 {
            return Err(format!("{WINDOW_KEY} = {raw:?} is not a window"));
        }
        Ok(Config {
            cadence_ms: values.positive::<u64>(CADENCE_KEY)? * 1000,
            window_secs: (hours * 3600.0) as u64,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        let mut decision = match input.event {
            Event::Woke => Decision {
                effects: vec![Effect::Probe(request(
                    OBSERVE,
                    OBSERVE,
                    String::new(),
                    OBSERVE_DEADLINE_MS,
                ))],
                carry: carry.clone(),
                next_wake_ms: None,
            },
            Event::Answered {
                asked: Asked { name, .. },
                outcome: Outcome::Succeeded(body),
            } if name == OBSERVE => match serde_json::from_str::<Snapshot>(body) {
                Ok(s) => observed(input.config, carry, &s),
                Err(_) => Decision {
                    effects: vec![],
                    carry: carry.clone(),
                    next_wake_ms: None,
                },
            },
            Event::Answered {
                asked: Asked { name, .. },
                outcome,
            } if !matches!(outcome, Outcome::Shadowed) && name == STORE => stored(carry, outcome),
            Event::Answered {
                asked: Asked { name, .. },
                outcome,
            } if !matches!(outcome, Outcome::Shadowed) && name == INDEX => {
                indexed(carry, outcome, input.now_ms)
            }
            Event::Answered { .. } | Event::Heard { .. } => Decision {
                effects: vec![],
                carry: carry.clone(),
                next_wake_ms: None,
            },
        };
        let kept = |c: &Carry| Carry {
            more: false,
            ..c.clone()
        };
        if &decision.carry != carry && kept(&decision.carry) == kept(carry) {
            decision.effects.push(Effect::CarryUnjournaled);
        }
        decision
    }
}

#[cfg(test)]
mod tests;
