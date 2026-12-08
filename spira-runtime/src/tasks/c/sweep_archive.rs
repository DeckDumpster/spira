//! # sweep.archive — contract
//!
//! Family C of the scheduler consolidation, ported. The sections below are the contract page `wiki/projects/spira/designs/tasks/sweep-archive.md`;
//! its Acceptance section is the test file `tests/it/task_c_sweep_archive.rs`.
//!
//! ## Tick
//!
//! - No period. A change to a transcript root or a project directory under it wakes the task, as
//!   does a line in `$SPIRA_ARCHIVE/heard.log` (the probe's own watch, for directories made since
//!   the start) and the delivery of its files when the runtime starts; `SPIRA_RUNTIME_SWEEP_ARCHIVE_SECS` is the minimum
//!   gap between two passes.
//! - This task is the archive's only writer on a cause: no session-end hook archives anything.
//!   `archive.sh sweep` is the operator's, and takes the same `flock` on `$SPIRA_ARCHIVE/.lock`.
//! - **Single-flight:** yes. No `world guard`.
//!
//! ## Observe
//!
//! `sweep.archive.observe` (probe, host, deadline 60 s) returns:
//!
//! ```text
//! Snapshot { sources: Vec<{rel, size, mtime}>, index: BTreeMap<rel, {bytes, mtime, body_exists}>, projects_dir_exists: bool,
//!            live: Vec<slug>, prefix, dirs: Vec<{key, name, newest}>, now, unindexed }
//! ```
//!
//! - `sources`: only the transcripts written or found since they were last archived ([`live`]
//!   says how), at most one more than [`PASS_MAX`]; a missing extra root adds nothing. Roots are
//!   `$SPIRA_TOKEN_PROJECTS` and each `persona.<rune>.claude_config_dir/projects`, keyed
//!   `claude-config/<rune>/<rel>` (`claude-config/<rune>/<account_key>/<rel>` per directory of a list).
//! - `index`: the records of those sources, `$SPIRA_ARCHIVE/rows/<rel>.json` (or the row still in
//!   `pending/`). The index itself is read whole only when `live.json` is absent or the watch lost
//!   events. A body is looked for only after a restart, for the transcripts then live.
//! - `unindexed`: `pending/` holds rows an index pass has not merged.
//! - `live`, `prefix`, `dirs`: the slugs of the entries of `$SPIRA_RUN/worktree`, `slug(that)-`, and each
//!   retired worktree's top-level project directory, with the newest mtime of any file in
//!   it. An unreadable worktree root leaves `prefix` empty, so nothing is reclaimed.
//! - No lifecycle-store reads.
//!
//! ## Decide
//!
//! A source is stored iff it has no record, or `bytes`/`mtime` differ, or the body is missing.
//! `unindexed` with nothing to store asks for the index. Missing default projects dir → nothing;
//! a configured one that is missing → refuse. Rows whose source vanished are **kept**.
//! A worktree-shaped directory is **named for reclaim** when no live slug equals its name or begins it
//! (`<slug>-…`), none of the `sources` under it is stale, and its newest file is older than
//! `SPIRA_TOKEN_WINDOW_H` (a missing or unparseable value is an error). At most `RECLAIM_PASS_MAX`
//! are named, in one act, within `PASS_CARRY_BYTES`; a `RECLAIM` outcome re-passes nothing.
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `sweep.archive.store` (one per changed rel, one in flight at a time) | host | 300 s per transcript | `archive/<rel>/<size>/<mtime>` | a source outside `$SPIRA_TOKEN_PROJECTS` and every `claude-config/<rune>` root; an unreadable source (skipped); the lock held too long by another writer |
//! | `sweep.archive.index` | host | 60 s | `archive/index/<sha of row set>` | — ; appends the pending rows and keeps each as its source's record; rewrites the index only when its lines exceed twice its distinct sources, counted in `index.counts.json` |
//! | `sweep.archive.reclaim` (at most one in flight) | host | 300 s | `archive/reclaim/<sha of the named set>` | under the archive lock, each directory is checked again on disk and kept, with its reason in the outcome, if it is not a top-level directory of a root, has a live slug, was touched in the window, or has a file with no matching row, a different size or mtime, or no body; the rest are removed whole (`remove_dir_all`), and no index row or body is removed |
//!
//! `store` reads the source once, from its cursor to the size at open, in 8 MiB frames: each frame is
//! hashed, scanned and compressed (`zstd`, else `gzip`, as a child over stdin) as it is read, so no
//! frozen copy is made. A full copy builds `bodies/<rel>.zst|.gz.part` and renames it, removing the
//! other extension; growth appends frames to the body, and concatenated frames decompress as one
//! stream, so `archive.sh restore` and `verify` need no change. `cursors/<rel>.json`, written after
//! the pending row, holds the source inode and offset, a hash of the 4 KiB before that offset, the
//! SHA-256 state at the last 64-byte boundary, the line-scan state at the last newline, and the
//! body's inode, length and extension. A cursor that is missing, unparseable or mismatching, a
//! shorter source, or the other compressor makes the pass a full copy; so does a body another writer
//! rewrote or a torn append. The row's `sha256` covers the whole stored transcript.
//! A pass over a transcript its cursor already covers rewrites no body and no cursor. Written bytes are pushed as `spira_archive_bytes_written` by kind.
//! The index is append-only between compactions: the last row per `source` wins on read, the
//! bridge id is inherited by session id, and `archive.sh` reads it the same way.
//! Nothing ever deletes a body (`:35-37`).
//!
//! ## Silence
//!
//! A pass with nothing new writes nothing and journals nothing beyond the probe.
//!
//! ## Replaces
//!
//! - Unit `spira-archive-prod.service` / `.timer`; output `run/archive.log`.
//! - Config keys pinned: `SPIRA_ARCHIVE` (default `$SPIRA_RUN/archive`),
//!   `SPIRA_TOKEN_PROJECTS` (default `$HOME/.claude/projects`).
//! - `archive.sh query|lineage|restore|verify|where` stay as the operator CLI.
//!

use std::collections::BTreeMap;

use runtime::event::EventKindTag;
use serde::{Deserialize, Serialize};

use crate::tasks::b::kit::{Act, Cadence, Cfg, Decision, Input, Spec};

pub mod live;

pub const NAME: &str = "sweep.archive";
pub const STREAM: &str = "task.sweep.archive";
pub const TICK: EventKindTag = "sweep.archive.tick";
pub const STATE: EventKindTag = "sweep.archive.state";

pub const OBSERVE: &str = "sweep.archive.observe";
pub const STORE: &str = "sweep.archive.store";
pub const INDEX: &str = "sweep.archive.index";
pub const RECLAIM: &str = "sweep.archive.reclaim";

/// The most transcripts one pass stores. The carry names each in flight and is journaled as one
/// record, so an unbounded pass overflowed the store's string limit and crashed the scheduler
/// on every boot; the rest are stored by the next pass.
pub const PASS_MAX: usize = 200;
/// The most carry bytes one pass names, half the store's string limit: paths vary in length, so a
/// count alone does not keep the record under it.
pub const PASS_CARRY_BYTES: usize = 32 * 1024;
/// The most directories one pass reclaims: 100 a pass at the 20-minute tick is about 300 an hour, so a backlog of thousands clears in hours with no burst on the disk.
pub const RECLAIM_PASS_MAX: usize = 100;
pub const EFFECTS: &[&str] = &[OBSERVE, STORE, INDEX, RECLAIM];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_SWEEP_ARCHIVE_SECS";
pub const WINDOW_KEY: &str = "SPIRA_TOKEN_WINDOW_H";
pub const KEYS: &[&str] = &[
    CADENCE_KEY,
    "SPIRA_ARCHIVE",
    "SPIRA_TOKEN_PROJECTS",
    "SPIRA_RUN",
    WINDOW_KEY,
];

pub const SPEC: Spec = Spec {
    name: NAME,
    stream: STREAM,
    tick: TICK,
    state: STATE,
    probe: OBSERVE,
    probe_deadline_ms: 60_000,
    cadence_key: CADENCE_KEY,
    calendar: false,
    effects: EFFECTS,
    keys: KEYS,
    probe_input_key: None,
    jitter_key: None,
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Source {
    pub rel: String,
    pub size: u64,
    pub mtime: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Row {
    pub bytes: u64,
    pub mtime: u64,
    pub body_exists: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub sources: Vec<Source>,
    pub index: BTreeMap<String, Row>,
    pub projects_dir_exists: bool,
    /// A configured (not default) projects dir that is missing refuses.
    pub projects_dir_configured: bool,
    /// Slugs of the live entries of the worktree root.
    pub live: Vec<String>,
    /// `slug(worktree root)-`; empty when the worktree root could not be read, which reclaims nothing.
    pub prefix: String,
    /// Top-level project directories whose name has `prefix`.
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

/// Per rel and for the index (T3).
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

/// `state × event → state` per rel. An `index` while a `store` of the same pass is in flight
/// is refused naming `storing`.
pub const TRANSITIONS: &[(Phase, &str, Phase)] = &[
    (Phase::Unseen, "store", Phase::Storing),
    (Phase::Changed, "store", Phase::Storing),
    (Phase::Storing, "store:ok", Phase::Stored),
    (Phase::Storing, "store:failed", Phase::Changed),
    (Phase::Stored, "changed", Phase::Changed),
];
pub const INDEX_TRANSITIONS: &[(Index, &str, Index)] = &[
    (Index::Current, "stored", Index::Stale),
    (Index::Stale, "index:ok", Index::Current),
];

/// No carry beyond the pass in flight.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub rels: BTreeMap<String, Phase>,
    /// Stores of the pass not yet requested: one is issued per completed store, so the host pool never holds the pass.
    pub queue: Vec<Store>,
    pub index: Index,
    /// The pass named fewer transcripts than were unstored: the rest wait for this one to end.
    pub more: bool,
}

pub struct SweepArchive {
    pub cadence: Cadence,
    pub cfg: Cfg,
}

/// What [`STORE`] carries: one transcript, at the size and mtime the probe saw.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Store {
    pub rel: String,
    pub size: u64,
    pub mtime: u64,
}

fn phase_name(p: Phase) -> String {
    serde_json::to_value(p)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// The next queued store, marked storing; the queue is kept reversed so this pops the pass in order.
fn next_store(c: &mut Carry) -> Result<Option<Act>, String> {
    let Some(body) = c.queue.pop() else {
        return Ok(None);
    };
    c.rels.insert(body.rel.clone(), Phase::Storing);
    Ok(Some(Act {
        name: STORE.into(),
        key: format!("archive/{}/{}/{}", body.rel, body.size, body.mtime),
        input: serde_json::to_string(&body).map_err(|e| e.to_string())?,
        deadline_ms: 300_000,
        probe: false,
    }))
}

fn index_act() -> Act {
    Act {
        name: INDEX.into(),
        key: "archive/index".into(),
        input: String::new(),
        deadline_ms: 60_000,
        probe: false,
    }
}

fn current(s: &Snapshot, src: &Source) -> bool {
    s.index
        .get(&src.rel)
        .is_some_and(|r| r.bytes == src.size && r.mtime == src.mtime && r.body_exists)
}

/// The window in seconds from config; a missing or unparseable value is an error, never a default.
fn window_secs(cfg: &Cfg) -> Result<u64, String> {
    let raw = cfg
        .get(WINDOW_KEY)
        .ok_or_else(|| format!("{NAME}: {WINDOW_KEY} is not in the settings"))?;
    let hours: f64 = raw
        .trim()
        .parse()
        .map_err(|e| format!("{NAME}: {WINDOW_KEY} = {raw:?} does not parse: {e}"))?;
    if !hours.is_finite() || hours <= 0.0 {
        return Err(format!("{NAME}: {WINDOW_KEY} = {raw:?} is not a window"));
    }
    Ok((hours * 3600.0) as u64)
}

/// The retired worktrees' directories every transcript of which is archived and none touched in the window, at most one pass's worth.
fn reclaimable(cfg: &Cfg, s: &Snapshot) -> Result<(Vec<String>, u64), String> {
    if s.dirs.is_empty() {
        return Ok((vec![], 0));
    }
    let window = window_secs(cfg)?;
    let cutoff = s.now.saturating_sub(window);
    let mut unarchived = std::collections::HashSet::new();
    for src in s.sources.iter().filter(|src| !current(s, src)) {
        for (i, _) in src.rel.match_indices('/') {
            unarchived.insert(&src.rel[..i]);
        }
    }
    let mut keys: Vec<&str> = s
        .dirs
        .iter()
        .filter(|d| {
            archive::retired(&d.name, &s.prefix, &s.live)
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
    Ok((out, window))
}

/// The fast path: store a source with no index row, a size or mtime change, or no body.
pub fn decide(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Decision<Carry> {
    let mut next = carry.clone();
    match input {
        Input::Fire => Ok((next, vec![])),
        Input::Observed(s) => {
            if !s.projects_dir_exists {
                if s.projects_dir_configured {
                    return Err(format!("{NAME}: the configured transcript directory (SPIRA_TOKEN_PROJECTS) does not exist"));
                }
                return Ok((
                    Carry {
                        index: carry.index,
                        ..Carry::default()
                    },
                    vec![],
                ));
            }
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
            let mut acts: Vec<Act> = next_store(&mut next)?.into_iter().collect();
            if s.unindexed && acts.is_empty() {
                next.index = Index::Stale;
                acts.push(index_act());
            }
            let (keys, window_secs) = reclaimable(cfg, s)?;
            if !keys.is_empty() {
                let sha: String =
                    ring::digest::digest(&ring::digest::SHA256, keys.join("\n").as_bytes())
                        .as_ref()
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect();
                acts.push(Act {
                    name: RECLAIM.into(),
                    key: format!("archive/reclaim/{sha}"),
                    input: serde_json::to_string(&Reclaim { keys, window_secs })
                        .map_err(|e| e.to_string())?,
                    deadline_ms: 300_000,
                    probe: false,
                });
            }
            Ok((next, acts))
        }
        Input::Outcome { effect, .. } if effect == RECLAIM => Ok((next, vec![])),
        Input::Outcome { effect, ok, body } if effect == STORE => {
            // A failed store names its rel first (`<rel>: why`), so it goes back to changed.
            let rel = if *ok {
                body.trim()
            } else {
                body.split(": ").next().unwrap_or_default()
            };
            match carry.rels.get(rel) {
                Some(Phase::Storing) => {}
                Some(p) => {
                    return Err(format!(
                        "{NAME}: {rel} is in state {}, not storing",
                        phase_name(*p)
                    ))
                }
                None if !*ok => {
                    let acts = next_store(&mut next)?.into_iter().collect();
                    return Ok((next, acts));
                }
                None => return Err(format!("{NAME}: {rel} has no store in flight")),
            }
            next.rels.insert(
                rel.to_string(),
                if *ok { Phase::Stored } else { Phase::Changed },
            );
            if *ok {
                next.index = Index::Stale;
            }
            if let Some(act) = next_store(&mut next)? {
                return Ok((next, vec![act]));
            }
            let in_flight = next.rels.values().any(|p| *p == Phase::Storing);
            if !in_flight && next.index == Index::Stale {
                return Ok((next, vec![index_act()]));
            }
            Ok((next, vec![]))
        }
        Input::Outcome { effect, ok, .. } if effect == INDEX => {
            if let Some((rel, _)) = carry.rels.iter().find(|(_, p)| **p == Phase::Storing) {
                return Err(format!(
                    "{NAME}: an index outcome while {rel} is storing is refused"
                ));
            }
            if *ok {
                next.index = Index::Current;
            }
            Ok((next, vec![]))
        }
        Input::Outcome { effect, .. } => Err(format!("{NAME}: no outcome of {effect} is expected")),
        Input::Lost(lost) => lost.as_failure(decide, cfg, carry, now_ms),
        Input::Ran(r) => Err(format!("{NAME}: no unit is expected, got {:?}", r.handle)),
    }
}

/// `archive.sh sweep`'s worker, in-process: the whole walk, a body's incremental hash,
/// scan and compression, and the index append. The compressor (`zstd`, else `gzip`) stays a
/// child, run through `runtime::ports::Proc`.
pub mod archive {
    use std::collections::BTreeMap;
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use runtime::ports::{Proc, ProcSpec};
    use serde::{Deserialize, Serialize};
    use serde_json::{Map, Value};
    use sha2::digest::generic_array::typenum::U64;
    use sha2::digest::generic_array::GenericArray;

    use super::{Reclaim, Row, Snapshot, Source, Store, WorktreeDir};

    thread_local! {
        static TOUCHED: std::cell::RefCell<Option<Vec<(Op, PathBuf)>>> = const { std::cell::RefCell::new(None) };
    }

    /// One filesystem question a pass asked.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Op {
        Stat,
        Read,
        List,
        Write,
    }

    fn touched(op: Op, path: &Path) {
        TOUCHED.with(|t| {
            if let Some(seen) = t.borrow_mut().as_mut() {
                seen.push((op, path.to_path_buf()));
            }
        });
    }

    /// Starts recording what this thread asks of the filesystem on the pass path.
    pub fn trace() {
        TOUCHED.with(|t| *t.borrow_mut() = Some(vec![]));
    }

    /// What was recorded since [`trace`], which it ends.
    pub fn traced() -> Vec<(Op, PathBuf)> {
        TOUCHED.with(|t| t.borrow_mut().take()).unwrap_or_default()
    }

    pub(super) fn stat(path: &Path) -> std::io::Result<std::fs::Metadata> {
        touched(Op::Stat, path);
        std::fs::metadata(path)
    }

    pub(super) fn is_dir(path: &Path) -> bool {
        stat(path).is_ok_and(|m| m.is_dir())
    }

    pub(super) fn is_file(path: &Path) -> bool {
        stat(path).is_ok_and(|m| m.is_file())
    }

    pub(super) fn read(path: &Path) -> std::io::Result<Vec<u8>> {
        touched(Op::Read, path);
        std::fs::read(path)
    }

    pub(super) fn list(dir: &Path) -> Option<std::iter::Flatten<std::fs::ReadDir>> {
        touched(Op::List, dir);
        std::fs::read_dir(dir).ok().map(Iterator::flatten)
    }

    thread_local! {
        static WRITTEN: std::cell::RefCell<BTreeMap<&'static str, u64>> = const { std::cell::RefCell::new(BTreeMap::new()) };
    }

    fn wrote(kind: &'static str, bytes: usize) {
        WRITTEN.with(|w| *w.borrow_mut().entry(kind).or_default() += bytes as u64);
    }

    /// The bytes this thread has written to the archive since it last asked, by what was written.
    pub fn take_written() -> BTreeMap<&'static str, u64> {
        WRITTEN.with(|w| std::mem::take(&mut *w.borrow_mut()))
    }

    /// The paths the sweep reads and writes, from `SPIRA_ARCHIVE` and `SPIRA_TOKEN_PROJECTS`.
    pub struct Paths {
        pub archive: PathBuf,
        pub projects: PathBuf,
        /// `~/.claude/projects`: missing before the box's first session, which is not a refusal.
        pub default_projects: PathBuf,
        /// `(label, <claude_config_dir>/projects)` per distinct directory a rune signs in from, labelled by the least of its labels; the label is the rune, or `<rune>/<account_key>` when it lists several.
        pub extra: Vec<(String, PathBuf)>,
        /// `$SPIRA_RUN/worktree`: its entries are the live worktrees.
        pub worktree_root: PathBuf,
    }

    pub const EXTRA_PREFIX: &str = "claude-config";

    impl Paths {
        /// The directory a rel is read from: an extra root when it carries that root's prefix.
        pub fn source(&self, rel: &str) -> Option<PathBuf> {
            let Some(rest) = rel
                .strip_prefix(EXTRA_PREFIX)
                .and_then(|r| r.strip_prefix('/'))
            else {
                return (rel != EXTRA_PREFIX).then(|| self.projects.join(rel));
            };
            self.extra.iter().find_map(|(label, root)| {
                rest.strip_prefix(label.as_str())
                    .and_then(|r| r.strip_prefix('/'))
                    .map(|under| root.join(under))
            })
        }

        pub fn index(&self) -> PathBuf {
            self.archive.join("index.jsonl")
        }
        /// The last row of each source, one file each: what a pass compares a transcript with.
        pub fn records(&self) -> PathBuf {
            self.archive.join("rows")
        }
        fn counts(&self) -> PathBuf {
            self.archive.join("index.counts.json")
        }
        /// Rows a store wrote and the index has not merged yet.
        pub fn pending(&self) -> PathBuf {
            self.archive.join("pending")
        }
    }

    /// The flock on `<archive>/.lock` `archive.sh sweep` also takes, waited for up to `wait`.
    pub struct Lock(std::fs::File);

    impl Lock {
        pub fn take(archive: &Path, wait: Duration) -> Result<Lock, String> {
            use std::os::fd::AsRawFd;
            std::fs::create_dir_all(archive)
                .map_err(|e| format!("cannot create {}: {e}", archive.display()))?;
            let f = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(archive.join(".lock"))
                .map_err(|e| format!("archive lock: {e}"))?;
            let start = std::time::Instant::now();
            loop {
                // SAFETY: flock on a descriptor this process owns; released when `f` drops.
                if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                    return Ok(Lock(f));
                }
                if start.elapsed() >= wait {
                    return Err(format!(
                        "another sweep has held the archive lock for {}s — not starting a second",
                        wait.as_secs()
                    ));
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }

    impl Drop for Lock {
        fn drop(&mut self) {
            use std::os::fd::AsRawFd;
            // SAFETY: as in `take`.
            unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
        }
    }

    pub(super) fn mtime_of(m: &std::fs::Metadata) -> u64 {
        m.modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs())
    }

    /// Every `*.jsonl` under `dir`, deepest included (`os.walk`, which does not descend a symlinked
    /// directory); `newest` takes the mtime of every file seen, jsonl or not.
    pub(super) fn walk(dir: &Path, out: &mut Vec<PathBuf>, newest: &mut u64) {
        let Some(rd) = list(dir) else { return };
        for e in rd {
            let p = e.path();
            match e.file_type() {
                Ok(t) if t.is_dir() => walk(&p, out, newest),
                Ok(_) => {
                    touched(Op::Stat, &p);
                    if let Ok(m) = e.metadata() {
                        *newest = (*newest).max(mtime_of(&m));
                    }
                    if p.extension().is_some_and(|x| x == "jsonl") {
                        out.push(p);
                    }
                }
                _ => {}
            }
        }
    }

    /// `slug(worktree root)-`: the name every directory of a worktree's sessions begins with.
    pub fn prefix(root: &Path) -> String {
        format!("{}-", ctx_meter::transcript::slug(&root.to_string_lossy()))
    }

    /// The slugs of the entries of the worktree root; `None` when it cannot be read, so a failed read never makes every worktree look retired.
    pub fn live_slugs(root: &Path) -> Option<Vec<String>> {
        let rd = list(root)?;
        Some(
            rd.map(|e| ctx_meter::transcript::slug(&root.join(e.file_name()).to_string_lossy()))
                .collect(),
        )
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

    /// The files of one root, sorted, and its top-level directories named like a worktree's with their newest mtime.
    fn scan_root(root: &Path, prefix: &str) -> (Vec<PathBuf>, Vec<(String, u64)>) {
        let mut files = vec![];
        let mut dirs = vec![];
        let Some(rd) = list(root) else {
            return (files, dirs);
        };
        for e in rd {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            match e.file_type() {
                Ok(t) if t.is_dir() => {
                    let mut newest = 0;
                    walk(&p, &mut files, &mut newest);
                    if !prefix.is_empty() && name.starts_with(prefix) {
                        dirs.push((name, newest));
                    }
                }
                Ok(_) if p.extension().is_some_and(|x| x == "jsonl") => files.push(p),
                _ => {}
            }
        }
        files.sort();
        (files, dirs)
    }

    /// The index as a reader sees it: the last row per `source` wins, the bridge id is inherited
    /// by session id, sorted by `(first_ts, source)`. Unparseable lines are skipped.
    pub fn load_index(path: &Path) -> Vec<Map<String, Value>> {
        settle(read_index(path).by_source.into_values().collect())
    }

    struct IndexFile {
        /// Non-blank lines, including ones that do not parse.
        lines: usize,
        torn: bool,
        by_source: BTreeMap<String, Map<String, Value>>,
    }

    fn read_index(path: &Path) -> IndexFile {
        let raw = read(path).unwrap_or_default();
        let text = String::from_utf8_lossy(&raw);
        let mut file = IndexFile {
            lines: 0,
            torn: !raw.is_empty() && !raw.ends_with(b"\n"),
            by_source: BTreeMap::new(),
        };
        for l in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            file.lines += 1;
            if let Some(row) = serde_json::from_str::<Value>(l)
                .ok()
                .and_then(|v| v.as_object().cloned())
            {
                if let Some(src) = row
                    .get("source")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                {
                    file.by_source.insert(src, row);
                }
            }
        }
        file
    }

    /// The index as the fast path reads it: per source, the bytes and mtime stored and whether the body exists.
    fn index_rows(p: &Paths) -> BTreeMap<String, Row> {
        load_index(&p.index())
            .into_iter()
            .filter_map(|r| {
                let rel = r.get("source")?.as_str()?.to_string();
                let body = r
                    .get("path")
                    .and_then(Value::as_str)
                    .map(|b| p.archive.join(b));
                Some((
                    rel,
                    Row {
                        bytes: r.get("bytes").and_then(Value::as_u64).unwrap_or(u64::MAX),
                        mtime: r.get("mtime").and_then(Value::as_u64).unwrap_or(u64::MAX),
                        body_exists: body.is_some_and(|b| is_file(&b)),
                    },
                ))
            })
            .collect()
    }

    pub(super) struct Record {
        pub bytes: u64,
        pub mtime: u64,
        pub body: Option<PathBuf>,
    }

    fn record_at(p: &Paths, path: &Path) -> Option<Record> {
        let row: Value = serde_json::from_slice(&read(path).ok()?).ok()?;
        let number = |k: &str| row.get(k).and_then(Value::as_u64).unwrap_or(u64::MAX);
        Some(Record {
            bytes: number("bytes"),
            mtime: number("mtime"),
            body: row
                .get("path")
                .and_then(Value::as_str)
                .map(|b| p.archive.join(b)),
        })
    }

    fn record_file(root: &Path, rel: &str) -> PathBuf {
        root.join(format!("{rel}.json"))
    }

    /// The row last stored for `rel`, merged into the index or not.
    pub(super) fn record(p: &Paths, rel: &str) -> Option<Record> {
        record_at(p, &record_file(&p.pending(), rel))
            .or_else(|| record_at(p, &record_file(&p.records(), rel)))
    }

    /// Gives each of `sources` that the index names its record, for an archive written before there were records.
    pub(super) fn record_all(p: &Paths, sources: &[Source]) -> Result<(), String> {
        let mut rows = read_index(&p.index()).by_source;
        for src in sources {
            let path = record_file(&p.records(), &src.rel);
            let Some(row) = rows.remove(&src.rel) else {
                continue;
            };
            if !is_file(&path) {
                write_atomic("record", &path, py_dumps(&Value::Object(row)).as_bytes())
                    .map_err(|e| format!("{}: {e}", path.display()))?;
            }
        }
        Ok(())
    }

    /// The whole walk: every transcript stat'd and the whole index read. A pass uses [`super::live::Sweeper`].
    pub fn observe(p: &Paths) -> Snapshot {
        let exists = is_dir(&p.projects) || p.extra.iter().any(|(_, root)| is_dir(root));
        let configured = p.projects != p.default_projects;
        let live = live_slugs(&p.worktree_root);
        let prefix = if live.is_some() {
            prefix(&p.worktree_root)
        } else {
            String::new()
        };
        let mut dirs = vec![];
        let mut sources: Vec<Source> = vec![];
        let roots = std::iter::once((None, &p.projects))
            .chain(p.extra.iter().map(|(label, root)| (Some(label), root)));
        for (label, root) in roots {
            let (found, named) = scan_root(root, &prefix);
            let key = |under: &str| {
                label.map_or_else(
                    || under.to_string(),
                    |l| format!("{EXTRA_PREFIX}/{l}/{under}"),
                )
            };
            sources.extend(found.iter().filter_map(|f| {
                let m = stat(f).ok().filter(|m| m.is_file())?;
                let under = f.strip_prefix(root).ok()?.to_string_lossy().into_owned();
                Some(Source {
                    rel: key(&under),
                    size: m.len(),
                    mtime: mtime_of(&m),
                })
            }));
            dirs.extend(named.into_iter().map(|(name, newest)| WorktreeDir {
                key: key(&name),
                name,
                newest,
            }));
        }
        let index = index_rows(p);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        Snapshot {
            sources,
            index,
            projects_dir_exists: exists,
            projects_dir_configured: configured,
            live: live.unwrap_or_default(),
            prefix,
            dirs,
            now,
            unindexed: false,
        }
    }

    /// Why a retired worktree's directory must stay, or `None` when it may go: checked on disk under the archive lock.
    fn keep_reason(
        p: &Paths,
        key: &str,
        live: &[String],
        indexed: bool,
        cutoff: u64,
    ) -> Option<String> {
        let dir = p.source(key)?;
        let name = dir.file_name()?.to_string_lossy().into_owned();
        let parent = dir.parent()?;
        if parent != p.projects && !p.extra.iter().any(|(_, root)| parent == root) {
            return Some("not a top-level directory of a transcript root".into());
        }
        if !retired(&name, &prefix(&p.worktree_root), live) {
            return Some("a live worktree's slug, or not a worktree's name".into());
        }
        match std::fs::symlink_metadata(&dir) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Some("not a directory".into()),
            Err(e) => return Some(format!("cannot stat: {e}")),
        }
        let mut files = vec![];
        let mut newest = 0;
        walk(&dir, &mut files, &mut newest);
        if newest >= cutoff {
            return Some("touched inside the token window".into());
        }
        for f in files {
            let rel = format!("{key}/{}", f.strip_prefix(&dir).ok()?.to_string_lossy());
            let Ok(m) = std::fs::metadata(&f) else {
                return Some(format!("{rel}: cannot stat"));
            };
            match record_at(p, &record_file(&p.records(), &rel)).filter(|_| indexed) {
                None => return Some(format!("{rel}: no index row")),
                Some(r) if r.bytes != m.len() || r.mtime != mtime_of(&m) => {
                    return Some(format!("{rel}: size or mtime differs from its index row"))
                }
                Some(r) if !r.body.as_deref().is_some_and(is_file) => {
                    return Some(format!("{rel}: archive body missing"))
                }
                Some(_) => {}
            }
        }
        None
    }

    /// The reclaim pass: under the archive lock, each named directory is checked again on disk and removed only if still retired, wholly archived and quiet. The outcome lists each as removed or kept with its reason.
    pub fn reclaim(p: &Paths, job: &Reclaim) -> Result<String, String> {
        let _lock = Lock::take(&p.archive, Duration::from_secs(50))?;
        let live = live_slugs(&p.worktree_root)
            .ok_or_else(|| format!("cannot read {}", p.worktree_root.display()))?;
        let indexed = is_file(&p.index());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let cutoff = now.saturating_sub(job.window_secs);
        let mut lines = vec![];
        for key in &job.keys {
            let verdict = match keep_reason(p, key, &live, indexed, cutoff) {
                Some(why) => format!("kept {key}: {why}"),
                None => match p.source(key).map(std::fs::remove_dir_all) {
                    Some(Ok(())) => format!("removed {key}"),
                    Some(Err(e)) => format!("kept {key}: remove failed: {e}"),
                    None => format!("kept {key}: outside every transcript root"),
                },
            };
            lines.push(verdict);
        }
        Ok(lines.join("\n"))
    }

    fn is_space(b: u8) -> bool {
        matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
    }

    /// Each value of `"key"\s*:\s*"<v>"` in `line` whose `v` holds no quote and is `min..=max`
    /// bytes long, in order (the worker's byte regexes).
    fn values<'a>(
        line: &'a [u8],
        key: &str,
        min: usize,
        max: usize,
    ) -> impl Iterator<Item = &'a [u8]> + 'a {
        let pat = format!("\"{key}\"").into_bytes();
        (0..line.len()).filter_map(move |i| {
            if !line[i..].starts_with(&pat) {
                return None;
            }
            let mut j = i + pat.len();
            while j < line.len() && is_space(line[j]) {
                j += 1;
            }
            if line.get(j) != Some(&b':') {
                return None;
            }
            j += 1;
            while j < line.len() && is_space(line[j]) {
                j += 1;
            }
            if line.get(j) != Some(&b'"') {
                return None;
            }
            let rest = &line[j + 1..];
            let end = rest.iter().position(|b| *b == b'"')?;
            (min..=max).contains(&end).then(|| &rest[..end])
        })
    }

    const SHA256_IV: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    fn compress_blocks(state: &mut [u32; 8], bytes: &[u8]) {
        let blocks: Vec<GenericArray<u8, U64>> = bytes
            .as_chunks::<64>()
            .0
            .iter()
            .map(|b| GenericArray::from(*b))
            .collect();
        sha2::compress256(state, &blocks);
    }

    /// SHA-256 whose state can be stored between passes: the state at the last 64-byte boundary
    /// and the bytes after it.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Sha {
        state: [u32; 8],
        tail: Vec<u8>,
        len: u64,
    }

    impl Default for Sha {
        fn default() -> Sha {
            Sha::new()
        }
    }

    impl Sha {
        pub fn new() -> Sha {
            Sha {
                state: SHA256_IV,
                tail: vec![],
                len: 0,
            }
        }

        pub fn update(&mut self, data: &[u8]) {
            self.len += data.len() as u64;
            let mut data = data;
            if !self.tail.is_empty() {
                let take = (64 - self.tail.len()).min(data.len());
                self.tail.extend_from_slice(&data[..take]);
                data = &data[take..];
                if self.tail.len() < 64 {
                    return;
                }
                compress_blocks(&mut self.state, &self.tail);
                self.tail.clear();
            }
            let whole = data.len() / 64 * 64;
            compress_blocks(&mut self.state, &data[..whole]);
            self.tail.extend_from_slice(&data[whole..]);
        }

        pub fn hex(&self) -> String {
            let mut state = self.state;
            let mut last = self.tail.clone();
            last.push(0x80);
            while last.len() % 64 != 56 {
                last.push(0);
            }
            last.extend_from_slice(&(self.len * 8).to_be_bytes());
            compress_blocks(&mut state, &last);
            state.iter().map(|w| format!("{w:08x}")).collect()
        }
    }

    /// What the lines of a transcript tell: stored with the cursor so a pass reads only new lines.
    #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    struct Lines {
        first: Option<Vec<u8>>,
        last: Option<Vec<u8>>,
        /// Lines carrying `"type": "assistant"`.
        turns: u64,
        bridge: String,
        sess: String,
        parent: String,
    }

    impl Lines {
        fn feed(&mut self, line: &[u8]) {
            if values(line, "type", 0, usize::MAX).any(|v| v == b"assistant") {
                self.turns += 1;
            }
            if let Some(t) = values(line, "timestamp", 10, 40).next() {
                if self.first.as_deref().is_none_or(|f| t < f) {
                    self.first = Some(t.to_vec());
                }
                if self.last.as_deref().is_none_or(|l| t > l) {
                    self.last = Some(t.to_vec());
                }
            }
            for (key, slot) in [
                ("bridgeSessionId", &mut self.bridge),
                ("sessionId", &mut self.sess),
                ("parentSessionId", &mut self.parent),
            ] {
                if slot.is_empty() {
                    if let Some(v) = values(line, key, 1, 120).next() {
                        *slot = String::from_utf8_lossy(v).into_owned();
                    }
                }
            }
        }
    }

    fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
        let y = if m <= 2 { y - 1 } else { y };
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }

    /// An ISO-8601 instant as epoch seconds (fractions dropped; no zone is UTC), or `None`.
    pub fn parse_ts(s: &str) -> Option<i64> {
        let s = s.trim();
        let num = |t: &str| -> Option<i64> {
            t.bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| t.parse().ok())
                .flatten()
        };
        let (date, time) = match s.get(10..11) {
            Some("T" | "t" | " ") => (&s[..10], &s[11..]),
            None if s.len() == 10 => (s, ""),
            _ => return None,
        };
        let (y, mo, d) = (
            num(date.get(0..4)?)?,
            num(date.get(5..7)?)?,
            num(date.get(8..10)?)?,
        );
        if date.as_bytes()[4] != b'-'
            || date.as_bytes()[7] != b'-'
            || !(1..=12).contains(&mo)
            || !(1..=31).contains(&d)
        {
            return None;
        }
        let (clock, offset) = match time.find(['Z', 'z', '+', '-']) {
            Some(i) => (&time[..i], &time[i..]),
            None => (time, ""),
        };
        let mut secs = 0i64;
        if !clock.is_empty() {
            let clock = clock.split('.').next()?;
            let parts: Vec<&str> = clock.split(':').collect();
            if !(2..=3).contains(&parts.len()) || parts.iter().any(|p| p.len() != 2) {
                return None;
            }
            let (hh, mm, ss) = (
                num(parts[0])?,
                num(parts[1])?,
                if parts.len() == 3 { num(parts[2])? } else { 0 },
            );
            if hh > 23 || mm > 59 || ss > 59 {
                return None;
            }
            secs = hh * 3600 + mm * 60 + ss;
        }
        let off = match offset {
            "" | "Z" | "z" => 0,
            o => {
                let sign = if o.starts_with('-') { -1 } else { 1 };
                let digits: String = o[1..].chars().filter(|c| *c != ':').collect();
                if digits.len() != 4 && digits.len() != 6 {
                    return None;
                }
                sign * (num(&digits[0..2])? * 3600 + num(&digits[2..4])? * 60)
            }
        };
        Some(days_from_civil(y, mo, d) * 86_400 + secs - off)
    }

    /// Epoch seconds as `YYYY-MM-DDTHH:MM:SSZ`.
    pub fn fmt_ts(t: i64) -> String {
        let (days, rem) = (t.div_euclid(86_400), t.rem_euclid(86_400));
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = yoe + era * 400 + i64::from(m <= 2);
        format!(
            "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
            rem / 3600,
            rem % 3600 / 60,
            rem % 60
        )
    }

    /// `json.dumps(row, sort_keys=True)`: Python's separators and `ensure_ascii`, so an index
    /// this writes is byte-equal to the one the script wrote for the same rows.
    pub fn py_dumps(v: &Value) -> String {
        py_json(v, ", ", ": ")
    }

    /// `json.dumps(v, sort_keys=True, separators=(item, key))` with `ensure_ascii`.
    pub fn py_json(v: &Value, item: &str, key: &str) -> String {
        match v {
            Value::Object(m) => format!(
                "{{{}}}",
                m.iter()
                    .map(|(k, v)| format!(
                        "{}{key}{}",
                        py_json(&Value::String(k.clone()), item, key),
                        py_json(v, item, key)
                    ))
                    .collect::<Vec<_>>()
                    .join(item)
            ),
            Value::Array(a) => format!(
                "[{}]",
                a.iter()
                    .map(|v| py_json(v, item, key))
                    .collect::<Vec<_>>()
                    .join(item)
            ),
            Value::String(s) => {
                let raw = serde_json::to_string(s).unwrap_or_default();
                let mut out = String::with_capacity(raw.len());
                for c in raw.chars() {
                    if c.is_ascii() {
                        out.push(c);
                    } else {
                        let mut buf = [0u16; 2];
                        for u in c.encode_utf16(&mut buf) {
                            out.push_str(&format!("\\u{u:04x}"));
                        }
                    }
                }
                out
            }
            other => other.to_string(),
        }
    }

    /// The bridge id inherited by session id, then sorted by `(first_ts, source)`.
    fn settle(mut rows: Vec<Map<String, Value>>) -> Vec<Map<String, Value>> {
        let s = |r: &Map<String, Value>, k: &str| {
            r.get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let bridge: BTreeMap<String, String> = rows
            .iter()
            .filter(|r| !s(r, "bridge_session_id").is_empty())
            .map(|r| (s(r, "session_id"), s(r, "bridge_session_id")))
            .collect();
        for r in rows.iter_mut() {
            if s(r, "bridge_session_id").is_empty() {
                let b = bridge.get(&s(r, "session_id")).cloned().unwrap_or_default();
                r.insert("bridge_session_id".into(), Value::String(b));
            }
        }
        rows.sort_by_key(|r| (s(r, "first_ts"), s(r, "source")));
        rows
    }

    /// One line per source, settled, rewritten whole and replaced only when the bytes differ.
    /// Returns whether it was replaced.
    pub fn write_index(path: &Path, rows: Vec<Map<String, Value>>) -> Result<bool, String> {
        let body: String = settle(rows)
            .into_iter()
            .map(|r| py_dumps(&Value::Object(r)) + "\n")
            .collect();
        if std::fs::read(path).ok().as_deref() == Some(body.as_bytes()) {
            return Ok(false);
        }
        let tmp = path.with_extension("jsonl.part");
        std::fs::write(&tmp, &body).map_err(|e| format!("{}: {e}", tmp.display()))?;
        wrote("index", body.len());
        std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(true)
    }

    /// One frame: `data` compressed with `zstd`, else `gzip`, and the extension of the one that ran.
    /// Concatenated frames decompress as one stream.
    fn compress(proc: &dyn Proc, data: &[u8]) -> Result<(&'static str, Vec<u8>), String> {
        let tries: [(&str, &'static str, &[&str]); 2] = [
            ("zstd", ".zst", &["-q", "-c", "-"]),
            ("gzip", ".gz", &["-n", "-q", "-c", "-"]),
        ];
        let mut why = vec![];
        for (prog, ext, args) in tries {
            // batch-job: compresses one frame; it runs as long as the frame is large
            match proc.run(&ProcSpec {
                prog: prog.into(),
                args: args.iter().map(|a| a.to_string()).collect(),
                stdin: data.to_vec(),
                deadline: Duration::from_secs(240),
            }) {
                Ok(o) if o.code == Some(0) => return Ok((ext, o.stdout)),
                Ok(o) => return Err(format!("{prog} failed (exit {:?})", o.code)),
                Err(e) => why.push(e),
            }
        }
        Err(format!(
            "neither zstd nor gzip ran — one of them stores the bodies: {}",
            why.join("; ")
        ))
    }

    /// The source is read in frames of this many bytes, each compressed on its own.
    #[cfg(not(test))]
    const FRAME: usize = 8 << 20;
    /// Small, so a unit test spans several frames without moving megabytes through debug code.
    #[cfg(test)]
    pub(crate) const FRAME: usize = 64 << 10;
    /// The bytes before the cursor offset whose hash says the source still begins as it did.
    const PREFIX: u64 = 4096;

    /// Where the last pass over a transcript stopped. Anything that does not match, or that
    /// cannot be read, makes the next pass a full copy.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct Cursor {
        src_ino: u64,
        offset: u64,
        prefix: String,
        sha: Sha,
        lines: Lines,
        /// The offset just past the last newline: the next pass re-reads the partial line after it.
        lines_offset: u64,
        body_ino: u64,
        body_len: u64,
        ext: String,
    }

    fn cursor_path(p: &Paths, rel: &str) -> PathBuf {
        p.archive.join("cursors").join(format!("{rel}.json"))
    }

    fn prefix_hash(f: &mut std::fs::File, offset: u64) -> std::io::Result<String> {
        let from = offset.saturating_sub(PREFIX);
        let mut buf = vec![0u8; (offset - from) as usize];
        f.seek(SeekFrom::Start(from))?;
        f.read_exact(&mut buf)?;
        Ok(ring::digest::digest(&ring::digest::SHA256, &buf)
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect())
    }

    /// The cursor if it still describes this source and this body.
    fn resumable(
        p: &Paths,
        rel: &str,
        f: &mut std::fs::File,
        st: &std::fs::Metadata,
        stem: &Path,
    ) -> Option<Cursor> {
        let c: Cursor = serde_json::from_slice(&read(&cursor_path(p, rel)).ok()?).ok()?;
        let body = stat(Path::new(&format!("{}{}", stem.display(), c.ext))).ok()?;
        let sound = c.src_ino == st.ino()
            && c.offset <= st.len()
            && c.lines_offset <= c.offset
            && c.sha.len == c.offset
            && body.ino() == c.body_ino
            && body.len() == c.body_len
            && matches!(c.ext.as_str(), ".zst" | ".gz");
        (sound && prefix_hash(f, c.offset).ok()? == c.prefix).then_some(c)
    }

    struct Grown {
        sha: String,
        lines: Lines,
        bytes: u64,
        ext: String,
        cursor: Cursor,
    }

    /// Reads the source from the cursor (else from 0) to `st.len()` once: hashes, scans and
    /// compresses those bytes. A full copy builds `<body>.part` and renames it; growth appends
    /// frames to the body. `None`: the compressor that ran is not the one that wrote the body.
    fn grow(
        proc: &dyn Proc,
        f: &mut std::fs::File,
        st: &std::fs::Metadata,
        stem: &Path,
        from: Option<&Cursor>,
    ) -> Result<Option<Grown>, String> {
        let io = |e: std::io::Error| e.to_string();
        let len = st.len();
        let start = from.map_or(0, |c| c.offset);
        let (mut sha, mut lines, mut lines_offset) = from.map_or_else(
            || (Sha::new(), Lines::default(), 0),
            |c| (c.sha.clone(), c.lines.clone(), c.lines_offset),
        );
        let mut line = vec![0u8; (start - lines_offset) as usize];
        f.seek(SeekFrom::Start(lines_offset)).map_err(io)?;
        f.read_exact(&mut line).map_err(io)?;
        let mut sink: Option<(std::fs::File, PathBuf, String)> = None;
        let mut pos = start;
        let mut buf = vec![];
        while pos < len || (pos == len && start == 0 && sink.is_none()) {
            buf.resize((len - pos).min(FRAME as u64) as usize, 0);
            f.read_exact(&mut buf)
                .map_err(|e| format!("transcript shrank while read: {e}"))?;
            let (ext, frame) = compress(proc, &buf)?;
            if sink.is_none() {
                let ext = ext.to_string();
                sink = Some(match from {
                    Some(c) if c.ext != ext => return Ok(None),
                    Some(_) => {
                        let body = PathBuf::from(format!("{}{ext}", stem.display()));
                        (
                            std::fs::OpenOptions::new()
                                .append(true)
                                .open(&body)
                                .map_err(io)?,
                            body,
                            ext,
                        )
                    }
                    None => {
                        let part = PathBuf::from(format!("{}{ext}.part", stem.display()));
                        (std::fs::File::create(&part).map_err(io)?, part, ext)
                    }
                });
            }
            sink.as_mut()
                .map(|(out, ..)| out.write_all(&frame))
                .transpose()
                .map_err(io)?;
            wrote(if from.is_some() { "body" } else { "part" }, frame.len());
            sha.update(&buf);
            let mut s = 0;
            while let Some(i) = buf[s..].iter().position(|b| *b == b'\n') {
                line.extend_from_slice(&buf[s..=s + i]);
                lines.feed(&line);
                line.clear();
                s += i + 1;
                lines_offset = pos + s as u64;
            }
            line.extend_from_slice(&buf[s..]);
            pos += buf.len() as u64;
        }
        let mut whole = lines.clone();
        if !line.is_empty() {
            whole.feed(&line);
        }
        let ext = match (&sink, from) {
            (Some((.., ext)), _) => ext.clone(),
            (None, Some(c)) => c.ext.clone(),
            (None, None) => return Err("nothing compressed".into()),
        };
        let body = PathBuf::from(format!("{}{ext}", stem.display()));
        if let Some((out, part, _)) = sink.take().filter(|_| from.is_none()) {
            out.sync_all().map_err(io)?;
            std::fs::rename(&part, &body).map_err(io)?;
            for other in [".zst", ".gz"].into_iter().filter(|o| *o != ext) {
                let _ = std::fs::remove_file(format!("{}{other}", stem.display()));
            }
        }
        let bm = stat(&body).map_err(io)?;
        let cursor = Cursor {
            src_ino: st.ino(),
            offset: pos,
            prefix: prefix_hash(f, pos).map_err(io)?,
            sha: sha.clone(),
            lines,
            lines_offset,
            body_ino: bm.ino(),
            body_len: bm.len(),
            ext: ext.clone(),
        };
        Ok(Some(Grown {
            sha: sha.hex(),
            lines: whole,
            bytes: pos,
            ext,
            cursor,
        }))
    }

    /// One transcript archived: its bytes since the last pass hashed, scanned and compressed onto
    /// `bodies/<rel>.zst|.gz`, its index row left in `pending/` for the index pass, then its
    /// cursor written. Returns the rel; a failure is `<rel>: why`.
    pub fn store(p: &Paths, proc: &dyn Proc, job: &Store, now: i64) -> Result<String, String> {
        let fail = |why: String| format!("{}: {why}", job.rel);
        if job.rel.split('/').any(|c| c == "..") || Path::new(&job.rel).is_absolute() {
            return Err(fail(format!("outside {}", p.projects.display())));
        }
        let src = p
            .source(&job.rel)
            .ok_or_else(|| fail("outside every transcript root".into()))?;
        stat(&src).map_err(|e| fail(format!("cannot read: {e}")))?;
        let _lock = Lock::take(&p.archive, Duration::from_secs(240)).map_err(fail)?;
        let stem = p.archive.join("bodies").join(&job.rel);
        let made = (|| -> Result<(Grown, i64), String> {
            std::fs::create_dir_all(stem.parent().unwrap_or(&p.archive))
                .map_err(|e| e.to_string())?;
            touched(Op::Read, &src);
            let mut f = std::fs::File::open(&src).map_err(|e| e.to_string())?;
            let st = f.metadata().map_err(|e| e.to_string())?;
            let cursor = resumable(p, &job.rel, &mut f, &st, &stem);
            let grown = grow(proc, &mut f, &st, &stem, cursor.as_ref())
                .inspect_err(|_| undo_growth(&stem, cursor.as_ref()))?;
            let grown = match grown {
                Some(g) => g,
                None => grow(proc, &mut f, &st, &stem, None)
                    .inspect_err(|_| undo_growth(&stem, None))?
                    .ok_or_else(|| "a full copy resumed".to_string())?,
            };
            Ok((grown, mtime_of(&st) as i64))
        })();
        let (g, mtime) = made.map_err(fail)?;
        let Lines {
            first,
            last,
            turns,
            bridge,
            sess,
            parent,
        } = g.lines;
        let sess = if sess.is_empty() { parent } else { sess };
        let text = |v: Option<Vec<u8>>| v.map(|v| String::from_utf8_lossy(&v).into_owned());
        let (f, l) = (
            text(first).as_deref().and_then(parse_ts),
            text(last).as_deref().and_then(parse_ts),
        );
        let kind = if f.is_some() && l.is_some() {
            "transcript"
        } else {
            "mtime"
        };
        let stem_name = Path::new(&job.rel)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut row = Map::new();
        row.insert(
            "session_id".into(),
            Value::String(if sess.is_empty() { stem_name } else { sess }),
        );
        row.insert("bridge_session_id".into(), Value::String(bridge));
        row.insert(
            "cwd_slug".into(),
            Value::String(job.rel.split('/').next().unwrap_or_default().to_string()),
        );
        row.insert("first_ts".into(), Value::String(fmt_ts(f.unwrap_or(mtime))));
        row.insert("last_ts".into(), Value::String(fmt_ts(l.unwrap_or(mtime))));
        row.insert("ts_source".into(), Value::String(kind.into()));
        row.insert("turns".into(), Value::from(turns));
        row.insert("bytes".into(), Value::from(g.bytes));
        row.insert("mtime".into(), Value::from(mtime));
        row.insert("sha256".into(), Value::String(g.sha));
        row.insert("source".into(), Value::String(job.rel.clone()));
        row.insert(
            "path".into(),
            Value::String(format!("bodies/{}{}", job.rel, g.ext)),
        );
        row.insert("archived_at".into(), Value::String(fmt_ts(now)));
        let pending = p.pending().join(format!("{}.json", job.rel));
        write_atomic(
            "pending",
            &pending,
            py_dumps(&Value::Object(row)).as_bytes(),
        )
        .map_err(|e| fail(e.to_string()))?;
        let cursor = serde_json::to_vec(&g.cursor).map_err(|e| fail(e.to_string()))?;
        if read(&cursor_path(p, &job.rel)).ok().as_deref() != Some(cursor.as_slice()) {
            write_atomic("cursor", &cursor_path(p, &job.rel), &cursor)
                .map_err(|e| fail(e.to_string()))?;
        }
        Ok(job.rel.clone())
    }

    /// A pass that failed after appending frames cuts the body back to what the cursor describes.
    fn undo_growth(stem: &Path, from: Option<&Cursor>) {
        match from {
            Some(c) => {
                let _ = std::fs::OpenOptions::new()
                    .write(true)
                    .open(format!("{}{}", stem.display(), c.ext))
                    .and_then(|f| f.set_len(c.body_len));
            }
            None => {
                for ext in [".zst", ".gz"] {
                    let _ = std::fs::remove_file(format!("{}{ext}.part", stem.display()));
                }
            }
        }
    }

    pub(super) fn write_atomic(
        kind: &'static str,
        path: &Path,
        bytes: &[u8],
    ) -> std::io::Result<()> {
        touched(Op::Write, path);
        std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
        let tmp = PathBuf::from(format!("{}.tmp", path.display()));
        std::fs::write(&tmp, bytes)?;
        wrote(kind, bytes.len());
        std::fs::rename(&tmp, path)
    }

    /// What the index holds, as of when it was `bytes` long.
    #[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
    struct Counts {
        bytes: u64,
        lines: usize,
        sources: usize,
    }

    /// The index pass: every pending row appended to the index (a torn last line is ended first)
    /// and moved to be its source's record. The index is read only when its length is not the one
    /// counted, and rewritten, one line per source, only when its lines exceed twice its distinct
    /// sources. Rows whose source vanished are kept.
    pub fn index(p: &Paths) -> Result<String, String> {
        let _lock = Lock::take(&p.archive, Duration::from_secs(50))?;
        let path = p.index();
        let at = |e: std::io::Error| format!("{}: {e}", path.display());
        let len = || stat(&path).map_or(0, |m| m.len());
        let held: Option<Counts> = read(&p.counts())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok());
        let (mut counts, whole) = match held.filter(|c| c.bytes == len()) {
            Some(c) => (c, None),
            None => {
                let file = read_index(&path);
                (
                    Counts {
                        bytes: 0,
                        lines: file.lines,
                        sources: file.by_source.len(),
                    },
                    Some(file),
                )
            }
        };
        let mut added = String::new();
        let mut arrived = std::collections::BTreeSet::new();
        let mut merged = vec![];
        let mut files = vec![];
        walk_pending(&p.pending(), &mut files);
        files.sort();
        for f in files {
            let Some(row) = read(&f)
                .ok()
                .and_then(|t| serde_json::from_slice::<Value>(&t).ok())
                .and_then(|v| v.as_object().cloned())
            else {
                continue;
            };
            let Some(rel) = row
                .get("source")
                .and_then(Value::as_str)
                .map(str::to_string)
            else {
                continue;
            };
            added.push_str(&(py_dumps(&Value::Object(row)) + "\n"));
            counts.lines += 1;
            let known = match &whole {
                Some(file) => file.by_source.contains_key(&rel),
                None => is_file(&record_file(&p.records(), &rel)),
            };
            if !known && arrived.insert(rel.clone()) {
                counts.sources += 1;
            }
            merged.push((f, rel));
        }
        if !merged.is_empty() {
            let mut out = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .map_err(at)?;
            let lead = if whole.as_ref().is_some_and(|f| f.torn) {
                "\n"
            } else {
                ""
            };
            touched(Op::Write, &path);
            out.write_all(format!("{lead}{added}").as_bytes())
                .map_err(at)?;
            wrote("index", lead.len() + added.len());
        }
        let mut rewritten = false;
        if counts.lines > 2 * counts.sources {
            let file = read_index(&path);
            counts = Counts {
                bytes: 0,
                lines: file.lines,
                sources: file.by_source.len(),
            };
            if file.lines > 2 * counts.sources {
                rewritten = write_index(&path, file.by_source.into_values().collect())?;
                counts.lines = counts.sources;
            }
        }
        counts.bytes = len();
        if counts.bytes > 0 && held != Some(counts) {
            let bytes = serde_json::to_vec(&counts).map_err(|e| e.to_string())?;
            write_atomic("counts", &p.counts(), &bytes)
                .map_err(|e| format!("{}: {e}", p.counts().display()))?;
        }
        let verdict = if rewritten {
            "index rewritten"
        } else if merged.is_empty() {
            "index untouched"
        } else {
            "index appended"
        };
        for (f, rel) in &merged {
            let record = record_file(&p.records(), rel);
            touched(Op::Write, &record);
            std::fs::create_dir_all(record.parent().unwrap_or(&p.archive))
                .and_then(|()| std::fs::rename(f, &record))
                .map_err(|e| format!("{}: {e}", record.display()))?;
            for dir in f.ancestors().skip(1).take_while(|d| *d != p.pending()) {
                if std::fs::remove_dir(dir).is_err() {
                    break;
                }
            }
        }
        Ok(format!(
            "{} row(s) merged, {} in the index, {verdict}",
            merged.len(),
            counts.sources
        ))
    }

    /// The pending rows; a directory left empty is removed, so the next walk does not visit it.
    fn walk_pending(dir: &Path, out: &mut Vec<PathBuf>) {
        let Some(rd) = list(dir) else { return };
        for e in rd {
            let p = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                walk_pending(&p, out);
                let _ = std::fs::remove_dir(&p);
            } else if p.extension().is_some_and(|x| x == "json") {
                out.push(p);
            }
        }
    }
}

/// The paths from the pinned config; `HOME` names the default projects dir the script exempts.
pub fn paths(
    get: &dyn Fn(&str) -> Result<String, String>,
    home: &std::path::Path,
    spec: &str,
) -> Result<archive::Paths, String> {
    let doc = spira_config::load(std::path::Path::new(spec))?;
    let mut roots: BTreeMap<std::path::PathBuf, String> = BTreeMap::new();
    for (label, root) in doc
        .persona
        .iter()
        .filter(|(rune, _)| !rune.is_empty() && !rune.contains('/'))
        .flat_map(|(rune, p)| {
            let dirs = p.claude_config_dirs();
            let many = dirs.len() > 1;
            dirs.into_iter().map(move |d| {
                let label = if many {
                    format!("{rune}/{}", spira_config::claude_usage::account_key(&d))
                } else {
                    rune.clone()
                };
                (label, d.join("projects"))
            })
        })
    {
        let first = roots.entry(root).or_insert_with(|| label.clone());
        if label < *first {
            *first = label;
        }
    }
    let extra = roots
        .into_iter()
        .map(|(root, label)| (label, root))
        .collect();
    Ok(archive::Paths {
        archive: get("SPIRA_ARCHIVE")?.into(),
        projects: get("SPIRA_TOKEN_PROJECTS")?.into(),
        default_projects: home.join(".claude").join("projects"),
        extra,
        worktree_root: std::path::Path::new(&get("SPIRA_RUN")?).join("worktree"),
    })
}

/// The runner of [`OBSERVE`]: this process's one [`live::Sweeper`], so its first call is the pass after a start.
pub fn observe(p: &archive::Paths) -> Result<String, String> {
    static SWEEPER: std::sync::LazyLock<std::sync::Mutex<live::Sweeper>> =
        std::sync::LazyLock::new(Default::default);
    let snapshot = SWEEPER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .observe(p)?;
    serde_json::to_string(&snapshot).map_err(|e| e.to_string())
}

/// The runner of [`RECLAIM`].
pub fn reclaim(p: &archive::Paths, input: &str) -> Result<String, String> {
    archive::reclaim(p, &serde_json::from_str(input).map_err(|e| e.to_string())?)
}

/// The runner of [`STORE`].
pub fn store(
    p: &archive::Paths,
    proc: &dyn runtime::ports::Proc,
    input: &str,
    metrics: Option<&str>,
) -> Result<String, String> {
    let job: Store = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let done = archive::store(p, proc, &job, now);
    push_written(metrics);
    done
}

/// The runner of [`INDEX`].
pub fn index(p: &archive::Paths, metrics: Option<&str>) -> Result<String, String> {
    let done = archive::index(p);
    push_written(metrics);
    done
}

/// Every byte this process has written to the archive, by what was written: a running total per label, because the store keeps one sample per series per interval.
pub const WRITTEN: &str = "spira_archive_bytes_written";

static WRITTEN_TOTALS: std::sync::Mutex<BTreeMap<&'static str, u64>> =
    std::sync::Mutex::new(BTreeMap::new());

/// [`store`] as its runner does it, pushing where `e` was composed to.
pub fn run_store(
    e: &crate::Effects,
    p: &archive::Paths,
    proc: &dyn runtime::ports::Proc,
    input: &str,
) -> Result<String, String> {
    store(p, proc, input, e.world.metrics_endpoint.as_deref())
}

/// [`index`] as its runner does it, pushing where `e` was composed to.
pub fn run_index(e: &crate::Effects, p: &archive::Paths) -> Result<String, String> {
    index(p, e.world.metrics_endpoint.as_deref())
}

pub fn declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{Declared, Delivery};
    vec![Declared {
        delivers: Delivery::Metric(WRITTEN),
        drive: |hosted, drive| {
            let dir = drive.settings.world.run_dir.join("composition-archive");
            let paths = archive::Paths {
                archive: dir.clone(),
                projects: dir.join("projects"),
                default_projects: dir.join("default"),
                extra: vec![],
                worktree_root: dir.join("worktree"),
            };
            std::fs::create_dir_all(paths.pending()).map_err(|e| e.to_string())?;
            std::fs::write(
                paths.pending().join("row.json"),
                r#"{"source":"composition"}"#,
            )
            .map_err(|e| e.to_string())?;
            run_index(&hosted.effects, &paths).map(|_| ())
        },
    }]
}

fn push_written(endpoint: Option<&str>) {
    let sink = spira_otel::metrics::MetricsSink::for_component(endpoint, "spira-runtime");
    for (kind, bytes) in archive::take_written() {
        let total = {
            let mut totals = WRITTEN_TOTALS.lock().unwrap_or_else(|e| e.into_inner());
            let t = totals.entry(kind).or_default();
            *t += bytes;
            *t
        };
        sink.push(
            &[spira_otel::metrics::Point::Count {
                name: WRITTEN,
                value: total,
            }],
            &[("kind", kind)],
        );
    }
}

/// The transcript directories and each one's subdirectories at build, and [`live::heard_log`] for a write anywhere else.
pub fn files(s: &crate::settings::Settings) -> Vec<std::path::PathBuf> {
    let get = |k: &str| {
        s.task_config
            .get(k)
            .cloned()
            .ok_or_else(|| format!("{k} is not in the settings"))
    };
    let Ok(spec) = spira_config::process::spec() else {
        return vec![];
    };
    let Ok(p) = paths(&get, &std::env::home_dir().unwrap_or_default(), &spec) else {
        return vec![];
    };
    files_of(&p)
}

fn files_of(p: &archive::Paths) -> Vec<std::path::PathBuf> {
    let mut files = vec![];
    for root in std::iter::once(&p.projects).chain(p.extra.iter().map(|(_, root)| root)) {
        let subdirs = std::fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect::<Vec<_>>();
        files.push(root.clone());
        files.extend(subdirs);
    }
    files.push(live::heard_log(p));
    files
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Map {
        name: "rels",
        drop: &[],
    },
    runtime::rows::Part::Field("queue"),
    runtime::rows::Part::Field("index"),
];

crate::tasks::b::hosted!(
    SweepArchive,
    catch_up = crate::tasks::b::kit::no_catch_up,
    extra = {
        fn persisted(carry: &Carry) -> Carry {
            Carry {
                more: false,
                ..carry.clone()
            }
        }
        fn due_after_outcome(
            _cfg: &Cfg,
            carry: &Carry,
            effect: &str,
            ok: bool,
            now_ms: u64,
        ) -> Option<u64> {
            (effect == INDEX && ok && carry.more).then_some(now_ms)
        }
    }
);

#[cfg(test)]
mod tests {
    use std::os::unix::fs::MetadataExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use runtime::ports::{Proc, ProcOutput, ProcSpec};
    use serde_json::{Map, Value};

    use super::archive::{index, load_index, store, write_index, Paths, Sha};
    use super::Store;
    use crate::tasks::c::sweep_archive as sa;

    /// A compressor that returns its input, from stdin or the path argument, and counts it; `zstd` can be made absent.
    struct Fake {
        input: AtomicU64,
        no_zstd: bool,
    }

    impl Fake {
        fn new(no_zstd: bool) -> Fake {
            Fake {
                input: AtomicU64::new(0),
                no_zstd,
            }
        }
        fn input(&self) -> u64 {
            self.input.load(Ordering::SeqCst)
        }
    }

    impl Proc for Fake {
        fn run(&self, spec: &ProcSpec) -> Result<ProcOutput, String> {
            if self.no_zstd && spec.prog == "zstd" {
                return Err("spawn zstd: not found".into());
            }
            let data = match spec
                .args
                .last()
                .map(std::path::Path::new)
                .filter(|p| p.is_file())
            {
                Some(path) => std::fs::read(path).unwrap(),
                None => spec.stdin.clone(),
            };
            self.input.fetch_add(data.len() as u64, Ordering::SeqCst);
            Ok(ProcOutput {
                code: Some(0),
                stdout: data,
                stderr: vec![],
            })
        }
    }

    fn world() -> (testkit::TempDir, Paths) {
        let dir = testkit::TempDir::new("sweep-archive");
        std::fs::create_dir_all(dir.path().join("projects/p")).unwrap();
        let paths = Paths {
            archive: dir.path().join("archive"),
            projects: dir.path().join("projects"),
            default_projects: dir.path().join("home"),
            extra: vec![],
            worktree_root: dir.path().join("run/worktree"),
        };
        (dir, paths)
    }

    fn lines(from: usize, n: usize, width: usize) -> Vec<u8> {
        (from..from + n).flat_map(|i| format!("{{\"type\":\"assistant\",\"timestamp\":\"2026-11-24T10:{:02}:{:02}Z\",\"sessionId\":\"s1\",\"bridgeSessionId\":\"b1\",\"pad\":\"{}\"}}\n", i / 60 % 60, i % 60, "x".repeat(width)).into_bytes()).collect()
    }

    const REL: &str = "p/a.jsonl";

    fn put(p: &Paths, rel: &str, bytes: &[u8]) {
        std::fs::write(p.projects.join(rel), bytes).unwrap();
    }

    fn put_at(p: &Paths, rel: &str, bytes: &[u8], mtime: u64) {
        put(p, rel, bytes);
        let t = std::time::UNIX_EPOCH + Duration::from_secs(mtime);
        std::fs::File::options()
            .write(true)
            .open(p.projects.join(rel))
            .unwrap()
            .set_modified(t)
            .unwrap();
    }

    fn run_store(p: &Paths, proc: &Fake, rel: &str) {
        store(
            p,
            proc,
            &Store {
                rel: rel.into(),
                size: 0,
                mtime: 0,
            },
            1_800_000_000,
        )
        .unwrap();
    }

    fn pending(p: &Paths, rel: &str) -> Map<String, Value> {
        let text = std::fs::read_to_string(p.pending().join(format!("{rel}.json"))).unwrap();
        let mut row = serde_json::from_str::<Value>(&text)
            .unwrap()
            .as_object()
            .unwrap()
            .clone();
        row.remove("archived_at");
        row
    }

    fn hex(bytes: &[u8]) -> String {
        ring::digest::digest(&ring::digest::SHA256, bytes)
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn body(p: &Paths, rel: &str, ext: &str) -> Vec<u8> {
        std::fs::read(p.archive.join("bodies").join(format!("{rel}{ext}"))).unwrap()
    }

    fn other_rows(p: &Paths, n: usize) {
        let rows = (0..n)
            .map(|i| {
                let v = serde_json::json!({"source": format!("o/{i:04}.jsonl"), "session_id": format!("o{i}"), "bridge_session_id": "", "first_ts": format!("2026-01-01T00:{:02}:{:02}Z", i / 60, i % 60), "bytes": 1, "mtime": 1, "path": "bodies/x"});
                v.as_object().unwrap().clone()
            })
            .collect();
        std::fs::create_dir_all(&p.archive).unwrap();
        write_index(&p.index(), rows).unwrap();
    }

    #[test_id(tx8d2g2)]
    #[test]
    fn a_pass_over_a_grown_transcript_compresses_and_writes_only_what_it_gained() {
        let (_d, p) = world();
        other_rows(&p, 1000);
        let proc = Fake::new(false);
        let mut data = lines(0, 1000, 900);
        assert!(data.len() > 900_000);
        put(&p, REL, &data);
        run_store(&p, &proc, REL);
        index(&p).unwrap();
        let (body1, index1) = (
            body(&p, REL, ".zst"),
            std::fs::metadata(p.index()).unwrap().len(),
        );
        let first = proc.input();
        data.extend(lines(1000, 1, 900));
        put(&p, REL, &data);
        run_store(&p, &proc, REL);
        let msg = index(&p).unwrap();
        let body2 = body(&p, REL, ".zst");
        let index2 = std::fs::metadata(p.index()).unwrap().len();
        assert_eq!(
            proc.input() - first,
            (data.len() - body1.len()) as u64,
            "only the appended bytes were compressed"
        );
        assert!(
            ((body2.len() - body1.len()) as u64) + (index2 - index1) < 8 * 1024,
            "{msg}"
        );
        assert_eq!(
            &body2[..body1.len()],
            &body1[..],
            "earlier body bytes are unchanged"
        );
        assert_eq!(load_index(&p.index()).len(), 1001);
    }

    /// One wake as the runtime runs it: observe, decide, each named store in turn, then the index.
    fn wake(p: &Paths, proc: &Fake, cfg: &crate::tasks::b::kit::Cfg) -> Vec<String> {
        use crate::tasks::b::kit::Input;
        let (mut carry, mut acts) = sa::decide(
            cfg,
            &sa::Carry::default(),
            &Input::Observed(sa::archive::observe(p)),
            0,
        )
        .unwrap();
        let mut stored = vec![];
        while let Some(act) = acts.pop() {
            let job: Store = serde_json::from_str(&act.input).unwrap();
            let rel = store(p, proc, &job, 1_800_000_000).unwrap();
            stored.push(rel.clone());
            let (c, a) = sa::decide(
                cfg,
                &carry,
                &Input::Outcome {
                    effect: sa::STORE.into(),
                    ok: true,
                    body: rel,
                },
                0,
            )
            .unwrap();
            carry = c;
            for act in a {
                if act.name == sa::INDEX {
                    index(p).unwrap();
                } else {
                    acts.push(act);
                }
            }
        }
        stored
    }

    fn inode(p: &Paths, rel: &str) -> u64 {
        std::fs::metadata(p.archive.join("bodies").join(format!("{rel}.zst")))
            .unwrap()
            .ino()
    }

    #[test_id(tcr9a4m)]
    #[test]
    fn a_wake_after_an_append_hands_the_compressor_only_the_append_and_keeps_the_body() {
        let cfg = crate::tasks::b::kit::testing::handler::<sa::SweepArchive>(&[(
            sa::CADENCE_KEY,
            "1200",
        )])
        .cfg;
        let (_d, p) = world();
        let proc = Fake::new(false);
        let mut data = lines(0, 600, 900);
        assert!(data.len() > 4 * sa::archive::FRAME);
        put(&p, REL, &data);
        assert_eq!(wake(&p, &proc, &cfg), vec![REL]);
        let (ino, len, first) = (inode(&p, REL), body(&p, REL, ".zst").len(), proc.input());
        let more = lines(600, 3, 900);
        data.extend(&more);
        put(&p, REL, &data);
        assert_eq!(wake(&p, &proc, &cfg), vec![REL]);
        let partial = data[..data.len() - more.len()]
            .rsplit(|b| *b == b'\n')
            .next()
            .unwrap()
            .len();
        assert!(
            proc.input() - first <= (more.len() + partial) as u64,
            "compressor was handed {} bytes",
            proc.input() - first
        );
        assert_eq!(inode(&p, REL), ino, "the body is the same file");
        assert_eq!(
            body(&p, REL, ".zst").len(),
            len + more.len(),
            "grew by the frames it appended"
        );
    }

    #[test_id(tc4n7xk)]
    #[test]
    fn a_wake_over_an_unchanged_transcript_writes_nothing_to_its_body() {
        let cfg = crate::tasks::b::kit::testing::handler::<sa::SweepArchive>(&[(
            sa::CADENCE_KEY,
            "1200",
        )])
        .cfg;
        let (_d, p) = world();
        let proc = Fake::new(false);
        put(&p, REL, &lines(0, 100, 900));
        wake(&p, &proc, &cfg);
        let (ino, body1, first) = (inode(&p, REL), body(&p, REL, ".zst"), proc.input());
        let cursor = std::fs::metadata(p.archive.join("cursors").join(format!("{REL}.json")))
            .unwrap()
            .ino();
        sa::archive::take_written();
        wake(&p, &proc, &cfg);
        assert_eq!(
            (inode(&p, REL), body(&p, REL, ".zst"), proc.input()),
            (ino, body1, first)
        );
        let w = sa::archive::take_written();
        assert_eq!(
            (w.get("body"), w.get("part"), w.get("cursor")),
            (None, None, None)
        );
        assert_eq!(
            std::fs::metadata(p.archive.join("cursors").join(format!("{REL}.json")))
                .unwrap()
                .ino(),
            cursor,
            "the cursor file is the one already there"
        );
    }

    #[test_id(tp3hn8d)]
    #[test]
    fn the_store_and_index_runners_push_the_running_total_per_kind() {
        let (_d, p) = world();
        let proc = Fake::new(false);
        let cap = spira_otel::metrics::fixture::Capture::start();
        let mut data = lines(0, 100, 900);
        put(&p, REL, &data);
        let job = serde_json::to_string(&Store {
            rel: REL.into(),
            size: 0,
            mtime: 0,
        })
        .unwrap();
        sa::store(&p, &proc, &job, Some(&cap.addr)).unwrap();
        sa::index(&p, Some(&cap.addr)).unwrap();
        let more = lines(100, 2, 900);
        data.extend(&more);
        put(&p, REL, &data);
        sa::store(&p, &proc, &job, Some(&cap.addr)).unwrap();
        let seen = cap.settled();
        let last = |kind: &str| {
            seen.iter()
                .filter(|s| s.name == sa::WRITTEN && s.label("kind") == Some(kind))
                .map(|s| s.value as u64)
                .max()
        };
        assert_eq!(
            (last("part"), last("body")),
            (
                Some(lines(0, 100, 900).len() as u64),
                Some(more.len() as u64)
            )
        );
        assert!(
            last("cursor").is_some() && last("pending").is_some() && last("index").is_some(),
            "{seen:?}"
        );
    }

    #[test_id(tw5bk2n)]
    #[test]
    fn a_pass_counts_the_bytes_it_writes_under_what_each_was() {
        let cfg = crate::tasks::b::kit::testing::handler::<sa::SweepArchive>(&[(
            sa::CADENCE_KEY,
            "1200",
        )])
        .cfg;
        let (_d, p) = world();
        let proc = Fake::new(false);
        let mut data = lines(0, 100, 900);
        put(&p, REL, &data);
        wake(&p, &proc, &cfg);
        let first = sa::archive::take_written();
        assert_eq!(
            first.get("part").copied(),
            Some(data.len() as u64),
            "a full copy is written through its part file"
        );
        assert_eq!(first.get("body"), None);
        let more = lines(100, 3, 900);
        data.extend(&more);
        put(&p, REL, &data);
        let index1 = std::fs::metadata(p.index()).unwrap().len();
        wake(&p, &proc, &cfg);
        let w = sa::archive::take_written();
        let index2 = std::fs::metadata(p.index()).unwrap().len();
        let cursor = std::fs::metadata(p.archive.join("cursors").join(format!("{REL}.json")))
            .unwrap()
            .len();
        assert_eq!(w.get("body").copied(), Some(more.len() as u64));
        assert_eq!(w.get("part"), None);
        assert_eq!(w.get("cursor").copied(), Some(cursor));
        assert_eq!(w.get("index").copied(), Some(index2 - index1));
        assert_eq!(
            w.get("pending").map(|n| n + 1),
            w.get("index").copied(),
            "the pending row, and its newline, is the line the index appended"
        );
    }

    #[test_id(trbqwkq)]
    #[test]
    fn a_grown_transcript_row_equals_a_fresh_full_stores_including_a_completed_partial_line() {
        let (_d, p) = world();
        let proc = Fake::new(false);
        let mut data = lines(0, 50, 100);
        let tail = lines(50, 3, 100);
        data.extend_from_slice(&tail[..40]);
        put(&p, REL, &data);
        run_store(&p, &proc, REL);
        data.extend_from_slice(&tail[40..]);
        data.extend(lines(53, 5, 100));
        put_at(&p, REL, &data, 1_795_000_000);
        run_store(&p, &proc, REL);
        let grown = pending(&p, REL);
        let (_f, fresh_p) = world();
        put_at(&fresh_p, REL, &data, 1_795_000_000);
        run_store(&fresh_p, &Fake::new(false), REL);
        assert_eq!(grown, pending(&fresh_p, REL));
        assert_eq!(grown["sha256"], Value::String(hex(&data)));
        assert_eq!(grown["turns"], Value::from(58));
    }

    #[test_id(t8tu0y8)]
    #[test]
    fn the_sha256_state_resumes_across_every_split_of_the_input() {
        let data: Vec<u8> = (0..1000u32).map(|i| (i * 7 % 251) as u8).collect();
        for cut in [0, 1, 63, 64, 65, 127, 500, 1000] {
            let mut s = Sha::new();
            s.update(&data[..cut]);
            s.update(&data[cut..]);
            assert_eq!(s.hex(), hex(&data), "cut at {cut}");
        }
    }

    fn assert_full_copy(change: impl FnOnce(&Paths, &mut Vec<u8>), no_zstd_second: bool) {
        let (_d, p) = world();
        let proc = Fake::new(false);
        let mut data = lines(0, 200, 200);
        put(&p, REL, &data);
        run_store(&p, &proc, REL);
        change(&p, &mut data);
        let proc2 = Fake::new(no_zstd_second);
        run_store(&p, &proc2, REL);
        let ext = if no_zstd_second { ".gz" } else { ".zst" };
        assert!(
            if no_zstd_second {
                proc2.input() >= data.len() as u64
            } else {
                proc2.input() == data.len() as u64
            },
            "the whole source was compressed again"
        );
        assert_eq!(body(&p, REL, ext), data);
        assert_eq!(pending(&p, REL)["sha256"], Value::String(hex(&data)));
    }

    fn cursor_edit(p: &Paths, edit: impl FnOnce(&mut Value)) {
        let path = p.archive.join("cursors").join(format!("{REL}.json"));
        let mut v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        edit(&mut v);
        std::fs::write(path, serde_json::to_vec(&v).unwrap()).unwrap();
    }

    #[test_id(trzcdci)]
    #[test]
    fn a_missing_cursor_is_copied_whole() {
        assert_full_copy(
            |p, d| {
                d.extend(lines(200, 20, 200));
                put(p, REL, d);
                std::fs::remove_file(p.archive.join("cursors").join(format!("{REL}.json")))
                    .unwrap();
            },
            false,
        );
    }

    #[test_id(tg75x8l)]
    #[test]
    fn an_unparseable_cursor_is_copied_whole() {
        assert_full_copy(
            |p, d| {
                d.extend(lines(200, 20, 200));
                put(p, REL, d);
                std::fs::write(
                    p.archive.join("cursors").join(format!("{REL}.json")),
                    b"{\"offset\": 12",
                )
                .unwrap();
            },
            false,
        );
    }

    #[test_id(tdyyib2)]
    #[test]
    fn a_cursor_for_another_inode_is_copied_whole() {
        assert_full_copy(
            |p, d| {
                d.extend(lines(200, 20, 200));
                put(p, REL, d);
                cursor_edit(p, |v| {
                    v["src_ino"] = Value::from(v["src_ino"].as_u64().unwrap() + 1)
                });
            },
            false,
        );
    }

    #[test_id(tdvpeue)]
    #[test]
    fn a_cursor_whose_hash_state_disagrees_with_its_offset_is_copied_whole() {
        assert_full_copy(
            |p, d| {
                d.extend(lines(200, 20, 200));
                put(p, REL, d);
                cursor_edit(p, |v| v["sha"]["len"] = Value::from(1));
            },
            false,
        );
    }

    #[test_id(tttaswt)]
    #[test]
    fn a_source_over_one_frame_grows_by_only_the_appended_bytes() {
        let (_d, p) = world();
        let proc = Fake::new(false);
        let mut data = lines(0, 100, 1_000);
        assert!(data.len() > crate::tasks::c::sweep_archive::archive::FRAME);
        put(&p, REL, &data);
        run_store(&p, &proc, REL);
        let first = proc.input();
        let before = body(&p, REL, ".zst");
        let tail = lines(100, 3, 1_000);
        data.extend_from_slice(&tail);
        put_at(&p, REL, &data, 1_795_000_000);
        run_store(&p, &proc, REL);
        assert_eq!(proc.input() - first, tail.len() as u64);
        let after = body(&p, REL, ".zst");
        assert_eq!(&after[..before.len()], &before[..]);
        let (_f, fresh) = world();
        put_at(&fresh, REL, &data, 1_795_000_000);
        run_store(&fresh, &Fake::new(false), REL);
        assert_eq!(pending(&p, REL), pending(&fresh, REL));
    }

    #[test_id(tdq7fme)]
    #[test]
    fn a_truncated_transcript_is_copied_whole() {
        assert_full_copy(
            |p, d| {
                d.truncate(d.len() / 2);
                put(p, REL, d);
            },
            false,
        );
    }

    #[test_id(tcmy48f)]
    #[test]
    fn a_longer_replacement_file_is_copied_whole() {
        assert_full_copy(
            |p, d| {
                d.extend(lines(200, 20, 200));
                let tmp = p.projects.join("p/new.tmp");
                std::fs::write(&tmp, &d).unwrap();
                std::fs::rename(&tmp, p.projects.join(REL)).unwrap();
            },
            false,
        );
    }

    #[test_id(te9smaf)]
    #[test]
    fn a_transcript_rewritten_longer_in_place_is_copied_whole() {
        assert_full_copy(
            |p, d| {
                let n = d.len();
                d[n - 50..n - 40].copy_from_slice(b"REWRITTEN!");
                d.extend(lines(200, 20, 200));
                let f = std::fs::OpenOptions::new()
                    .write(true)
                    .open(p.projects.join(REL))
                    .unwrap();
                std::os::unix::fs::FileExt::write_all_at(&f, d, 0).unwrap();
            },
            false,
        );
    }

    #[test_id(tlces31)]
    #[test]
    fn a_body_replaced_by_another_writer_is_copied_whole() {
        assert_full_copy(
            |p, d| {
                d.extend(lines(200, 20, 200));
                put(p, REL, d);
                let body = p.archive.join("bodies").join(format!("{REL}.zst"));
                let tmp = body.with_extension("other");
                std::fs::write(&tmp, b"someone else's bytes").unwrap();
                std::fs::rename(&tmp, &body).unwrap();
            },
            false,
        );
    }

    #[test_id(tgbufmh)]
    #[test]
    fn a_body_longer_than_its_cursor_is_copied_whole() {
        assert_full_copy(
            |p, d| {
                d.extend(lines(200, 20, 200));
                put(p, REL, d);
                let body = p.archive.join("bodies").join(format!("{REL}.zst"));
                let mut f = std::fs::OpenOptions::new().append(true).open(body).unwrap();
                std::io::Write::write_all(&mut f, b"torn append").unwrap();
            },
            false,
        );
    }

    #[test_id(tpnkhma)]
    #[test]
    fn the_other_compressor_makes_a_full_copy_and_removes_the_old_body() {
        assert_full_copy(
            |p, d| {
                d.extend(lines(200, 20, 200));
                put(p, REL, d);
            },
            true,
        );
        let (_d, p) = world();
        put(&p, REL, &lines(0, 5, 10));
        run_store(&p, &Fake::new(false), REL);
        put(&p, REL, &lines(0, 9, 10));
        run_store(&p, &Fake::new(true), REL);
        assert!(!p.archive.join("bodies").join(format!("{REL}.zst")).exists());
    }

    #[test_id(tc7z6fe)]
    #[test]
    fn compaction_keeps_one_sorted_line_per_source() {
        let (_d, p) = world();
        std::fs::create_dir_all(&p.archive).unwrap();
        let row = |src: &str, first: &str, turns: u64| {
            format!("{{\"source\": \"{src}\", \"session_id\": \"{src}\", \"first_ts\": \"{first}\", \"turns\": {turns}}}\n")
        };
        let mut text = String::new();
        for t in 0..3 {
            text += &row("b", "2026-02-01T00:00:00Z", t);
            text += &row("a", "2026-03-01T00:00:00Z", t);
        }
        text.push_str("{\"torn");
        std::fs::write(p.index(), text).unwrap();
        let msg = index(&p).unwrap();
        assert!(msg.contains("index rewritten"), "{msg}");
        let rows = load_index(&p.index());
        assert_eq!(
            rows.iter()
                .map(|r| r["source"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["b", "a"]
        );
        assert_eq!(rows[0]["turns"], Value::from(2));
        let on_disk = std::fs::read_to_string(p.index()).unwrap();
        assert_eq!(on_disk.lines().count(), 2);
        assert_eq!(
            index(&p).unwrap(),
            "0 row(s) merged, 2 in the index, index untouched"
        );
    }

    #[test_id(tb347h5)]
    #[test]
    fn an_index_whose_last_line_is_torn_is_ended_before_a_row_is_appended() {
        let (_d, p) = world();
        std::fs::create_dir_all(p.archive.join("pending")).unwrap();
        std::fs::write(p.index(), "{\"source\": \"x\", \"first_ts\": \"2026-01-01T00:00:00Z\"}\n{\"source\": \"y\", \"fir").unwrap();
        std::fs::write(
            p.pending().join("z.json"),
            "{\"source\": \"z\", \"first_ts\": \"2026-01-02T00:00:00Z\"}",
        )
        .unwrap();
        index(&p).unwrap();
        let rows = load_index(&p.index());
        assert_eq!(
            rows.iter()
                .map(|r| r["source"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["x", "z"]
        );
    }

    #[test_id(tkslv9v)]
    #[test]
    fn the_last_row_per_source_wins_and_the_bridge_id_is_inherited() {
        let (_d, p) = world();
        std::fs::create_dir_all(&p.archive).unwrap();
        std::fs::write(
            p.index(),
            concat!(
                "{\"source\": \"a\", \"session_id\": \"s\", \"bridge_session_id\": \"B\", \"first_ts\": \"2026-01-02T00:00:00Z\", \"turns\": 1}\n",
                "{\"source\": \"c\", \"session_id\": \"s\", \"bridge_session_id\": \"\", \"first_ts\": \"2026-01-01T00:00:00Z\", \"turns\": 1}\n",
                "{\"source\": \"a\", \"session_id\": \"s\", \"bridge_session_id\": \"B\", \"first_ts\": \"2026-01-02T00:00:00Z\", \"turns\": 2}\n",
            ),
        )
        .unwrap();
        let rows = load_index(&p.index());
        assert_eq!(
            rows.iter()
                .map(|r| (
                    r["source"].as_str().unwrap(),
                    r["turns"].as_u64().unwrap(),
                    r["bridge_session_id"].as_str().unwrap()
                ))
                .collect::<Vec<_>>(),
            [("c", 1, "B"), ("a", 2, "B")]
        );
    }

    /// A retired worktree's directory holding one archived transcript, and the live worktree `sp-live`.
    fn retired_dir(p: &Paths) -> (String, std::path::PathBuf) {
        let name = format!("{}sp-gone", super::archive::prefix(&p.worktree_root));
        std::fs::create_dir_all(p.projects.join(&name)).unwrap();
        std::fs::create_dir_all(p.worktree_root.join("sp-live")).unwrap();
        let rel = format!("{name}/a.jsonl");
        put_at(p, &rel, &lines(0, 3, 10), 1_000);
        run_store(p, &Fake::new(false), &rel);
        index(p).unwrap();
        (name.clone(), p.projects.join(name))
    }

    fn reclaim(p: &Paths, key: &str) -> String {
        super::archive::reclaim(
            p,
            &super::Reclaim {
                keys: vec![key.into()],
                window_secs: 3600,
            },
        )
        .unwrap()
    }

    #[test_id(ty2xpoo)]
    #[test]
    fn reclaim_removes_an_archived_dir() {
        let (_d, p) = world();
        let (name, dir) = retired_dir(&p);
        std::fs::create_dir_all(dir.join("tool-results")).unwrap();
        let old = std::fs::File::create(dir.join("tool-results/x.txt")).unwrap();
        old.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_000))
            .unwrap();
        let out = reclaim(&p, &name);
        assert_eq!(out, format!("removed {name}"));
        assert!(!dir.exists());
        assert_eq!(load_index(&p.index()).len(), 1, "the index row stays");
    }

    #[test_id(t3pszi6)]
    #[test]
    fn reclaim_keeps_a_dir_whose_file_grew_after_the_observe() {
        let (_d, p) = world();
        let (name, dir) = retired_dir(&p);
        put_at(&p, &format!("{name}/a.jsonl"), &lines(0, 4, 10), 1_000);
        let out = reclaim(&p, &name);
        assert_eq!(
            out,
            format!("kept {name}: {name}/a.jsonl: size or mtime differs from its index row")
        );
        assert!(dir.exists());
    }

    #[test_id(t2li9t9)]
    #[test]
    fn reclaim_keeps_a_dir_whose_worktree_was_recreated() {
        let (_d, p) = world();
        let (name, dir) = retired_dir(&p);
        std::fs::create_dir_all(p.worktree_root.join("sp-gone")).unwrap();
        let out = reclaim(&p, &name);
        assert_eq!(
            out,
            format!("kept {name}: a live worktree's slug, or not a worktree's name")
        );
        assert!(dir.exists());
    }

    #[test_id(t9pf6jd)]
    #[test]
    fn observe_keys_each_roots_worktree_dirs_and_decide_names_only_the_retired_archived_ones() {
        let (_d, mut p) = world();
        let (name, _) = retired_dir(&p);
        let extra = p.projects.parent().unwrap().join("acct/projects");
        let ename = format!("{}sp-gone2", sa::archive::prefix(&p.worktree_root));
        std::fs::create_dir_all(extra.join(&ename).join("tool-results")).unwrap();
        std::fs::write(extra.join(&ename).join("tool-results/x.txt"), "x").unwrap();
        std::fs::create_dir_all(extra.join("-home-ryan")).unwrap();
        p.extra = vec![("builder".into(), extra)];
        let snap = sa::archive::observe(&p);
        let ekey = format!("claude-config/builder/{ename}");
        let mut keys: Vec<&str> = snap.dirs.iter().map(|d| d.key.as_str()).collect();
        keys.sort();
        assert_eq!(keys, [name.as_str(), ekey.as_str()], "{:?}", snap.dirs);
        let newest = |k: &str| snap.dirs.iter().find(|d| d.key == k).unwrap().newest;
        assert_eq!(newest(&name), 1_000);
        assert!(
            newest(&ekey) > 1_000_000_000,
            "a non-jsonl file counts toward the newest mtime"
        );
        assert_eq!(
            snap.live,
            [format!("{}sp-live", sa::archive::prefix(&p.worktree_root))]
        );
        let cfg: crate::tasks::b::kit::Cfg = [(sa::WINDOW_KEY.to_string(), "5".to_string())].into();
        let snap = sa::Snapshot {
            now: snap.now + 6 * 3600,
            ..snap
        };
        let (_, acts) = sa::decide(
            &cfg,
            &sa::Carry::default(),
            &crate::tasks::b::kit::Input::Observed(snap),
            0,
        )
        .unwrap();
        let reclaim: sa::Reclaim =
            serde_json::from_str(&acts.iter().find(|a| a.name == sa::RECLAIM).unwrap().input)
                .unwrap();
        assert_eq!(
            reclaim.keys,
            [name, ekey],
            "-home-ryan-shaped dirs are never named"
        );
    }

    #[test_id(t7tg8jw)]
    #[test]
    fn reclaim_keeps_a_dir_touched_in_the_window_or_missing_a_row_and_reads_the_extra_root_key() {
        let (_d, mut p) = world();
        let (name, dir) = retired_dir(&p);
        let out = sa::archive::reclaim(
            &p,
            &sa::Reclaim {
                keys: vec![name.clone()],
                window_secs: 4_000_000_000,
            },
        )
        .unwrap();
        assert_eq!(out, format!("kept {name}: touched inside the token window"));
        std::fs::remove_file(p.index()).unwrap();
        assert_eq!(
            reclaim(&p, &name),
            format!("kept {name}: {name}/a.jsonl: no index row")
        );
        assert!(dir.exists());
        let extra = p.projects.parent().unwrap().join("acct/projects");
        let ename = format!("{}sp-gone2", sa::archive::prefix(&p.worktree_root));
        std::fs::create_dir_all(extra.join(&ename)).unwrap();
        p.extra = vec![("builder".into(), extra.clone())];
        let ekey = format!("claude-config/builder/{ename}");
        assert_eq!(reclaim(&p, &ekey), format!("removed {ekey}"));
        assert!(!extra.join(&ename).exists());
        assert!(
            reclaim(&p, "claude-config/builder/x/y").starts_with("kept"),
            "not a top-level directory"
        );
    }

    #[test_id(tiivuim)]
    #[test]
    fn the_task_declares_the_log_its_own_watch_writes() {
        let (_d, p) = world();
        assert!(sa::files_of(&p).contains(&sa::live::heard_log(&p)));
    }

    const SHARED: &str = "-w-x/11111111-2222-3333-4444-555555555555.jsonl";

    /// Three personas listing one config directory (one of them also a second): `(spec paths, shared dir)`.
    fn shared_world() -> (testkit::TempDir, Paths, std::path::PathBuf) {
        let dir = testkit::TempDir::new("sweep-archive-shared");
        let (a, b) = (dir.path().join("acc/a"), dir.path().join("acc/b"));
        std::fs::create_dir_all(a.join("projects/-w-x")).unwrap();
        std::fs::write(a.join("projects").join(SHARED), lines(0, 3, 10)).unwrap();
        let spec = dir.path().join("spec.toml");
        let list = format!("[\"{}\", \"{}\"]", a.display(), b.display());
        std::fs::write(&spec, format!("[persona.beta]\nmodel = \"m\"\nclaude_config_dir = \"{0}\"\n[persona.alpha]\nmodel = \"m\"\nclaude_config_dir = \"{0}\"\n[persona.gamma]\nmodel = \"m\"\nclaude_config_dir = {list}\n", a.display())).unwrap();
        let get =
            |k: &str| -> Result<String, String> { Ok(dir.path().join(k).display().to_string()) };
        let paths = sa::paths(&get, dir.path(), &spec.display().to_string()).unwrap();
        (dir, paths, a)
    }

    fn shared_rel() -> String {
        format!("claude-config/alpha/{SHARED}")
    }

    #[test_id(tyaqutb)]
    #[test]
    fn a_config_dir_listed_by_several_personas_is_one_root_under_its_first_label() {
        let (_d, p, a) = shared_world();
        let snap = sa::archive::observe(&p);
        let rels: Vec<&str> = snap.sources.iter().map(|s| s.rel.as_str()).collect();
        assert_eq!(rels, [shared_rel().as_str()]);
        assert_eq!(
            sa::files_of(&p)
                .iter()
                .filter(|f| **f == a.join("projects"))
                .count(),
            1
        );
    }

    #[test_id(tabd0vt)]
    #[test]
    fn a_transcript_in_a_shared_config_dir_grows_by_one_store_one_body_and_one_cursor() {
        let (_d, p, a) = shared_world();
        let proc = Fake::new(false);
        let file = a.join("projects").join(SHARED);
        let cfg = crate::tasks::b::kit::testing::handler::<sa::SweepArchive>(&[(
            sa::CADENCE_KEY,
            "1200",
        )])
        .cfg;
        let pass = |p: &Paths| -> usize {
            let (c, _) = sa::decide(
                &cfg,
                &sa::Carry::default(),
                &crate::tasks::b::kit::Input::Observed(sa::archive::observe(p)),
                1_200_000,
            )
            .unwrap();
            let queued = c.queue.len() + c.rels.len();
            for src in sa::archive::observe(p).sources {
                run_store(p, &proc, &src.rel);
            }
            index(p).unwrap();
            queued
        };
        assert_eq!(pass(&p), 1);
        let mut more = std::fs::read(&file).unwrap();
        more.extend(lines(3, 2, 10));
        std::fs::write(&file, more).unwrap();
        assert_eq!(pass(&p), 1);
        let count = |sub: &str| walk_count(&p.archive.join(sub));
        assert_eq!((count("bodies"), count("cursors")), (1, 1));
    }

    fn walk_count(dir: &std::path::Path) -> usize {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| {
                if e.path().is_dir() {
                    walk_count(&e.path())
                } else {
                    1
                }
            })
            .sum()
    }

    #[test_id(t3g2lq1)]
    #[test]
    fn an_archive_holding_every_old_label_stores_nothing_and_keeps_every_body() {
        let (_d, p, a) = shared_world();
        let old = Paths {
            extra: [
                "alpha".to_string(),
                "beta".to_string(),
                format!("gamma/{}", spira_config::claude_usage::account_key(&a)),
            ]
            .map(|l| (l, a.join("projects")))
            .to_vec(),
            ..shared_world_paths(&p)
        };
        let proc = Fake::new(false);
        for src in sa::archive::observe(&old).sources {
            run_store(&old, &proc, &src.rel);
        }
        index(&old).unwrap();
        let before = walk_count(&p.archive.join("bodies"));
        assert_eq!(before, 3);
        let cfg = crate::tasks::b::kit::testing::handler::<sa::SweepArchive>(&[(
            sa::CADENCE_KEY,
            "1200",
        )])
        .cfg;
        let snap = sa::archive::observe(&p);
        let (c, acts) = sa::decide(
            &cfg,
            &sa::Carry::default(),
            &crate::tasks::b::kit::Input::Observed(snap),
            1_200_000,
        )
        .unwrap();
        assert!(
            c.queue.is_empty() && c.rels.is_empty() && acts.is_empty(),
            "{c:?}"
        );
        assert_eq!(walk_count(&p.archive.join("bodies")), before);
    }

    fn shared_world_paths(p: &Paths) -> Paths {
        Paths {
            archive: p.archive.clone(),
            projects: p.projects.clone(),
            default_projects: p.default_projects.clone(),
            extra: vec![],
            worktree_root: p.worktree_root.clone(),
        }
    }
}
