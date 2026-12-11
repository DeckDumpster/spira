//! What `sweep.reclaim` decides: a wake asks the program that owns the host for a snapshot of it,
//! and the snapshot calls for the removals, maintenance, cache trim and log caps of one pass. The
//! pass is carried until every request of it has ended; a wake in between asks nothing.

use decider::{
    Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Root, Values, Watch,
};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "sweep.reclaim";
pub const OBSERVE: &str = "sweep.reclaim.observe";
pub const TRIM_CACHE: &str = "sweep.reclaim.trim_cache";
pub const MAINTAIN: &str = "sweep.reclaim.maintain";
pub const REMOVE_TMP: &str = "sweep.reclaim.remove_tmp";
pub const CAP_LOG: &str = "sweep.reclaim.cap_log";

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_SWEEP_RECLAIM_SECS";
pub const CACHE_DIR_KEY: &str = "SPIRA_RECLAIM_CACHE_DIR";
pub const STORE_ROOT_KEY: &str = "SPIRA_SCCACHE_DAV_ROOT";
pub const CACHE_CAP_KEY: &str = "SPIRA_RECLAIM_CACHE_CAP_GIB";
pub const TMP_ROOT_KEY: &str = "SPIRA_TMP_PROBE_PATH";
pub const TMP_IDLE_KEY: &str = "SPIRA_RECLAIM_TMP_IDLE_HOURS";
pub const LOG_CAP_KEY: &str = "SPIRA_RECLAIM_LOG_CAP_MB";
pub const LOG_KEEP_KEY: &str = "SPIRA_RECLAIM_LOG_KEEP";

pub const OBSERVE_DEADLINE_MS: u64 = 120_000;
pub const REMOVE_TMP_DEADLINE_MS: u64 = 300_000;
pub const TRIM_CACHE_DEADLINE_MS: u64 = 120_000;
pub const CAP_LOG_DEADLINE_MS: u64 = 120_000;
pub const MAINTAIN_DEADLINE_MS: u64 = 600_000;

/// How long a maintenance that found `objects/maintenance.lock` held waits before it asks again:
/// the age a lock must pass to be cleared.
pub const LOCK_RETRY_MS: u64 = 2 * MAINTAIN_DEADLINE_MS;

/// git's default for `maintenance.loose-objects.auto`.
const LOOSE_OBJECTS_AUTO: u64 = 100;
/// git's default for `maintenance.incremental-repack.auto`.
const INCREMENTAL_REPACK_AUTO: u64 = 10;

const GIB: u64 = 1 << 30;
const MIB: u64 = 1 << 20;

/// `Reclaim`, or why a candidate is skipped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Reclaim,
    Symlink,
    Special,
    #[default]
    Fresh,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Candidate {
    pub path: String,
    pub bytes: u64,
    pub age: u64,
    pub verdict: Verdict,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CacheFile {
    pub mtime: u64,
    pub bytes: u64,
    pub path: String,
}

/// One checkout to maintain: a row of the repo map, or the wiki.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Repo {
    pub name: String,
    pub path: String,
    /// Set when the row could not be read; the request reports it instead of maintaining.
    pub error: String,
    /// `None` when unknown.
    pub backlog: Option<Backlog>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Backlog {
    pub loose: u64,
    pub unindexed_packs: u64,
}

impl Repo {
    /// An unknown backlog is maintained, so git itself reports what is wrong with the row.
    fn needs_maintenance(&self) -> bool {
        !self.error.is_empty()
            || self.backlog.is_none_or(|b| {
                b.loose >= LOOSE_OBJECTS_AUTO || b.unindexed_packs >= INCREMENTAL_REPACK_AUTO
            })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LogFile {
    pub path: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub repos: Vec<Repo>,
    /// Oldest first.
    pub cache: Vec<CacheFile>,
    /// Top-level directories of the tmp root, oldest first.
    pub tmp: Vec<Candidate>,
    pub logs: Vec<LogFile>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Idle,
    Observing,
    Reclaiming,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub phase: Phase,
    /// Requests of the current pass still without an end.
    pub pending: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub cadence_ms: u64,
    pub cache_cap_bytes: u64,
    pub tmp_idle_secs: u64,
    pub log_cap_bytes: u64,
}

fn whole(values: &Values, key: &str) -> Result<u64, String> {
    let raw = values.get(key)?;
    raw.trim()
        .parse::<u64>()
        .map_err(|_| format!("{key} must be a whole number, got {raw:?}"))
}

/// The oldest of `files` (oldest first) to remove so the total is at or under `cap_bytes`.
fn trim_selection(files: &[CacheFile], cap_bytes: u64) -> Vec<String> {
    let mut total: u64 = files.iter().map(|f| f.bytes).sum();
    let mut out = vec![];
    for f in files {
        if total <= cap_bytes {
            break;
        }
        total -= f.bytes;
        out.push(f.path.clone());
    }
    out
}

fn request(name: &str, key: String, input: String, deadline_ms: u64) -> Effect {
    Effect::Request(Request {
        name: name.to_string(),
        key,
        input,
        deadline_ms,
    })
}

/// The requests a snapshot calls for: the tmp, maintain, cache and log legs.
fn plan(config: &Config, snap: &Snapshot) -> Vec<Effect> {
    let mut out = vec![];
    for c in snap.tmp.iter().filter(|c| c.verdict == Verdict::Reclaim) {
        out.push(request(
            REMOVE_TMP,
            format!("{}:{}", c.path, c.age),
            c.path.clone(),
            REMOVE_TMP_DEADLINE_MS,
        ));
    }
    for r in snap.repos.iter().filter(|r| r.needs_maintenance()) {
        out.push(request(
            MAINTAIN,
            format!("maintain:{}", r.name),
            serde_json::to_string(r).unwrap_or_default(),
            MAINTAIN_DEADLINE_MS,
        ));
    }
    let trim = trim_selection(&snap.cache, config.cache_cap_bytes);
    if !trim.is_empty() {
        out.push(request(
            TRIM_CACHE,
            "cache".into(),
            serde_json::to_string(&trim).unwrap_or_default(),
            TRIM_CACHE_DEADLINE_MS,
        ));
    }
    for l in snap.logs.iter().filter(|l| l.bytes > config.log_cap_bytes) {
        out.push(request(
            CAP_LOG,
            format!("log:{}:{}", l.path, l.bytes),
            l.path.clone(),
            CAP_LOG_DEADLINE_MS,
        ));
    }
    out
}

/// When the first tmp directory the snapshot found too fresh to reclaim has been idle long enough.
fn tmp_due(config: &Config, snap: &Snapshot, now_ms: u64) -> Option<u64> {
    snap.tmp
        .iter()
        .filter(|c| c.verdict == Verdict::Fresh && c.age < config.tmp_idle_secs)
        .map(|c| now_ms + (config.tmp_idle_secs - c.age) * 1000)
        .min()
}

#[derive(Default)]
pub struct Decide;

impl Decider for Decide {
    type State = Carry;
    type Config = Config;
    const ROWS: &'static [decider::Row] =
        &[decider::Row::Field("phase"), decider::Row::Field("pending")];
    const WATCHES: &'static [Watch] = &[
        Watch::FirstPathOrUnder {
            keys: &[CACHE_DIR_KEY, STORE_ROOT_KEY],
            root: Root::Run,
            under: "sccache-dav",
        },
        Watch::Path(TMP_ROOT_KEY),
        Watch::ObjectDirs,
        Watch::TreeTo(Root::Run, 0),
    ];

    fn min_gap_ms(config: &Config) -> u64 {
        config.cadence_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        values.get(TMP_ROOT_KEY)?;
        values.get(CACHE_DIR_KEY)?;
        values.get(STORE_ROOT_KEY)?;
        values.get("SPIRA_RUN")?;
        values.get("SPIRA_WIKI")?;
        whole(values, LOG_KEEP_KEY)?;
        Ok(Config {
            cadence_ms: values.positive::<u64>(CADENCE_KEY)? * 1000,
            cache_cap_bytes: whole(values, CACHE_CAP_KEY)? * GIB,
            tmp_idle_secs: whole(values, TMP_IDLE_KEY)? * 3_600,
            log_cap_bytes: whole(values, LOG_CAP_KEY)? * MIB,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        let mut decision = Decision {
            effects: vec![],
            carry: carry.clone(),
            next_wake_ms: None,
        };
        match input.event {
            Event::Woke if carry.phase == Phase::Reclaiming => {}
            Event::Woke => {
                decision.carry = Carry {
                    phase: Phase::Observing,
                    ..carry.clone()
                };
                decision.effects.push(Effect::Probe(Request {
                    name: OBSERVE.to_string(),
                    key: OBSERVE.to_string(),
                    input: String::new(),
                    deadline_ms: OBSERVE_DEADLINE_MS,
                }));
            }
            Event::Answered {
                asked: Asked { name, .. },
                outcome: Outcome::Succeeded(body),
            } if name == OBSERVE && carry.phase != Phase::Reclaiming => {
                let Ok(snap) = serde_json::from_str::<Snapshot>(body) else {
                    return decision;
                };
                decision.effects = plan(input.config, &snap);
                decision.carry = if decision.effects.is_empty() {
                    Carry::default()
                } else {
                    Carry {
                        phase: Phase::Reclaiming,
                        pending: decision.effects.len() as u32,
                    }
                };
                decision.next_wake_ms = tmp_due(input.config, &snap, input.now_ms);
            }
            Event::Answered {
                asked: Asked { name, .. },
                outcome,
            } if carry.phase == Phase::Reclaiming
                && [TRIM_CACHE, MAINTAIN, REMOVE_TMP, CAP_LOG].contains(&name.as_str()) =>
            {
                let pending = carry.pending.saturating_sub(1);
                decision.carry = if pending == 0 {
                    Carry::default()
                } else {
                    Carry {
                        pending,
                        ..carry.clone()
                    }
                };
                let refused = matches!(
                    outcome,
                    Outcome::Failed(_)
                        | Outcome::TimedOut {
                            lost_at_restart: false
                        }
                );
                if refused && name == MAINTAIN {
                    decision.next_wake_ms = Some(input.now_ms + LOCK_RETRY_MS);
                }
            }
            Event::Answered { .. } | Event::Heard { .. } => {}
        }
        decision
    }
}

#[cfg(test)]
mod tests;
