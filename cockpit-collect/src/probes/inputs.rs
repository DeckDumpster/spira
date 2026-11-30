//! What each probe reads, as a key cheap to take: stats, directory listings, ref metadata and
//! two counters (the store's changes, the units ended), never a file's content. While a probe's key is unmoved its last answer stands
//! ([`crate::tiers::observe_gated`]) and its thread is not woken.

use super::Kv;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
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

static UNITS_ENDED: AtomicU64 = AtomicU64::new(0);

/// A unit started or ended.
pub fn units_moved() {
    UNITS_ENDED.fetch_add(1, Ordering::SeqCst);
}

/// The inputs of one probe, folded into its [`Key`].
pub struct Inputs(DefaultHasher);

impl Inputs {
    /// Starts from the store's change count; `None` while no watch keeps the store views
    /// current, when nothing says the store is unmoved and nothing is held.
    pub fn watched() -> Option<Inputs> {
        let views = store_view::shared().filter(|v| v.watching())?;
        let mut h = DefaultHasher::new();
        views.changes().hash(&mut h);
        Some(Inputs(h))
    }

    /// For a probe that reads unit states: every unit end so far. Others leave it out, or the
    /// scheduler's own periodic units would have every probe read again.
    pub fn units(&mut self) {
        UNITS_ENDED.load(Ordering::SeqCst).hash(&mut self.0);
    }

    pub fn value(&mut self, v: impl Hash) {
        v.hash(&mut self.0);
    }

    /// A file or directory by its inode, length and mtime; absent is a value of its own.
    pub fn file(&mut self, path: &Path) {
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
            } else {
                self.file(&e);
            }
        }
    }

    pub fn refs(&mut self, repo: &Path) {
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
    if matches!(name, "now" | "inflight" | "slots" | "admission") {
        i.units();
    }
    match name {
        "now" => {
            i.file(&super::capacity_pause_file(&run));
            if let Ok(dir) = spira_config::process::cfg("SPIRA_OVERRIDES") {
                i.tree(Path::new(&dir), 2);
            }
            i.tree(&run.join("gate-run"), 2);
            i.file(&super::lc::cache_dir_in(&run));
            if let Some(state) = super::hotfix_state_dir() {
                i.tree(&state, 1);
            }
        }
        "round" => i.tree(&spira_config::scoped_stop::dir(&run), 1),
        "inflight" => {
            i.file(&run.join("world.halted"));
            i.file(&run.join("world.draining"));
            i.tree(&run.join("gate-run"), 2);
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
        "tsd" => i.file(&tsd::query::stage_checkpoint(&run)),
        "ratelim" => {
            for log in super::ratelim::followed_logs(&run) {
                i.file(&log);
            }
            i.file(&run.join("cockpit-history.csv"));
        }
        "strands" => i.file(&run.join("strands.json")),
        "repo_labels" => i.file(&map),
        "mail" => i.tree(&Path::new(&cfg.mail).join("concierge"), 2),
        "queue" => {
            all_refs(&mut i, true);
            let configured = spira_config::process::cfg("SPIRA_TEST_REGISTRY_PATH").ok().filter(|p| !p.trim().is_empty());
            let registry = configured.map_or_else(|| run.join(spira_config::git_refs::REGISTRY_FILE), PathBuf::from);
            let mut wal = registry.clone().into_os_string();
            wal.push("-wal");
            i.file(&registry);
            i.file(Path::new(&wal));
        }
        "goodput" | "well" | "core" | "dup_refs" | "czar_triggers" => {}
        "livelock" => {
            all_refs(&mut i, false);
            i.file(&run.join("invalid-closed.allow"));
        }
        "drift" => {
            i.tree(&install::unit_drift::default_unit_dir(), 2);
            i.value(spira_config::git_refs::worktree_digest(&super::drift_checkout()?));
        }
        "core_detail" => {
            i.file(&run.join("dwarf-ledger.log"));
            if let Ok(source) = super::tokens::Source::from_config() {
                i.tree(&source.projects, 4);
            }
        }
        "sops" => i.file(&super::sop_ledger(&run)),
        "statute" => i.refs(Path::new(&cfg.wiki)),
        "unsent" => {
            all_refs(&mut i, false);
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
    Some(i.key(MAX_HOLD_SECS))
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
        "now" => above_zero(value(kv, "SP_DWARF_N")) || above_zero(value(kv, "SP_GATE_LIVE")) || value(kv, "SP_CAPACITY_PAUSED") == "1",
        "inflight" => ["SP_INFLIGHT_DWARF_N", "SP_INFLIGHT_GATE_N"].iter().any(|k| above_zero(value(kv, k))),
        "slots" => above_zero(value(kv, "SP_SLOTS_LIVE")) || value(kv, "SP_SLOTS_CAPACITY_PAUSED") == "1",
        "admission" => kv.iter().any(|(k, v)| (k.ends_with("_HELD") || k.ends_with("_WAITING")) && above_zero(v)),
        _ => false,
    };
    if live {
        return at;
    }
    let hold = if kv.iter().any(|(_, v)| v == "?") { UNSURE_HOLD_SECS } else { MAX_HOLD_SECS };
    // A rate-limit window empties at its reset, which nothing else announces.
    let resets = ["SP_RATELIM_5H_MIN", "SP_RATELIM_7D_MIN"].iter().filter_map(|k| value(kv, k).parse::<i64>().ok()).filter(|r| name == "ratelim" && *r > at).min();
    resets.map_or(at + hold, |r| r.min(at + hold))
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
        for (name, key) in [("now", "SP_DWARF_N"), ("now", "SP_GATE_LIVE"), ("inflight", "SP_INFLIGHT_GATE_N"), ("slots", "SP_SLOTS_LIVE"), ("admission", "SP_ADM_TEST_HELD")] {
            assert_eq!(stands_until(name, &kv(&[(key, "1")]), 100), 100, "{name} {key}");
            assert_eq!(stands_until(name, &kv(&[(key, "0")]), 100), 100 + MAX_HOLD_SECS, "{name} {key}");
        }
    }

    #[test_id(tubk937)]
    #[test]
    fn an_unsure_answer_stands_less_long_and_a_rate_limit_window_only_to_its_reset() {
        assert_eq!(stands_until("core", &kv(&[("SP_WAITING", "?")]), 100), 100 + UNSURE_HOLD_SECS);
        assert_eq!(stands_until("ratelim", &kv(&[("SP_RATELIM_7D_MIN", "150")]), 100), 150);
    }

    #[test_id(tw5j4r6)]
    #[test]
    fn a_trees_key_moves_with_a_file_written_added_or_removed_under_it_and_not_otherwise() {
        let dir = testkit::TempDir::new("inputs-tree");
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/a"), "1").unwrap();
        let key = || {
            let mut i = Inputs(DefaultHasher::new());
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
}
