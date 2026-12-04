//! What each probe reads, as a key cheap to take: stats, directory listings, ref metadata and
//! two counters (the store's changes, the units moved), never a file's content. While a probe's key is unmoved its last answer stands
//! ([`crate::tiers::observe_gated`]) and its thread is not woken.

use super::Kv;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// The longest an answer stands with no input moving: what a missed input costs at most.
pub const MAX_HOLD_SECS: i64 = 3_600;
/// [`MAX_HOLD_SECS`] for an answer with a `?` in it, whose source may have only failed once.
pub const UNSURE_HOLD_SECS: i64 = 600;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub digest: u64,
    pub max_age: i64,
}

static UNITS_MOVED: AtomicU64 = AtomicU64::new(0);
/// Until when the readers of unit states are not held, for a dwarf that has only just started.
static UNITS_SETTLE_UNTIL: AtomicI64 = AtomicI64::new(0);

/// How long a started dwarf has to write the lease it is matched by, which no key watches.
const SETTLE_SECS: i64 = 120;

/// When the settle after the last started dwarf ends, in the clock's seconds; 0 when none began.
pub fn settle_until() -> i64 {
    UNITS_SETTLE_UNTIL.load(Ordering::SeqCst)
}

/// A unit started, stopped or ended.
pub fn units_moved() {
    UNITS_MOVED.fetch_add(1, Ordering::SeqCst);
}

/// The unit moves counted so far.
pub fn units_count() -> u64 {
    UNITS_MOVED.load(Ordering::SeqCst)
}

/// A dwarf's unit was started at `now`.
pub fn dwarf_started(now: i64) {
    UNITS_SETTLE_UNTIL.store(now + SETTLE_SECS, Ordering::SeqCst);
    units_moved();
}

/// Whether a dwarf started so recently at `now` that no answer about units is held.
pub fn units_settling(now: i64) -> bool {
    now < UNITS_SETTLE_UNTIL.load(Ordering::SeqCst)
}

/// The inputs of one probe, folded into its [`Key`]; or, when recording, the paths they are.
pub struct Inputs(DefaultHasher, Option<Vec<PathBuf>>);

impl Inputs {
    /// Inputs that keep the path of each file, directory and ref they are given, for what wakes a reader.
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

    /// For a probe that reads unit states: every unit start and end so far; `false` while a
    /// started dwarf settles, when nothing is to be held. Others leave it out, or the
    /// scheduler's own periodic units would have every probe read again.
    #[must_use]
    pub fn units(&mut self) -> bool {
        UNITS_MOVED.load(Ordering::SeqCst).hash(&mut self.0);
        self.1.is_some() || !units_settling(crate::io::now())
    }

    /// For a probe that shows a configured value or the scheduler's reading of one: the config
    /// file's layers.
    pub fn config(&mut self) {
        for layer in spira_config::process::spec().unwrap_or_default().split(':') {
            self.file(Path::new(layer));
        }
    }

    pub fn value(&mut self, v: impl Hash) {
        v.hash(&mut self.0);
    }

    /// A file or directory by its inode, length and mtime; absent is a value of its own.
    pub fn file(&mut self, path: &Path) {
        self.note([path.to_path_buf()]);
        path.hash(&mut self.0);
        std::fs::metadata(path).ok().map(|m| (m.ino(), m.len(), m.mtime(), m.mtime_nsec())).hash(&mut self.0);
    }

    /// [`Inputs::file`] of `dir` and of every entry to `depth` levels under it.
    pub fn tree(&mut self, dir: &Path, depth: u32) {
        self.file(dir);
        if depth == 0 {
            return;
        }
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
        entries.sort();
        for e in entries {
            if e.is_dir() {
                self.tree(&e, depth - 1);
            } else if self.1.is_none() {
                self.file(&e);
            }
        }
    }

    pub fn refs(&mut self, repo: &Path) {
        self.note(spira_config::git_refs::all_ref_watch_paths(repo));
        spira_config::git_refs::refs_digest(repo).hash(&mut self.0);
    }

    /// The repository map and the home repository's refs.
    pub fn home_refs(&mut self) {
        let (Ok(map), Ok(home)) = (spira_config::process::cfg("SPIRA_REPO_MAP"), spira_config::process::cfg("SPIRA_HOME_REPO")) else { return };
        self.file(Path::new(&map));
        for (_, root, _) in repos(Path::new(&map)).into_iter().filter(|(name, ..)| *name == home) {
            self.refs(&root);
        }
    }

    pub fn key(self, max_age: i64) -> Key {
        Key { digest: self.0.finish(), max_age }
    }
}

/// `(name, root, land)` of every registered repository, loaded again only when the map file moved.
fn repos(map: &Path) -> Vec<(String, PathBuf, String)> {
    type Loaded = (u64, Vec<(String, PathBuf, String)>);
    static HELD: OnceLock<Mutex<Option<Loaded>>> = OnceLock::new();
    let mut at = DefaultHasher::new();
    map.hash(&mut at);
    std::fs::metadata(map).ok().map(|m| (m.ino(), m.len(), m.mtime(), m.mtime_nsec())).hash(&mut at);
    let at = at.finish();
    let mut held = HELD.get_or_init(Default::default).lock().unwrap_or_else(|p| p.into_inner());
    if let Some((_, repos)) = held.as_ref().filter(|(was, _)| *was == at) {
        return repos.clone();
    }
    let reg = crate::io::repo_registry();
    let found: Vec<_> = reg.all().into_iter().filter_map(|r| reg.root(&r).map(|root| (r.clone(), PathBuf::from(root), reg.land(&r)))).collect();
    *held = Some((at, found.clone()));
    found
}

/// The inputs of the library probe `name`, or `None` for one that is never held.
pub fn key_of(name: &str) -> Option<Key> {
    let mut i = Inputs::watched()?;
    gather(name, &mut i)?;
    Some(i.key(max_age(name)))
}

/// Every file, directory and ref directory the library probes `names` key on: what changes
/// them is what can change an answer. A probe that is never held names none.
pub fn watched_paths(names: &[&str]) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = names
        .iter()
        .flat_map(|name| {
            let mut i = Inputs::recording();
            gather(name, &mut i).map(|()| i.into_paths()).unwrap_or_default()
        })
        .collect();
    all.sort();
    all.dedup();
    all
}

/// How long the answer of `name` stands with its inputs unmoved.
pub fn max_age(name: &str) -> i64 {
    if name == "core_detail" {
        core_detail_cadence().unwrap_or(0)
    } else if matches!(name, "tsd" | "now" | "slots") {
        UNSURE_HOLD_SECS
    } else {
        MAX_HOLD_SECS
    }
}

/// When an answer `kv` of `name`, read at `at`, is read again whatever its inputs say: the
/// least of [`stands_until`] and [`max_age`] on from `at`.
pub fn read_again_at(name: &str, kv: &Kv, at: i64) -> i64 {
    stands_until(name, kv, at).min(at + max_age(name))
}

/// The token totals read transcripts no key watches; they are read again once per cadence.
fn core_detail_cadence() -> Option<i64> {
    spira_config::process::cfg_parse::<i64>("SPIRA_RUNTIME_COCKPIT_TIER_600S_SECS").ok().filter(|c| *c > 0)
}

fn core_detail_inputs(i: &mut Inputs, run: &Path, cadence: i64, now: i64) {
    i.file(&run.join("dwarf-ledger.log"));
    i.value(now.div_euclid(cadence));
}

fn gather(name: &str, i: &mut Inputs) -> Option<()> {
    let cfg = super::Cfg::pinned().ok()?;
    let run = crate::io::try_run_dir().ok()?;
    let map = PathBuf::from(&cfg.repo_map);
    let all_refs = |i: &mut Inputs, queued_only: bool| {
        i.file(&map);
        for (_, root, land) in repos(&map) {
            if !queued_only || land == "queue" {
                i.refs(&root);
            }
        }
    };
    i.value(name);
    if !matches!(name, "admission" | "ratelim" | "strands" | "mail" | "hel" | "drift" | "tsd") {
        i.store();
    }
    if matches!(name, "now" | "inflight" | "slots" | "admission" | "tsd") && !i.units() {
        return None;
    }
    if matches!(name, "now" | "slots") {
        i.config();
        i.file(&run.join("world.halted"));
        i.file(&run.join("world.draining"));
    }
    match name {
        "now" => {
            i.file(&super::capacity_pause_file(&run));
            if let Ok(dir) = spira_config::process::cfg("SPIRA_OVERRIDES") {
                i.tree(Path::new(&dir), 2);
            }
            i.file(&super::lc::cache_dir_in(&run));
            if let Some(state) = super::hotfix_state_dir() {
                i.tree(&state, 1);
            }
        }
        "round" => i.tree(&spira_config::scoped_stop::dir(&run), 1),
        "inflight" => {
            i.file(&run.join("world.halted"));
            i.file(&run.join("world.draining"));
            i.file(&run.join(super::LIVE_DWARVES));
        }
        "slots" => i.file(&super::capacity_pause_file(&run)),
        "admission" => {
            for pool in spira_config::admission::Pool::ALL {
                i.tree(&pool.dir(&run), 2);
            }
        }
        "reachable" => {
            i.file(Path::new(&cfg.ctrl));
            i.tree(&crate::io::try_home_dir().ok()?.join("runes"), 1);
        }
        // The tests headline's results come from gates, which end as units; one recorded by
        // anything else waits for the shorter hold below.
        "tsd" => i.file(&tsd::query::stage_checkpoint(&run)),
        "ratelim" => {
            ratelim_inputs(i, &run);
        }
        "strands" => i.file(&run.join("strands.json")),
        "repo_labels" => i.file(&map),
        "mail" => i.tree(&Path::new(&cfg.mail).join("concierge"), 2),
        "queue" => {
            all_refs(i, true);
            let configured = spira_config::process::cfg("SPIRA_TEST_REGISTRY_PATH").ok().filter(|p| !p.trim().is_empty());
            let registry = configured.map_or_else(|| run.join(spira_config::git_refs::REGISTRY_FILE), PathBuf::from);
            let mut wal = registry.clone().into_os_string();
            wal.push("-wal");
            i.file(&registry);
            i.file(Path::new(&wal));
        }
        "goodput" | "well" | "core" | "dup_refs" | "czar_triggers" => {}
        "livelock" => {
            all_refs(i, false);
            i.file(&run.join("invalid-closed.allow"));
        }
        "drift" => {
            i.tree(&install::unit_drift::default_unit_dir(), 2);
            i.value(spira_config::git_refs::worktree_digest(&super::drift_checkout()?));
        }
        "core_detail" => core_detail_inputs(i, &run, core_detail_cadence()?, crate::io::now()),
        "sops" => i.file(&super::sop_ledger(&run)),
        "statute" => i.refs(Path::new(&cfg.wiki)),
        "unsent" => {
            all_refs(i, false);
            // ACCEPTANCE reads the tags and notes of the checkout `prod` is in.
            i.refs(Path::new(cfg.prod.trim_end_matches("/spira"))); // not a path: suffix of a repo path
            let from = strand::yield_report::Sources::resolve(&run, |k| std::env::var(k).ok());
            i.tree(&from.dir, 1);
            i.file(&from.gate_log);
            i.file(&run.join("landing.status"));
            i.file(&run.join("landing.progress"));
            i.tree(&run.join("gate-worker"), 3);
        }
        "hel" => {
            i.file(&run.join("reap.log"));
            i.file(&run.join("dwarf-ledger.log"));
        }
        _ => return None,
    }
    // `now` and `slots` also show what the scheduler says of itself (armed timers, bounds), which
    // no key watches: asking it is the read an idle pass must not make.
    Some(())
}

fn value<'a>(kv: &'a Kv, key: &str) -> &'a str {
    kv.iter().find(|(k, _)| k == key).map_or("", |(_, v)| v.as_str())
}

fn above_zero(v: &str) -> bool {
    v.parse::<i64>().is_ok_and(|n| n > 0)
}

/// When an answer `kv`, read at `at`, stops standing whatever its inputs say: `at` itself for
/// one that shows something only the clock or a process's death can change.
pub fn stands_until(name: &str, kv: &Kv, at: i64) -> i64 {
    let live = match name {
        "now" => above_zero(value(kv, "SP_DWARF_N")) || value(kv, "SP_CAPACITY_PAUSED") == "1",
        "inflight" => above_zero(value(kv, "SP_INFLIGHT_DWARF_N")),
        "slots" => above_zero(value(kv, "SP_SLOTS_LIVE")) || value(kv, "SP_SLOTS_CAPACITY_PAUSED") == "1",
        "admission" => kv.iter().any(|(k, v)| (k.ends_with("_HELD") || k.ends_with("_WAITING")) && above_zero(v)),
        _ => false,
    };
    if live {
        return at;
    }
    // What can turn overdue or stranded by waiting is looked at again as an unsure answer is.
    let waiting = match name {
        "core_detail" => above_zero(value(kv, "SP_AWAITING_N")),
        "unsent" => ["SP_CERT_N", "SP_AWAITING_ROUND"].iter().any(|k| above_zero(value(kv, k))),
        _ => false,
    };
    let hold = if waiting || kv.iter().any(|(_, v)| v == "?") { UNSURE_HOLD_SECS } else { MAX_HOLD_SECS };
    // A rate-limit window empties at its reset and a disabled test returns at its time, which
    // nothing else announces.
    let clocked = |k: &str| match name {
        "ratelim" => k.starts_with("SP_RATELIM") && k.ends_with("_MIN"),
        "queue" => k.starts_with("SP_TESTREG") && k.ends_with("_UNTIL"),
        _ => false,
    };
    let next = kv.iter().filter(|(k, _)| clocked(k)).filter_map(|(_, v)| v.parse::<i64>().ok()).filter(|t| *t > at).min();
    next.map_or(at + hold, |t| t.min(at + hold))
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
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test_id(t0t0qmo)]
    #[test]
    fn an_answer_showing_something_live_stands_no_longer_than_its_pass() {
        for (name, key) in [("now", "SP_DWARF_N"), ("inflight", "SP_INFLIGHT_DWARF_N"), ("slots", "SP_SLOTS_LIVE"), ("admission", "SP_ADM_TEST_HELD")] {
            assert_eq!(stands_until(name, &kv(&[(key, "1")]), 100), 100, "{name} {key}");
            assert_eq!(stands_until(name, &kv(&[(key, "0")]), 100), 100 + MAX_HOLD_SECS, "{name} {key}");
        }
    }

    #[test_id(tubk937)]
    #[test]
    fn an_unsure_answer_stands_less_long_and_a_rate_limit_window_only_to_its_reset() {
        assert_eq!(stands_until("core", &kv(&[("SP_WAITING", "?")]), 100), 100 + UNSURE_HOLD_SECS);
        assert_eq!(stands_until("ratelim", &kv(&[("SP_RATELIM_7D_MIN", "150")]), 100), 150);
        assert_eq!(stands_until("ratelim", &kv(&[("SP_RATELIM1_7D_MIN", "150"), ("SP_RATELIM0_5H_MIN", "130")]), 100), 130);
        assert_eq!(stands_until("queue", &kv(&[("SP_TESTREG0_UNTIL", "170")]), 100), 170);
        assert_eq!(stands_until("unsent", &kv(&[("SP_CERT_N", "1")]), 100), 100 + UNSURE_HOLD_SECS);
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
            i.key(1)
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

    #[test_id(t7cx2ku)]
    #[test]
    fn the_core_detail_key_names_no_transcript_path_and_moves_once_per_cadence_bucket() {
        let dir = testkit::TempDir::new("inputs-core-detail");
        let projects = dir.path().join("projects");
        let transcript = projects.join("p/q/t.jsonl");
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        std::fs::write(&transcript, "1\n").unwrap();
        let (run, proj) = (dir.path().join("run"), projects.display().to_string());
        std::fs::create_dir_all(&run).unwrap();
        let toml = spira_config::process::fixture_toml(
            dir.path(),
            &[("SPIRA_RUN", &run.display().to_string()), ("SPIRA_TOKEN_PROJECTS", &proj), ("SPIRA_RUNTIME_COCKPIT_TIER_600S_SECS", "90")],
        );
        let home = spira_config::resolve::locate_home_for_process().unwrap();
        let _env = testkit::env(&[("SPIRA_TOML", toml.to_str()), ("SPIRA_HOME", home.to_str())]);
        let read = |now: u64| {
            spira_config::vtime::with_now_for_test(now, || {
                spira_config::process::with_fresh(|| {
                    let mut i = Inputs::bare();
                    let held = gather("core_detail", &mut i).map(|()| i.key(max_age("core_detail")));
                    (held, watched_paths(&["core_detail"]))
                }).unwrap()
            })
        };
        let (before, paths) = read(900);
        assert!(before.is_some(), "core_detail is held under the fixture");
        assert!(paths.iter().all(|p| !p.starts_with(&projects)), "{paths:?}");
        std::fs::write(&transcript, "1\n2\n").unwrap();
        assert_eq!(read(989).0, before);
        assert_ne!(read(990).0, before);
    }

    #[test_id(ts87mo9)]
    #[test]
    fn the_core_detail_answer_is_read_again_no_later_than_the_cadence_after_it_was_read() {
        let dir = testkit::TempDir::new("inputs-cadence");
        let toml = spira_config::process::fixture_toml(dir.path(), &[("SPIRA_RUNTIME_COCKPIT_TIER_600S_SECS", "90")]);
        let home = spira_config::resolve::locate_home_for_process().unwrap();
        let _env = testkit::env(&[("SPIRA_TOML", toml.to_str()), ("SPIRA_HOME", home.to_str())]);
        let again = spira_config::process::with_fresh(|| read_again_at("core_detail", &kv(&[]), 100)).unwrap();
        assert_eq!(again, 190);
    }

    #[test_id(tog63h8)]
    #[test]
    fn the_ratelim_key_moves_with_an_account_reading_file_and_not_with_one_beside_the_directory() {
        let run = testkit::TempDir::new("inputs-ratelim");
        let key = || {
            let mut i = Inputs(DefaultHasher::new(), None);
            ratelim_inputs(&mut i, run.path());
            i.key(1)
        };
        let none = key();
        std::fs::create_dir(run.path().join("account-reading.d")).unwrap();
        let empty = key();
        assert_ne!(empty, none);
        std::fs::write(run.path().join("account-reading.d/acc%b"), "{}").unwrap();
        let one = key();
        assert_ne!(one, empty);
        std::fs::write(run.path().join("account-reading.d/acc%b"), "{\"seven_day\":null}").unwrap();
        assert_ne!(key(), one);
        std::fs::write(run.path().join("unrelated"), "x").unwrap();
        assert_eq!(key(), key());
    }
}
