//! Age-bounded pruning of a results folder, run by the tools that write into it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// What one prune call did: entries removed, and over-age entries still waiting for a later call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pruned {
    pub removed: usize,
    pub left: usize,
}

/// `SPIRA_RESULTS_KEEP_DAYS`, `SPIRA_RESULTS_PRUNE_MAX` and `SPIRA_ROUNDS_KEEP`, as declared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Retention {
    pub keep_days: u32,
    pub max: usize,
    /// A repository's closed rounds kept in `<run>/rounds`.
    pub rounds_keep: usize,
}

impl Retention {
    pub fn from_config() -> Result<Retention, String> {
        Retention::read(&crate::process::cfg)
    }

    fn read(cfg: &dyn Fn(&str) -> Result<String, String>) -> Result<Retention, String> {
        let number = |key: &str| crate::process::parse_declared::<u32>(key, &cfg(key)?);
        Ok(Retention {
            keep_days: number("SPIRA_RESULTS_KEEP_DAYS")?,
            max: number("SPIRA_RESULTS_PRUNE_MAX")? as usize,
            rounds_keep: number("SPIRA_ROUNDS_KEEP")? as usize,
        })
    }

    /// [`prune`] under this retention, with the one stderr line when something went.
    pub fn prune(&self, tool: &str, dir: &Path, now: u64, keep: &dyn Fn(&str) -> bool) -> Pruned {
        let p = prune(dir, self.keep_days, self.max, now, keep);
        if p.removed > 0 {
            eprintln!(
                "{tool}: pruned {} results older than {}d from {} ({} left)",
                p.removed,
                self.keep_days,
                dir.display(),
                p.left
            );
        }
        p
    }

    /// [`prune_all_rounds`] under this retention, with one stderr line per group.
    pub fn prune_rounds(
        &self,
        tool: &str,
        dir: &Path,
        scope: &RoundsScope,
        now: u64,
    ) -> RoundsReport {
        let report = prune_all_rounds(dir, scope, self, now);
        for line in report.lines(self) {
            eprintln!("{tool}: {line}");
        }
        report
    }
}

fn mtime(p: &Path) -> Option<u64> {
    fs::symlink_metadata(p)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

/// The newest mtime of the entry and of its direct children.
fn age_stamp(p: &Path) -> Option<u64> {
    let own = mtime(p)?;
    let kids = fs::read_dir(p)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| mtime(&e.path()));
    Some(kids.fold(own, u64::max))
}

/// Removes up to `max` entries of `dir`, oldest first, whose newest mtime is more than
/// `keep_days` days before `now` and whose name `keep` does not claim. A failed removal is
/// skipped; the entry stays among `left`.
pub fn prune(
    dir: &Path,
    keep_days: u32,
    max: usize,
    now: u64,
    keep: &dyn Fn(&str) -> bool,
) -> Pruned {
    let Ok(rd) = fs::read_dir(dir) else {
        return Pruned::default();
    };
    let cutoff = now.saturating_sub(u64::from(keep_days) * 86400);
    let mut old: Vec<(u64, std::path::PathBuf)> = rd
        .flatten()
        .filter(|e| !keep(&e.file_name().to_string_lossy()))
        .filter_map(|e| age_stamp(&e.path()).map(|t| (t, e.path())))
        .filter(|(t, _)| *t < cutoff)
        .collect();
    old.sort();
    let mut out = Pruned::default();
    for (_, p) in old {
        let gone = out.removed < max && remove(&p);
        if gone {
            out.removed += 1;
        } else {
            out.left += 1;
        }
    }
    out
}

fn remove(p: &Path) -> bool {
    if p.is_dir() && !p.is_symlink() {
        fs::remove_dir_all(p).is_ok()
    } else {
        fs::remove_file(p).is_ok()
    }
}

/// Each entry's name and path.
type Members = Vec<(String, PathBuf)>;

/// The reader a round's files still have.
#[derive(Debug)]
enum Hold {
    /// A leg to reap.
    Running,
    /// A mender bead to retire.
    Mender,
}

fn held(members: &[(String, PathBuf)]) -> Option<Hold> {
    let has = |wanted: &str| members.iter().any(|(n, _)| n == wanted);
    let tail = |name: &str| {
        name.find('.')
            .map(|dot| name[dot..].to_string())
            .unwrap_or_default()
    };
    if members.iter().any(|(name, _)| tail(name) == ".running") {
        return Some(Hold::Running);
    }
    let unretired = members.iter().any(|(name, _)| {
        let tail = tail(name);
        tail.starts_with(".mender-")
            && !tail.ends_with(".retired")
            && !has(&format!("{name}.retired"))
    });
    unretired.then_some(Hold::Mender)
}

/// Whose rounds one sweep of `<run>/rounds` judges.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoundsScope {
    pub home: String,
    /// Each registered repository's open batch ids, or why they could not be read.
    pub repos: BTreeMap<String, Result<Vec<String>, String>>,
    /// Batches the caller is writing: kept like open ones.
    pub writing: Vec<String>,
}

impl RoundsScope {
    pub fn read(
        registry: &crate::repos::Registry,
        open_of: &mut dyn FnMut(&str) -> Result<Vec<String>, String>,
    ) -> RoundsScope {
        let names: BTreeSet<String> = crate::build_dir::registered_repos(registry)
            .into_iter()
            .collect();
        RoundsScope {
            home: registry.home_repo().to_string(),
            repos: names
                .into_iter()
                .map(|r| (r.clone(), open_of(&r)))
                .collect(),
            writing: Vec::new(),
        }
    }

    /// Why no unregistered round may be removed: ownership or openness cannot be told.
    fn unregistered_refusal(&self) -> Option<String> {
        if !self.repos.contains_key(&self.home) {
            let named: Vec<&String> = self.repos.keys().collect();
            return Some(format!("the repository registry {named:?} does not name the home repository {}, so it cannot be trusted", self.home));
        }
        let unread: Vec<&str> = self
            .repos
            .iter()
            .filter(|(_, o)| o.is_err())
            .map(|(r, _)| r.as_str())
            .collect();
        (!unread.is_empty())
            .then(|| format!("the open rounds of {} could not be read", unread.join(", ")))
    }

    /// The registered repository that owns entries named `batch`, the longest name first.
    fn owner(&self, batch: &str) -> Owner<'_> {
        if self.repos.contains_key(batch) {
            return Owner::RepositoryFile;
        }
        self.repos
            .keys()
            .filter(|r| {
                batch
                    .strip_prefix(r.as_str())
                    .is_some_and(|rest| rest.starts_with(['-', '/']))
            })
            .max_by_key(|r| r.len())
            .map_or(Owner::Nobody, |r| Owner::Repo(r))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Owner<'a> {
    RepositoryFile,
    Repo(&'a str),
    Nobody,
}

/// What one sweep did to one group's rounds: those removed, and those kept by reason.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoundsCount {
    pub removed: usize,
    /// Top-level entries removed.
    pub entries: usize,
    pub within_bound: usize,
    pub open: usize,
    pub running: usize,
    pub mender: usize,
    pub failed: usize,
    pub over_max: usize,
}

/// A group's counts, or why nothing of it was removed.
pub type Swept = Result<RoundsCount, String>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoundsReport {
    pub repos: Vec<(String, Swept)>,
    pub unregistered: Swept,
}

impl RoundsReport {
    pub fn lines(&self, retention: &Retention) -> Vec<String> {
        let line = |group: &str, swept: &Swept, newest: usize| {
            match swept {
            Err(why) => format!("rounds {group}: nothing removed: {why}"),
            Ok(c) => format!(
                "rounds {group}: removed {} rounds ({} entries); kept {} within bound (newest {newest}, {}d), {} open, {} running, {} unretired mender, {} removal failed, {} over the per-call max of {}",
                c.removed, c.entries, c.within_bound, retention.keep_days, c.open, c.running, c.mender, c.failed, c.over_max, retention.max
            ),
        }
        };
        self.repos
            .iter()
            .map(|(repo, swept)| line(repo, swept, retention.rounds_keep))
            .chain([line("(unregistered)", &self.unregistered, 0)])
            .collect()
    }
}

/// A group's rounds by batch id.
type Rounds = BTreeMap<String, Members>;

/// Every entry of `dir` named `<batch>.<suffix>`, by batch. A name without a dot is a repository
/// file, never a round.
fn rounds_in(dir: &Path) -> std::io::Result<Rounds> {
    let mut rounds = Rounds::new();
    let rd = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(rounds),
        Err(e) => return Err(e),
    };
    for e in rd {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        if let Some((prefix, _)) = name
            .split_once('.')
            .filter(|(prefix, _)| !prefix.is_empty())
        {
            rounds
                .entry(prefix.replace("%2F", "/"))
                .or_default()
                .push((name, e.path()));
        }
    }
    Ok(rounds)
}

/// Removes one group's closed rounds: each beyond the newest `rounds_keep` or older than
/// `keep_days`; at most `max` rounds, oldest first. A batch in `open` or [`held`] is neither
/// removed nor counted against `rounds_keep`.
fn sweep_group(
    rounds: Rounds,
    open: &BTreeSet<&str>,
    rounds_keep: usize,
    retention: &Retention,
    now: u64,
) -> RoundsCount {
    let mut out = RoundsCount::default();
    let mut closed: Vec<(u64, String, Members)> = Vec::new();
    for (batch, members) in rounds {
        if open.contains(batch.as_str()) {
            out.open += 1;
        } else if let Some(hold) = held(&members) {
            match hold {
                Hold::Running => out.running += 1,
                Hold::Mender => out.mender += 1,
            }
        } else if let Some(stamp) = members.iter().filter_map(|(_, p)| age_stamp(p)).max() {
            closed.push((stamp, batch, members));
        }
    }
    closed.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let cutoff = now.saturating_sub(u64::from(retention.keep_days) * 86400);
    let surplus = closed.len().saturating_sub(rounds_keep);
    for (i, (stamp, _, mut members)) in closed.into_iter().enumerate() {
        if i >= surplus && stamp >= cutoff {
            out.within_bound += 1;
        } else if out.removed >= retention.max {
            out.over_max += 1;
        } else {
            // `.retired` goes last, and only once the rest went: a marker left alone holds its round.
            members.sort_by_key(|(name, _)| name.ends_with(".retired"));
            let total = members.len();
            let gone = members.iter().take_while(|(_, p)| remove(p)).count();
            out.entries += gone;
            if gone == total {
                out.removed += 1;
            } else {
                out.failed += 1;
            }
        }
    }
    out
}

/// Sweeps the whole of `<run>/rounds`: each registered repository down to its newest
/// `rounds_keep` closed rounds and none over `keep_days`, and every closed round no registered
/// repository owns. `max` binds each group; a batch open in any repository stays.
pub fn prune_all_rounds(
    dir: &Path,
    scope: &RoundsScope,
    retention: &Retention,
    now: u64,
) -> RoundsReport {
    let found = rounds_in(dir).map_err(|e| format!("{} cannot be read: {e}", dir.display()));
    let open: BTreeSet<&str> = scope
        .repos
        .values()
        .flatten()
        .flatten()
        .chain(&scope.writing)
        .map(String::as_str)
        .collect();
    let mut grouped: BTreeMap<Owner<'_>, Rounds> = BTreeMap::new();
    for (batch, members) in found.iter().flatten() {
        grouped
            .entry(scope.owner(batch))
            .or_default()
            .insert(batch.clone(), members.clone());
    }
    let sweep = |rounds: Option<Rounds>, refusal: Option<String>, rounds_keep: usize| -> Swept {
        if let Some(why) = refusal.or_else(|| found.as_ref().err().cloned()) {
            return Err(why);
        }
        Ok(sweep_group(
            rounds.unwrap_or_default(),
            &open,
            rounds_keep,
            retention,
            now,
        ))
    };
    let repos = scope
        .repos
        .iter()
        .map(|(repo, read)| {
            let refusal = read
                .as_ref()
                .err()
                .map(|e| format!("its open rounds could not be read: {e}"));
            (
                repo.clone(),
                sweep(
                    grouped.remove(&Owner::Repo(repo)),
                    refusal,
                    retention.rounds_keep,
                ),
            )
        })
        .collect();
    let unregistered = sweep(
        grouped.remove(&Owner::Nobody),
        scope.unregistered_refusal(),
        0,
    );
    RoundsReport {
        repos,
        unregistered,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const NOW: u64 = 2_000_000_000;

    /// One registered repository, the home one, as a sweep reports it.
    fn prune_rounds(
        dir: &Path,
        repo: &str,
        open: &[String],
        retention: &Retention,
        now: u64,
    ) -> Pruned {
        let scope = RoundsScope {
            home: repo.into(),
            repos: [(repo.to_string(), Ok(open.to_vec()))].into(),
            writing: Vec::new(),
        };
        let mine = prune_all_rounds(dir, &scope, retention, now)
            .repos
            .remove(0)
            .1
            .unwrap();
        Pruned {
            removed: mine.removed,
            left: mine.failed + mine.over_max,
        }
    }

    fn stamp(p: &Path, days: u64) {
        let t = UNIX_EPOCH + Duration::from_secs(NOW - days * 86400);
        let f = fs::File::open(p).unwrap();
        f.set_modified(t).unwrap();
    }

    fn file(dir: &Path, name: &str, days: u64) {
        let p = dir.join(name);
        fs::write(&p, "x").unwrap();
        stamp(&p, days);
    }

    fn none(_: &str) -> bool {
        false
    }

    #[test_id(tv0e57r)]
    #[test]
    fn an_entry_older_than_the_window_is_removed() {
        let t = testkit::TempDir::new("retention-old");
        file(t.path(), "a", 8);
        assert_eq!(
            prune(t.path(), 7, 50, NOW, &none),
            Pruned {
                removed: 1,
                left: 0
            }
        );
        assert!(!t.path().join("a").exists());
    }

    #[test_id(tgdog1u)]
    #[test]
    fn an_entry_inside_the_window_is_kept() {
        let t = testkit::TempDir::new("retention-young");
        file(t.path(), "a", 6);
        assert_eq!(prune(t.path(), 7, 50, NOW, &none), Pruned::default());
        assert!(t.path().join("a").exists());
    }

    #[test_id(tfsaicg)]
    #[test]
    fn an_old_dir_with_a_fresh_child_is_kept() {
        let t = testkit::TempDir::new("retention-live");
        let d = t.path().join("run");
        fs::create_dir(&d).unwrap();
        file(&d, "out", 1);
        stamp(&d, 8);
        assert_eq!(prune(t.path(), 7, 50, NOW, &none), Pruned::default());
        assert!(d.exists());
    }

    #[test_id(tcmsun4)]
    #[test]
    fn an_old_entry_the_caller_keeps_survives() {
        let t = testkit::TempDir::new("retention-keep");
        file(t.path(), "live", 8);
        file(t.path(), "shut", 8);
        let p = prune(t.path(), 7, 50, NOW, &|n| n == "live");
        assert_eq!(
            p,
            Pruned {
                removed: 1,
                left: 0
            }
        );
        assert!(t.path().join("live").exists() && !t.path().join("shut").exists());
    }

    #[test_id(t1bj1fv)]
    #[test]
    fn one_call_removes_at_most_max_oldest_first() {
        let t = testkit::TempDir::new("retention-max");
        for (i, d) in [20u64, 10, 12, 9, 15].iter().enumerate() {
            file(t.path(), &format!("e{i}"), *d);
        }
        assert_eq!(
            prune(t.path(), 7, 2, NOW, &none),
            Pruned {
                removed: 2,
                left: 3
            }
        );
        assert!(!t.path().join("e0").exists() && !t.path().join("e4").exists());
        assert!(t.path().join("e1").exists());
    }

    fn dir(root: &Path, name: &str, days: u64) {
        let p = root.join(name);
        fs::create_dir(&p).unwrap();
        stamp(&p, days);
    }

    fn rounds(keep_days: u32, max: usize, rounds_keep: usize) -> Retention {
        Retention {
            keep_days,
            max,
            rounds_keep,
        }
    }

    fn names(d: &Path) -> Vec<String> {
        let mut n: Vec<String> = fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        n.sort();
        n
    }

    #[test_id(t947rdk)]
    #[test]
    fn a_rounds_prune_claims_only_own_repo_rounds_outside_the_open_set() {
        let t = testkit::TempDir::new("retention-own");
        for n in [
            "spira-old.results",
            "spira%2Fold.results",
            "spira-open.results",
            "spira%2Fb2.results",
        ] {
            dir(t.path(), n, 8);
        }
        for n in ["spira-old.result", "spira-open.result"] {
            file(t.path(), n, 8);
        }
        let open = vec!["spira-open".to_string(), "spira/b2".to_string()];
        let p = prune_rounds(t.path(), "spira", &open, &rounds(7, 50, 100), NOW);
        assert_eq!(
            p,
            Pruned {
                removed: 2,
                left: 0
            }
        );
        assert_eq!(
            names(t.path()),
            [
                "spira%2Fb2.results",
                "spira-open.result",
                "spira-open.results"
            ]
        );
    }

    #[test_id(tb8mymc)]
    #[test]
    fn a_rounds_red_pass_record_is_pruned_with_its_round_and_kept_while_the_round_is_open() {
        let t = testkit::TempDir::new("retention-red-pass");
        for n in [
            "spira-old.results",
            "spira-old.red-pass",
            "spira-open.results",
            "spira-open.red-pass",
        ] {
            dir(t.path(), n, 8);
        }
        let p = prune_rounds(
            t.path(),
            "spira",
            &["spira-open".to_string()],
            &rounds(7, 50, 100),
            NOW,
        );
        assert_eq!(
            p,
            Pruned {
                removed: 1,
                left: 0
            }
        );
        assert_eq!(
            names(t.path()),
            ["spira-open.red-pass", "spira-open.results"]
        );
    }

    #[test_id(tkdempe)]
    #[test]
    fn only_the_newest_rounds_stay_loose_files_included() {
        let t = testkit::TempDir::new("retention-count");
        for (i, d) in [5u64, 1, 4, 2, 3].iter().enumerate() {
            dir(t.path(), &format!("spira-r{i}.results"), *d);
            file(t.path(), &format!("spira-r{i}.result"), *d);
            file(t.path(), &format!("spira-r{i}.abandoned"), *d);
        }
        let p = prune_rounds(t.path(), "spira", &[], &rounds(7, 50, 2), NOW);
        assert_eq!(
            p,
            Pruned {
                removed: 3,
                left: 0
            }
        );
        assert_eq!(
            names(t.path()),
            [
                "spira-r1.abandoned",
                "spira-r1.result",
                "spira-r1.results",
                "spira-r3.abandoned",
                "spira-r3.result",
                "spira-r3.results"
            ]
        );
    }

    #[test_id(t6njcob)]
    #[test]
    fn a_rounds_age_is_its_newest_member() {
        let t = testkit::TempDir::new("retention-newest-member");
        dir(t.path(), "spira-a.results", 9);
        file(t.path(), "spira-a.result", 1);
        file(t.path(), "spira-b.result", 2);
        let p = prune_rounds(t.path(), "spira", &[], &rounds(7, 50, 1), NOW);
        assert_eq!(
            p,
            Pruned {
                removed: 1,
                left: 0
            }
        );
        assert_eq!(names(t.path()), ["spira-a.result", "spira-a.results"]);
    }

    #[test_id(toezbwd)]
    #[test]
    fn an_over_age_round_goes_though_the_count_has_room() {
        let t = testkit::TempDir::new("retention-round-age");
        file(t.path(), "spira-old.result", 8);
        file(t.path(), "spira-new.result", 6);
        let p = prune_rounds(t.path(), "spira", &[], &rounds(7, 50, 100), NOW);
        assert_eq!(
            p,
            Pruned {
                removed: 1,
                left: 0
            }
        );
        assert_eq!(names(t.path()), ["spira-new.result"]);
    }

    #[test_id(tcaycow)]
    #[test]
    fn open_running_and_unretired_mender_rounds_stay_until_released() {
        let t = testkit::TempDir::new("retention-holds");
        for b in ["spira-open", "spira-run", "spira-mend"] {
            dir(t.path(), &format!("{b}.results"), 30);
        }
        file(t.path(), "spira-run.running", 30);
        file(t.path(), "spira-mend.mender-x", 30);
        let open = vec!["spira-open".to_string()];
        let r = rounds(7, 50, 0);
        let before = names(t.path());
        assert_eq!(
            prune_rounds(t.path(), "spira", &open, &r, NOW),
            Pruned::default()
        );
        assert_eq!(names(t.path()), before);

        file(t.path(), "spira-mend.mender-x.retired", 30);
        assert_eq!(
            prune_rounds(t.path(), "spira", &open, &r, NOW),
            Pruned {
                removed: 1,
                left: 0
            }
        );
        assert_eq!(
            names(t.path()),
            [
                "spira-open.results",
                "spira-run.results",
                "spira-run.running"
            ]
        );
    }

    #[test_id(tpxjrog)]
    #[test]
    fn repository_files_stay_and_another_registered_repos_old_rounds_go() {
        let t = testkit::TempDir::new("retention-repo-files");
        file(t.path(), "spira.unnamed-red", 30);
        file(t.path(), "pass-ledger-spira", 30);
        dir(t.path(), "cubby-old.results", 30);
        let s = scope("spira", &[("spira", Ok(&[])), ("cubby", Ok(&[]))]);
        prune_all_rounds(t.path(), &s, &rounds(7, 50, 0), NOW);
        assert_eq!(names(t.path()), ["pass-ledger-spira", "spira.unnamed-red"]);
    }

    fn scope(home: &str, repos: &[(&str, Result<&[&str], &str>)]) -> RoundsScope {
        RoundsScope {
            home: home.into(),
            repos: repos
                .iter()
                .map(|(r, open)| {
                    (
                        r.to_string(),
                        open.map(|o| o.iter().map(|s| s.to_string()).collect())
                            .map_err(str::to_string),
                    )
                })
                .collect(),
            writing: Vec::new(),
        }
    }

    fn todays_directory(d: &Path) {
        file(d, "spira-20261120T132018Z.result", 8);
        for n in [
            "result",
            "passed-deny-list",
            "spec-1-unit-tests.json",
            "mender-1-unit-tests",
            "mender-1-unit-tests.retired",
        ] {
            file(d, &format!("spira-full.{n}"), 8);
        }
        dir(d, "spira-full.results", 8);
        for (i, days) in [1u64, 2, 3].iter().enumerate() {
            file(d, &format!("spira-young{i}.result"), *days);
        }
        file(d, "spira-open.result", 1);
        file(d, "spira-run.running", 1);
        file(d, "cubby-20261020T000000Z.result", 30);
        dir(d, "cubby-20261020T000000Z.results", 30);
        file(d, "r-auto-1-1011T015214.result", 30);
        dir(d, "r-auto-1-1011T015214.results", 30);
        file(d, "100.result", 30);
        file(d, "100.test.out", 30);
        dir(d, "r-solo-x.results", 30);
        file(d, "pass-ledger-spira", 30);
        file(d, "spira.unnamed-red", 30);
        dir(d, "spira", 30);
    }

    fn swept(r: &RoundsReport, repo: &str) -> RoundsCount {
        r.repos
            .iter()
            .find(|(n, _)| n == repo)
            .unwrap()
            .1
            .clone()
            .unwrap()
    }

    #[test_id(tvszg7o)]
    #[test]
    fn one_sweep_bounds_every_registered_repo_and_removes_unregistered_rounds() {
        let t = testkit::TempDir::new("retention-sweep");
        todays_directory(t.path());
        let s = scope(
            "spira",
            &[("spira", Ok(&["spira-open"])), ("cubby", Ok(&["r-solo-x"]))],
        );
        let r = prune_all_rounds(t.path(), &s, &rounds(7, 50, 2), NOW);
        assert_eq!(
            names(t.path()),
            [
                "pass-ledger-spira",
                "r-solo-x.results",
                "spira",
                "spira-open.result",
                "spira-run.running",
                "spira-young0.result",
                "spira-young1.result",
                "spira.unnamed-red",
            ]
        );
        let spira = RoundsCount {
            removed: 3,
            entries: 8,
            within_bound: 2,
            open: 1,
            running: 1,
            ..Default::default()
        };
        assert_eq!(swept(&r, "spira"), spira);
        assert_eq!(
            swept(&r, "cubby"),
            RoundsCount {
                removed: 1,
                entries: 2,
                ..Default::default()
            }
        );
        assert_eq!(
            r.unregistered,
            Ok(RoundsCount {
                removed: 2,
                entries: 4,
                open: 1,
                ..Default::default()
            })
        );
    }

    #[test_id(t2qvu86)]
    #[test]
    fn a_registry_without_the_home_repo_removes_nothing_unregistered() {
        let t = testkit::TempDir::new("retention-sweep-no-home");
        file(t.path(), "cubby-a.result", 30);
        file(t.path(), "spira-a.result", 30);
        file(t.path(), "100.result", 30);
        let s = scope("spira", &[("cubby", Ok(&[]))]);
        let r = prune_all_rounds(t.path(), &s, &rounds(7, 50, 0), NOW);
        assert_eq!(names(t.path()), ["100.result", "spira-a.result"]);
        assert!(r
            .unregistered
            .unwrap_err()
            .contains("does not name the home repository spira"));
    }

    #[test_id(twwz7bz)]
    #[test]
    fn one_unreadable_repo_keeps_its_own_rounds_and_every_unregistered_one() {
        let t = testkit::TempDir::new("retention-sweep-unreadable");
        file(t.path(), "spira-a.result", 30);
        file(t.path(), "cubby-a.result", 30);
        file(t.path(), "100.result", 30);
        let s = scope("spira", &[("spira", Ok(&[])), ("cubby", Err("store down"))]);
        let r = prune_all_rounds(t.path(), &s, &rounds(7, 50, 0), NOW);
        assert_eq!(names(t.path()), ["100.result", "cubby-a.result"]);
        assert_eq!(swept(&r, "spira").removed, 1);
        assert!(r
            .repos
            .iter()
            .any(|(n, o)| n == "cubby" && o.as_ref().is_err_and(|e| e.contains("store down"))));
        assert!(r.unregistered.unwrap_err().contains("cubby"));
    }

    #[test_id(t7m0yjr)]
    #[test]
    fn a_batch_open_anywhere_or_being_written_stays_in_every_group() {
        let t = testkit::TempDir::new("retention-sweep-union");
        file(t.path(), "spira-named-by-cubby.result", 30);
        file(t.path(), "hand-writing.result", 30);
        let mut s = scope(
            "spira",
            &[("spira", Ok(&[])), ("cubby", Ok(&["spira-named-by-cubby"]))],
        );
        s.writing.push("hand-writing".into());
        let r = prune_all_rounds(t.path(), &s, &rounds(7, 50, 0), NOW);
        assert_eq!(
            names(t.path()),
            ["hand-writing.result", "spira-named-by-cubby.result"]
        );
        assert_eq!(swept(&r, "spira").open, 1);
        assert_eq!(r.unregistered.unwrap().open, 1);
    }

    #[test_id(tvcf39q)]
    #[test]
    fn a_name_belongs_to_the_longest_registered_repo_that_prefixes_it() {
        let t = testkit::TempDir::new("retention-sweep-longest");
        file(t.path(), "swu-cube.unnamed-red", 30);
        file(t.path(), "swu-cube-a.result", 30);
        let s = scope("swu", &[("swu", Ok(&[])), ("swu-cube", Ok(&[]))]);
        let r = prune_all_rounds(t.path(), &s, &rounds(7, 50, 0), NOW);
        assert_eq!(names(t.path()), ["swu-cube.unnamed-red"]);
        assert_eq!(
            (swept(&r, "swu").removed, swept(&r, "swu-cube").removed),
            (0, 1)
        );
    }

    #[test_id(tehkjhf)]
    #[test]
    fn the_per_call_max_binds_each_group_and_the_rest_is_counted() {
        let t = testkit::TempDir::new("retention-sweep-max");
        for n in ["spira-a", "spira-b", "100", "101", "spira-m"] {
            file(t.path(), &format!("{n}.result"), 30);
        }
        file(t.path(), "spira-m.mender-1-x", 30);
        let s = scope("spira", &[("spira", Ok(&[]))]);
        let r = prune_all_rounds(t.path(), &s, &rounds(7, 1, 0), NOW);
        assert_eq!(
            swept(&r, "spira"),
            RoundsCount {
                removed: 1,
                entries: 1,
                over_max: 1,
                mender: 1,
                ..Default::default()
            }
        );
        assert_eq!(
            r.unregistered,
            Ok(RoundsCount {
                removed: 1,
                entries: 1,
                over_max: 1,
                ..Default::default()
            })
        );
    }

    #[test_id(td23ce0)]
    #[test]
    fn every_group_gets_one_line_even_when_nothing_went() {
        let t = testkit::TempDir::new("retention-sweep-lines");
        let s = scope("spira", &[("spira", Ok(&[])), ("cubby", Err("store down"))]);
        let retention = rounds(7, 50, 2);
        let lines = prune_all_rounds(t.path(), &s, &retention, NOW).lines(&retention);
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert_eq!(
            lines[1],
            "rounds spira: removed 0 rounds (0 entries); kept 0 within bound (newest 2, 7d), 0 open, 0 running, 0 unretired mender, 0 removal failed, 0 over the per-call max of 50"
        );
        assert!(
            lines[0].starts_with("rounds cubby: nothing removed: ")
                && lines[0].contains("store down"),
            "{lines:?}"
        );
        assert!(
            lines[2].starts_with("rounds (unregistered): nothing removed: "),
            "{lines:?}"
        );
    }

    #[test_id(tqpbqsz)]
    #[test]
    fn the_scope_names_every_registered_repo_and_asks_each_for_its_open_rounds() {
        let env = [("SPIRA_HOME_REPO".to_string(), "spira".to_string())].into();
        let reg = crate::repos::Registry::new(
            Some("spira | a | push\ncubby | b | push\ncubby | b | push\n"),
            &env,
            Path::new("harness"),
        );
        let mut asked = Vec::new();
        let s = RoundsScope::read(&reg, &mut |r| {
            asked.push(r.to_string());
            Ok(vec![format!("{r}-open")])
        });
        assert_eq!(asked, ["cubby", "spira"]);
        assert_eq!(s.home, "spira");
        assert_eq!(s.repos["cubby"], Ok(vec!["cubby-open".to_string()]));
        let unmapped = RoundsScope::read(
            &crate::repos::Registry::new(None, &env, Path::new("harness")),
            &mut |_| Ok(Vec::new()),
        );
        assert!(unmapped.repos.is_empty());
    }

    #[test_id(tpp3oq5)]
    #[test]
    fn one_rounds_prune_removes_at_most_max_rounds_oldest_first() {
        let t = testkit::TempDir::new("retention-round-max");
        for (i, d) in [20u64, 10, 12, 9, 15].iter().enumerate() {
            dir(t.path(), &format!("spira-e{i}.results"), *d);
            file(t.path(), &format!("spira-e{i}.result"), *d);
        }
        let p = prune_rounds(t.path(), "spira", &[], &rounds(7, 2, 100), NOW);
        assert_eq!(
            p,
            Pruned {
                removed: 2,
                left: 3
            }
        );
        assert_eq!(names(t.path()).len(), 6);
        assert!(
            !t.path().join("spira-e0.result").exists()
                && !t.path().join("spira-e4.result").exists()
        );
    }

    #[test_id(ttm7s8o)]
    #[test]
    fn each_retention_field_is_read_from_its_own_key() {
        let declared = [
            ("SPIRA_RESULTS_KEEP_DAYS", "3"),
            ("SPIRA_RESULTS_PRUNE_MAX", "4"),
            ("SPIRA_ROUNDS_KEEP", "5"),
        ];
        let cfg = |key: &str| {
            declared
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.to_string())
                .ok_or_else(|| format!("{key} undeclared"))
        };
        assert_eq!(Retention::read(&cfg), Ok(rounds(3, 4, 5)));
        let without = |key: &str| {
            if key == "SPIRA_ROUNDS_KEEP" {
                Err(format!("{key} undeclared"))
            } else {
                cfg(key)
            }
        };
        assert_eq!(
            Retention::read(&without),
            Err("SPIRA_ROUNDS_KEEP undeclared".to_string())
        );
    }

    #[test_id(t3hv5p0)]
    #[test]
    fn a_round_that_cannot_be_fully_removed_keeps_its_retired_sibling_and_goes_later() {
        use std::os::unix::fs::PermissionsExt;
        let t = testkit::TempDir::new("retention-partial");
        let stuck = t.path().join("spira-a.results").join("sealed");
        fs::create_dir_all(&stuck).unwrap();
        fs::write(stuck.join("out"), "x").unwrap();
        file(t.path(), "spira-a.mender-x.retired", 30);
        file(t.path(), "spira-a.mender-x", 30);
        let mode = |m| fs::set_permissions(&stuck, fs::Permissions::from_mode(m)).unwrap();
        mode(0o500);
        let first = prune_rounds(t.path(), "spira", &[], &rounds(7, 50, 0), NOW);
        let retired_kept = t.path().join("spira-a.mender-x.retired").exists();
        mode(0o700);
        assert_eq!(
            first,
            Pruned {
                removed: 0,
                left: 1
            }
        );
        assert!(retired_kept);
        assert_eq!(
            prune_rounds(t.path(), "spira", &[], &rounds(7, 50, 0), NOW),
            Pruned {
                removed: 1,
                left: 0
            }
        );
        assert!(names(t.path()).is_empty());
    }

    #[test_id(ta6zo58)]
    #[test]
    fn a_missing_rounds_dir_returns_zeros() {
        let t = testkit::TempDir::new("retention-rounds-missing");
        assert_eq!(
            prune_rounds(
                &t.path().join("nope"),
                "spira",
                &[],
                &rounds(7, 50, 100),
                NOW
            ),
            Pruned::default()
        );
    }

    #[test_id(t7ck0ar)]
    #[test]
    fn a_missing_dir_returns_zeros() {
        let t = testkit::TempDir::new("retention-missing");
        assert_eq!(
            prune(&t.path().join("nope"), 7, 50, NOW, &none),
            Pruned::default()
        );
    }
}
