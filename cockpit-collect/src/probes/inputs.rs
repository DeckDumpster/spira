//! What each probe reads, as a key cheap to take: stats, directory listings, ref metadata and
//! counters of what was heard (the store's changes, units moved, dwarf traces and leases written,
//! ceilings taken), never a file's content. While a probe's key is unmoved and no time its answer
//! names has arrived, that answer stands ([`crate::tiers::observe_gated`]) and its thread is not
//! woken.

use super::Kv;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub digest: u64,
}

/// The file under the run directory the scheduler writes when it takes a config value it had
/// been holding the old one of.
pub const REPINNED_FILE: &str = "scheduler-repinned";

/// A kv entry holding the epoch second at which its answer changes with nothing moving; the
/// tiers read it and never publish it.
pub const DUE: &str = "_DUE";

static UNITS_MOVED: AtomicU64 = AtomicU64::new(0);

/// A unit started, stopped or ended.
pub fn units_moved() {
    UNITS_MOVED.fetch_add(1, Ordering::SeqCst);
}

/// The unit moves counted so far.
pub fn units_count() -> u64 {
    UNITS_MOVED.load(Ordering::SeqCst)
}

/// Tells the probes that read unit states that the effect `name` moved a unit.
pub fn unit_effect(name: &str) {
    use runtime::units::{
        UNIT_RESTART, UNIT_RUN_SCOPE, UNIT_START, UNIT_START_INSTALLED, UNIT_STOP,
    };
    if ![
        UNIT_START,
        UNIT_START_INSTALLED,
        UNIT_STOP,
        UNIT_RESTART,
        UNIT_RUN_SCOPE,
    ]
    .contains(&name)
    {
        return;
    }
    units_moved();
}

/// A stamp of the run directory's dwarf leases (`dwarf-*.lease`) and, with `traces`, traces
/// (`<id>.log`, `sweep-*.log`): moves when one is added, removed or written.
pub fn dwarf_writes(run: &Path, traces: bool) -> u64 {
    let prefix = spira_config::process::cfg("SPIRA_ID_PREFIX").unwrap_or_default();
    stamp_dwarf_files(run, prefix.trim(), traces)
}

fn stamp_dwarf_files(run: &Path, prefix: &str, traces: bool) -> u64 {
    let mut h = DefaultHasher::new();
    let mut files: Vec<_> = std::fs::read_dir(run)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| is_dwarf_file(n, prefix, traces))
        })
        .collect();
    files.sort_by_key(|e| e.file_name());
    for e in files {
        let m = e.metadata().ok();
        (
            e.file_name(),
            m.map(|m| (m.ino(), m.len(), m.mtime(), m.mtime_nsec())),
        )
            .hash(&mut h);
    }
    h.finish()
}

fn is_dwarf_file(name: &str, prefix: &str, traces: bool) -> bool {
    if name.starts_with("dwarf-") && name.ends_with(".lease") {
        return true;
    }
    let Some(stem) = name.strip_suffix(".log").filter(|_| traces) else {
        return false;
    };
    stem.starts_with("sweep-")
        || stem
            .strip_prefix(prefix)
            .and_then(|s| s.strip_prefix('-'))
            .is_some_and(|id| {
                !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '.')
            })
}

/// The inputs of one probe, folded into its [`Key`]; or, when recording, the paths they are.
pub struct Inputs(DefaultHasher, Option<Vec<PathBuf>>);

impl Inputs {
    /// Inputs that keep the path of each file and directory they are given, for what wakes a reader.
    pub fn recording() -> Inputs {
        Inputs(DefaultHasher::new(), Some(vec![]))
    }

    /// The paths a recording kept, each once.
    pub fn into_paths(self) -> Vec<PathBuf> {
        let mut all = self.1.unwrap_or_default();
        all.sort();
        all.dedup();
        all
    }

    fn note(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        if let Some(seen) = self.1.as_mut() {
            seen.extend(paths);
        }
    }

    /// Empty inputs; `None` while no watch keeps the store views current, when nothing says
    /// the store is unmoved and nothing is held.
    pub fn watched() -> Option<Inputs> {
        store_view::shared().filter(|v| v.watching())?;
        Some(Inputs(DefaultHasher::new(), None))
    }

    /// Empty inputs for a reader that holds its own answer under the key, watched or not.
    pub fn bare() -> Inputs {
        Inputs(DefaultHasher::new(), None)
    }

    /// For a probe that reads the store: its change count.
    pub fn store(&mut self) {
        store_view::shared().map(|v| v.changes()).hash(&mut self.0);
    }

    /// For a probe that reads unit states: every unit start and end, and every dwarf's lease
    /// write, so far. Others leave it out, or the scheduler's own periodic units would have every probe read again.
    pub fn units(&mut self) {
        UNITS_MOVED.load(Ordering::SeqCst).hash(&mut self.0);
    }

    /// For a probe that shows a live dwarf: what its trace and lease files hold, by name, length
    /// and mtime. A trace is appended through a file held open, so no close-write says so.
    pub fn dwarf_writes(&mut self, run: &Path, traces: bool) {
        self.derived(|| dwarf_writes(run, traces));
    }

    /// For a probe that shows a configured value or the scheduler's reading of one: the config
    /// file's layers, as pinned.
    pub fn config(&mut self) {
        let Ok(cfg) = super::Cfg::pinned() else {
            return;
        };
        for layer in cfg.spec.split(':') {
            self.file(Path::new(layer));
        }
    }

    /// The config layers' stamp: moves when a layer is written, and only then.
    pub fn config_digest() -> Option<u64> {
        super::Cfg::pinned().ok()?;
        let mut i = Inputs::bare();
        i.config();
        Some(i.0.finish())
    }

    pub fn value(&mut self, v: impl Hash) {
        v.hash(&mut self.0);
    }

    /// A value worth its cost only to a key: a recording keeps no hash, so never computes it.
    pub fn derived<T: Hash>(&mut self, v: impl FnOnce() -> T) {
        if self.1.is_none() {
            v().hash(&mut self.0);
        }
    }

    /// A file or directory by its inode, length and mtime; absent is a value of its own.
    pub fn file(&mut self, path: &Path) {
        self.note([path.to_path_buf()]);
        path.hash(&mut self.0);
        std::fs::metadata(path)
            .ok()
            .map(|m| (m.ino(), m.len(), m.mtime(), m.mtime_nsec()))
            .hash(&mut self.0);
    }

    /// [`Inputs::file`] of `dir` and of every entry to `depth` levels under it.
    pub fn tree(&mut self, dir: &Path, depth: u32) {
        self.file(dir);
        if depth == 0 {
            return;
        }
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect();
        entries.sort();
        for e in entries {
            if e.is_dir() {
                self.tree(&e, depth - 1);
            } else if self.1.is_none() {
                self.file(&e);
            }
        }
    }

    /// A key only: a reader is woken by the `ref/` topics, so a recording keeps no ref path.
    pub fn refs(&mut self, repo: &Path) {
        self.derived(|| spira_config::git_refs::refs_digest(repo));
    }

    /// The repository map and the home repository's refs.
    pub fn home_refs(&mut self) {
        let Ok(cfg) = super::Cfg::pinned() else {
            return;
        };
        self.file(Path::new(&cfg.repo_map));
        for (_, root, _) in repos(Path::new(&cfg.repo_map))
            .into_iter()
            .filter(|(name, ..)| *name == cfg.home_repo)
        {
            self.refs(&root);
        }
    }

    pub fn key(self) -> Key {
        Key {
            digest: self.0.finish(),
        }
    }
}

/// `(name, root, land)` of every registered repository, loaded again only when the map file moved.
fn repos(map: &Path) -> Vec<(String, PathBuf, String)> {
    type Loaded = (u64, Vec<(String, PathBuf, String)>);
    static HELD: OnceLock<Mutex<Option<Loaded>>> = OnceLock::new();
    let mut at = DefaultHasher::new();
    map.hash(&mut at);
    std::fs::metadata(map)
        .ok()
        .map(|m| (m.ino(), m.len(), m.mtime(), m.mtime_nsec()))
        .hash(&mut at);
    let at = at.finish();
    let mut held = HELD
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    if let Some((_, repos)) = held.as_ref().filter(|(was, _)| *was == at) {
        return repos.clone();
    }
    let reg = crate::io::repo_registry();
    let found: Vec<_> = reg
        .all()
        .into_iter()
        .filter_map(|r| {
            reg.root(&r)
                .map(|root| (r.clone(), PathBuf::from(root), reg.land(&r)))
        })
        .collect();
    *held = Some((at, found.clone()));
    found
}

/// The inputs of the library probe `name`, or `None` for one that is never held.
pub fn key_of(name: &str) -> Option<Key> {
    let mut i = Inputs::watched()?;
    gather(name, &mut i)?;
    Some(i.key())
}

/// Every file and directory the library probes `names` key on: what changes
/// them is what can change an answer. A probe that is never held names none.
pub fn watched_paths(names: &[&str]) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = names
        .iter()
        .flat_map(|name| {
            let mut i = Inputs::recording();
            gather(name, &mut i)
                .map(|()| i.into_paths())
                .unwrap_or_default()
        })
        .collect();
    all.sort();
    all.dedup();
    all
}

fn gather(name: &str, i: &mut Inputs) -> Option<()> {
    let cfg = super::Cfg::pinned().ok()?;
    let run = crate::io::try_run_dir().ok()?;
    let map = PathBuf::from(&cfg.repo_map);
    let all_refs = |i: &mut Inputs| {
        i.file(&map);
        for (_, root, _) in repos(&map) {
            i.refs(&root);
        }
    };
    i.value(name);
    if !matches!(name, "ratelim" | "strands" | "hel") {
        i.store();
    }
    if matches!(name, "now" | "inflight" | "slots") {
        i.units();
        i.dwarf_writes(&run, false);
    }
    if matches!(name, "now" | "slots") {
        i.config();
        i.file(&run.join(REPINNED_FILE));
        i.file(&run.join("world.halted"));
        i.file(&run.join("world.draining"));
    }
    match name {
        "now" => {
            i.dwarf_writes(&run, true);
            i.file(&super::capacity_pause_file(&run));
        }
        "inflight" => {
            i.file(&run.join("world.halted"));
            i.file(&run.join("world.draining"));
            i.file(&run.join(super::LIVE_DWARVES));
        }
        "slots" => i.file(&super::capacity_pause_file(&run)),
        "ratelim" => {
            ratelim_inputs(i, &run);
        }
        "strands" => i.file(&run.join("strands.json")),
        "repo_labels" => i.file(&map),
        "goodput" | "well" | "dup_refs" | "czar_triggers" | "core_detail" => {}
        "unsent" => {
            all_refs(i);
            i.tree(&run.join("gate-worker"), 3);
        }
        "hel" => i.file(&run.join("reap.log")),
        _ => return None,
    }
    // `now` and `slots` also show what the scheduler says of itself (armed timers, bounds), which
    // no key watches: asking it is the read an idle pass must not make.
    Some(())
}

/// The earliest time after `after` at which the answer `kv` of `name` says it changes with
/// nothing moving: its [`DUE`] entries and, for the account readings, each window's reset.
pub fn named_time(name: &str, kv: &Kv, after: i64) -> Option<i64> {
    kv.iter()
        .filter(|(k, _)| {
            k == DUE || (name == "ratelim" && k.starts_with("SP_RATELIM") && k.ends_with("_MIN"))
        })
        .filter_map(|(_, v)| v.parse::<i64>().ok())
        .filter(|t| *t > after)
        .min()
}

/// What the account readings depend on: the config naming the accounts and their reading files.
fn ratelim_inputs(i: &mut Inputs, run: &Path) {
    i.config();
    i.tree(&run.join("account-reading.d"), 1);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kv(pairs: &[(&str, &str)]) -> Kv {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test_id(tubk937)]
    #[test]
    fn a_rate_limit_window_names_its_earliest_reset_still_to_come() {
        let named = |pairs: &[(&str, &str)]| named_time("ratelim", &kv(pairs), 100);
        assert_eq!(named(&[("SP_RATELIM_7D_MIN", "150")]), Some(150));
        assert_eq!(
            named(&[("SP_RATELIM1_7D_MIN", "150"), ("SP_RATELIM0_5H_MIN", "130")]),
            Some(130)
        );
        assert_eq!(named(&[("SP_RATELIM_7D_MIN", "90")]), None);
        assert_eq!(named_time("well", &kv(&[("SP_OPEN", "?")]), 100), None);
    }

    #[test_id(tlyccbk)]
    #[test]
    fn a_trace_append_or_a_lease_write_moves_the_dwarf_stamp_and_a_log_that_is_neither_does_not() {
        for (name, traces, moves) in [
            ("sp-a1.log", true, true),
            ("sp-a1.log", false, false),
            ("sweep-x.log", true, true),
            ("dwarf-builder-sp-a1.lease", false, true),
            ("reap.log", true, false),
            ("sp-.log", true, false),
        ] {
            let dir = testkit::TempDir::new("inputs-dwarf-writes");
            let stamp = || stamp_dwarf_files(dir.path(), "sp", traces);
            let before = stamp();
            std::fs::write(dir.path().join(name), "x").unwrap();
            assert_eq!(stamp() != before, moves, "{name} traces={traces}");
        }
    }

    #[test_id(tw5j4r6)]
    #[test]
    fn a_trees_key_moves_with_a_file_written_added_or_removed_under_it_and_not_otherwise() {
        let dir = testkit::TempDir::new("inputs-tree");
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/a"), "1").unwrap();
        let key = || {
            let mut i = Inputs(DefaultHasher::new(), None);
            i.tree(dir.path(), 2);
            i.key()
        };
        let first = key();
        assert_eq!(key(), first);
        std::fs::write(dir.path().join("sub/a"), "22").unwrap();
        let grown = key();
        assert_ne!(grown, first);
        std::fs::write(dir.path().join("sub/b"), "").unwrap();
        let added = key();
        assert_ne!(added, grown);
        std::fs::remove_file(dir.path().join("sub/b")).unwrap();
        std::fs::remove_file(dir.path().join("sub/a")).unwrap();
        assert_ne!(key(), added);
    }

    #[test_id(t7e1yla)]
    #[test]
    fn recording_a_repos_refs_never_reads_them() {
        let dir = testkit::TempDir::new("inputs-refs");
        let repo = dir.path().join("repo");
        let head = repo.join(".git/refs/heads/main");
        std::fs::create_dir_all(head.parent().unwrap()).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(&head, "0".repeat(40)).unwrap();
        let opens_ref = |mut i: Inputs| {
            let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
            assert!(fd >= 0);
            let path = std::ffi::CString::new(head.as_os_str().as_encoded_bytes()).unwrap();
            assert!(unsafe { libc::inotify_add_watch(fd, path.as_ptr(), libc::IN_OPEN) } >= 0);
            i.refs(&repo);
            let mut buf = [0u8; 4096];
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            unsafe { libc::close(fd) };
            n > 0
        };
        assert!(
            opens_ref(Inputs::bare()),
            "positive control: a key for refs reads the ref"
        );
        assert!(
            !opens_ref(Inputs::recording()),
            "recording refs' paths read the refs"
        );
    }

    #[test_id(tog63h8)]
    #[test]
    fn the_ratelim_key_moves_with_an_account_reading_file_and_not_with_one_beside_the_directory() {
        let run = testkit::TempDir::new("inputs-ratelim");
        let key = || {
            let mut i = Inputs(DefaultHasher::new(), None);
            ratelim_inputs(&mut i, run.path());
            i.key()
        };
        let none = key();
        std::fs::create_dir(run.path().join("account-reading.d")).unwrap();
        let empty = key();
        assert_ne!(empty, none);
        std::fs::write(run.path().join("account-reading.d/acc%b"), "{}").unwrap();
        let one = key();
        assert_ne!(one, empty);
        std::fs::write(
            run.path().join("account-reading.d/acc%b"),
            "{\"seven_day\":null}",
        )
        .unwrap();
        assert_ne!(key(), one);
        std::fs::write(run.path().join("unrelated"), "x").unwrap();
        assert_eq!(key(), key());
    }
}
