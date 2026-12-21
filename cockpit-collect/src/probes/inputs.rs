//! What each probe reads, as a key cheap to take ([`held_inputs`]); the inputs of the library's
//! probes by name. While a probe's key is unmoved and no time its answer names has arrived, that
//! answer stands ([`crate::tiers::observe_gated`]) and its thread is not woken.

use super::Kv;
pub use held_inputs::*;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// A kv entry holding the epoch second at which its answer changes with nothing moving; the
/// tiers read it and never publish it.
pub const DUE: &str = "_DUE";

/// What only the cockpit's probes need of an [`Inputs`].
pub trait HomeRefs {
    /// The repository map and the home repository's refs.
    fn home_refs(&mut self);
}

impl HomeRefs for Inputs {
    fn home_refs(&mut self) {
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
}

/// `(name, root, land)` of every registered repository, loaded again only when the map file moved.
fn repos(map: &Path) -> Vec<(String, PathBuf, String)> {
    type Loaded = (u64, Vec<(String, PathBuf, String)>);
    static HELD: OnceLock<Mutex<Option<Loaded>>> = OnceLock::new();
    let mut at = DefaultHasher::new();
    map.hash(&mut at);
    file_stamp(map).hash(&mut at);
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
        "goodput" | "well" | "dup_refs" | "core_detail" => {}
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

/// What the account readings depend on: the config naming the sign-ins, their reading files, and
/// which are out of rotation.
fn ratelim_inputs(i: &mut Inputs, run: &Path) {
    i.config();
    i.tree(&run.join("account-reading.d"), 1);
    i.tree(&run.join("tool-usage.d"), 1);
    i.tree(&dwarf::signed_out::dir(&super::capacity_pause_file(run)), 1);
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

    #[test_id(tog63h8)]
    #[test]
    fn the_ratelim_key_moves_with_an_account_reading_file_and_not_with_one_beside_the_directory() {
        let run = testkit::TempDir::new("inputs-ratelim");
        let key = || {
            let mut i = Inputs::bare();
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
        let before = key();
        let out = dwarf::signed_out::dir(&crate::probes::capacity_pause_file(run.path()));
        std::fs::create_dir(&out).unwrap();
        std::fs::write(out.join("agy:home"), "why").unwrap();
        assert_ne!(key(), before, "a sign-in gone out of rotation moves it");
        std::fs::write(run.path().join("unrelated"), "x").unwrap();
        assert_eq!(key(), key());
    }
}
