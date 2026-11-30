//! Age-bounded pruning of a results folder, run by the tools that write into it.

use std::collections::BTreeMap;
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

    /// [`prune_rounds`] under this retention, with the one stderr line when something went.
    pub fn prune_rounds(&self, tool: &str, dir: &Path, repo: &str, open: &[String], now: u64) -> Pruned {
        let p = prune_rounds(dir, repo, open, self, now);
        if p.removed > 0 {
            eprintln!(
                "{tool}: pruned {} rounds older than {}d or beyond the newest {} from {} ({} left)",
                p.removed,
                self.keep_days,
                self.rounds_keep,
                dir.display(),
                p.left
            );
        }
        p
    }
}

fn mtime(p: &Path) -> Option<u64> {
    fs::symlink_metadata(p).ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
}

/// The newest mtime of the entry and of its direct children.
fn age_stamp(p: &Path) -> Option<u64> {
    let own = mtime(p)?;
    let kids = fs::read_dir(p).into_iter().flatten().flatten().filter_map(|e| mtime(&e.path()));
    Some(kids.fold(own, u64::max))
}

/// Removes up to `max` entries of `dir`, oldest first, whose newest mtime is more than
/// `keep_days` days before `now` and whose name `keep` does not claim. A failed removal is
/// skipped; the entry stays among `left`.
pub fn prune(dir: &Path, keep_days: u32, max: usize, now: u64, keep: &dyn Fn(&str) -> bool) -> Pruned {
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
    if p.is_dir() && !p.is_symlink() { fs::remove_dir_all(p).is_ok() } else { fs::remove_file(p).is_ok() }
}

/// Each entry's name and path.
type Members = Vec<(String, PathBuf)>;

/// Whether a round's files still have a reader: a leg to reap, or a mender bead to retire.
fn held(members: &[(String, PathBuf)]) -> bool {
    let has = |wanted: &str| members.iter().any(|(n, _)| n == wanted);
    members.iter().any(|(name, _)| {
        let Some(tail) = name.find('.').map(|dot| &name[dot..]) else {
            return false;
        };
        tail == ".running" || (tail.starts_with(".mender-") && !tail.ends_with(".retired") && !has(&format!("{name}.retired")))
    })
}

/// Removes `repo`'s closed rounds from `dir`: every entry named `<batch>.<suffix>`, together,
/// for each batch beyond the newest `rounds_keep` or older than `keep_days`; at most `max`
/// rounds, oldest first. A batch in `open` or [`held`] is neither removed nor counted.
pub fn prune_rounds(dir: &Path, repo: &str, open: &[String], retention: &Retention, now: u64) -> Pruned {
    let Ok(rd) = fs::read_dir(dir) else {
        return Pruned::default();
    };
    let owned = [format!("{repo}-"), format!("{repo}/")];
    let mut rounds: BTreeMap<String, Members> = BTreeMap::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some((prefix, _)) = name.split_once('.') else {
            continue;
        };
        let batch = prefix.replace("%2F", "/");
        if owned.iter().any(|o| batch.starts_with(o)) && !open.contains(&batch) {
            rounds.entry(batch).or_default().push((name, e.path()));
        }
    }
    let mut closed: Vec<(u64, String, Members)> = rounds
        .into_iter()
        .filter(|(_, members)| !held(members))
        .filter_map(|(batch, members)| members.iter().filter_map(|(_, p)| age_stamp(p)).max().map(|t| (t, batch, members)))
        .collect();
    closed.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let cutoff = now.saturating_sub(u64::from(retention.keep_days) * 86400);
    let surplus = closed.len().saturating_sub(retention.rounds_keep);
    let mut out = Pruned::default();
    for (i, (stamp, _, mut members)) in closed.into_iter().enumerate() {
        if i >= surplus && stamp >= cutoff {
            continue;
        }
        // `.retired` goes last, and only once the rest went: a marker left alone holds its round.
        members.sort_by_key(|(name, _)| name.ends_with(".retired"));
        if out.removed < retention.max && members.iter().all(|(_, p)| remove(p)) {
            out.removed += 1;
        } else {
            out.left += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const NOW: u64 = 2_000_000_000;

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
        assert_eq!(prune(t.path(), 7, 50, NOW, &none), Pruned { removed: 1, left: 0 });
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
        assert_eq!(p, Pruned { removed: 1, left: 0 });
        assert!(t.path().join("live").exists() && !t.path().join("shut").exists());
    }

    #[test_id(t1bj1fv)]
    #[test]
    fn one_call_removes_at_most_max_oldest_first() {
        let t = testkit::TempDir::new("retention-max");
        for (i, d) in [20u64, 10, 12, 9, 15].iter().enumerate() {
            file(t.path(), &format!("e{i}"), *d);
        }
        assert_eq!(prune(t.path(), 7, 2, NOW, &none), Pruned { removed: 2, left: 3 });
        assert!(!t.path().join("e0").exists() && !t.path().join("e4").exists());
        assert!(t.path().join("e1").exists());
    }

    fn dir(root: &Path, name: &str, days: u64) {
        let p = root.join(name);
        fs::create_dir(&p).unwrap();
        stamp(&p, days);
    }

    fn rounds(keep_days: u32, max: usize, rounds_keep: usize) -> Retention {
        Retention { keep_days, max, rounds_keep }
    }

    fn names(d: &Path) -> Vec<String> {
        let mut n: Vec<String> = fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        n.sort();
        n
    }

    #[test_id(t947rdk)]
    #[test]
    fn a_rounds_prune_claims_only_own_repo_rounds_outside_the_open_set() {
        let t = testkit::TempDir::new("retention-own");
        for n in ["spira-old.results", "spira%2Fold.results", "spira-open.results", "spira%2Fb2.results"] {
            dir(t.path(), n, 8);
        }
        for n in ["spira-old.result", "spira-open.result"] {
            file(t.path(), n, 8);
        }
        let open = vec!["spira-open".to_string(), "spira/b2".to_string()];
        let p = prune_rounds(t.path(), "spira", &open, &rounds(7, 50, 100), NOW);
        assert_eq!(p, Pruned { removed: 2, left: 0 });
        assert_eq!(names(t.path()), ["spira%2Fb2.results", "spira-open.result", "spira-open.results"]);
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
        assert_eq!(p, Pruned { removed: 3, left: 0 });
        assert_eq!(
            names(t.path()),
            ["spira-r1.abandoned", "spira-r1.result", "spira-r1.results", "spira-r3.abandoned", "spira-r3.result", "spira-r3.results"]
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
        assert_eq!(p, Pruned { removed: 1, left: 0 });
        assert_eq!(names(t.path()), ["spira-a.result", "spira-a.results"]);
    }

    #[test_id(toezbwd)]
    #[test]
    fn an_over_age_round_goes_though_the_count_has_room() {
        let t = testkit::TempDir::new("retention-round-age");
        file(t.path(), "spira-old.result", 8);
        file(t.path(), "spira-new.result", 6);
        let p = prune_rounds(t.path(), "spira", &[], &rounds(7, 50, 100), NOW);
        assert_eq!(p, Pruned { removed: 1, left: 0 });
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
        assert_eq!(prune_rounds(t.path(), "spira", &open, &r, NOW), Pruned::default());
        assert_eq!(names(t.path()), before);

        file(t.path(), "spira-mend.mender-x.retired", 30);
        assert_eq!(prune_rounds(t.path(), "spira", &open, &r, NOW), Pruned { removed: 1, left: 0 });
        assert_eq!(names(t.path()), ["spira-open.results", "spira-run.results", "spira-run.running"]);
    }

    #[test_id(tpxjrog)]
    #[test]
    fn repository_files_and_other_repos_rounds_stay() {
        let t = testkit::TempDir::new("retention-repo-files");
        file(t.path(), "spira.unnamed-red", 30);
        file(t.path(), "pass-ledger-spira", 30);
        dir(t.path(), "cubby-old.results", 30);
        let before = names(t.path());
        assert_eq!(prune_rounds(t.path(), "spira", &[], &rounds(7, 50, 0), NOW), Pruned::default());
        assert_eq!(names(t.path()), before);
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
        assert_eq!(p, Pruned { removed: 2, left: 3 });
        assert_eq!(names(t.path()).len(), 6);
        assert!(!t.path().join("spira-e0.result").exists() && !t.path().join("spira-e4.result").exists());
    }

    #[test_id(ttm7s8o)]
    #[test]
    fn each_retention_field_is_read_from_its_own_key() {
        let declared = [("SPIRA_RESULTS_KEEP_DAYS", "3"), ("SPIRA_RESULTS_PRUNE_MAX", "4"), ("SPIRA_ROUNDS_KEEP", "5")];
        let cfg = |key: &str| declared.iter().find(|(k, _)| *k == key).map(|(_, v)| v.to_string()).ok_or_else(|| format!("{key} undeclared"));
        assert_eq!(Retention::read(&cfg), Ok(rounds(3, 4, 5)));
        let without = |key: &str| if key == "SPIRA_ROUNDS_KEEP" { Err(format!("{key} undeclared")) } else { cfg(key) };
        assert_eq!(Retention::read(&without), Err("SPIRA_ROUNDS_KEEP undeclared".to_string()));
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
        assert_eq!(first, Pruned { removed: 0, left: 1 });
        assert!(retired_kept);
        assert_eq!(prune_rounds(t.path(), "spira", &[], &rounds(7, 50, 0), NOW), Pruned { removed: 1, left: 0 });
        assert!(names(t.path()).is_empty());
    }

    #[test_id(ta6zo58)]
    #[test]
    fn a_missing_rounds_dir_returns_zeros() {
        let t = testkit::TempDir::new("retention-rounds-missing");
        assert_eq!(prune_rounds(&t.path().join("nope"), "spira", &[], &rounds(7, 50, 100), NOW), Pruned::default());
    }

    #[test_id(t7ck0ar)]
    #[test]
    fn a_missing_dir_returns_zeros() {
        let t = testkit::TempDir::new("retention-missing");
        assert_eq!(prune(&t.path().join("nope"), 7, 50, NOW, &none), Pruned::default());
    }
}
