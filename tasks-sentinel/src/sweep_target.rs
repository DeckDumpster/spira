//! The program's side of `sweep.target`: the reads and removals its requests ask for, over
//! `testenv`'s reaper. What the task decides is `deciders::sweep_target`, which owns the names
//! and the wire types used here.

pub use deciders::sweep_target::{
    Candidate, ForeignRun, HandTarget, Removal, Snapshot, NAME, OBSERVE, REMOVE_FOREIGN_RUN,
    REMOVE_HAND_TARGET, REMOVE_TARGET, STALE_RUN_AGE_SECS,
};

const GIB: u64 = 1 << 30;

fn pinned_u64(key: &str) -> Result<u64, String> {
    let v = spira_config::process::cfg(key)?;
    v.trim()
        .parse()
        .map_err(|_| format!("{key} must be a non-negative integer, got {v:?}"))
}

/// The snapshot: free space under `$SPIRA_RUN/worktree` by `statvfs`, and, only when it is
/// below the floor, the candidates with their idle age, busy-ness and size; the stale foreign
/// runs every tick. An idle tick above the floor walks no target at all.
pub fn observe(run: &std::path::Path) -> Result<String, String> {
    observe_in(
        run,
        pinned_u64("SPIRA_REAP_DISK_FLOOR_GIB")? * GIB,
        pinned_u64("SPIRA_REAP_IDLE_SECS")?,
        &hand_roots()?,
        pinned_u64("SPIRA_HAND_TARGET_IDLE_SECS")?,
    )
}

pub fn observe_in(
    run: &std::path::Path,
    floor_bytes: u64,
    idle_secs_min: u64,
    hand_roots: &[std::path::PathBuf],
    hand_idle_secs: u64,
) -> Result<String, String> {
    let worktrees = run.join("worktree");
    let free_bytes = testenv::reap::free_bytes(&worktrees);
    let mut candidates = vec![];
    if free_bytes.is_some_and(|f| f < floor_bytes) {
        for (id, dir, t) in testenv::reap::candidates(&worktrees) {
            let Some(idle_secs) = testenv::reap::idle_age_secs(&dir) else {
                continue;
            };
            let busy = idle_secs >= idle_secs_min && hel::reap::holder_alive(run, &id);
            candidates.push(Candidate {
                id,
                target: t.display().to_string(),
                idle_secs,
                busy,
                bytes: testenv::reap::size_of(&t),
            });
        }
    }
    let stale_age = std::time::Duration::from_secs(STALE_RUN_AGE_SECS);
    let foreign_stale = testenv::foreign::run_dirs(&run.join("foreign-cache"))
        .into_iter()
        .filter(|(_, age)| testenv::foreign::is_stale(*age, stale_age, false))
        .map(|(path, age)| ForeignRun {
            busy: cache_locked(&path),
            bytes: testenv::reap::size_of(&path),
            age_secs: age.map_or(0, |a| a.as_secs()),
            path: path.display().to_string(),
        })
        .collect();
    let hand_stale = observe_hand(hand_roots, std::time::SystemTime::now(), hand_idle_secs);
    let next_stale_in_secs =
        next_stale_in_secs(run, &candidates, idle_secs_min, hand_roots, hand_idle_secs);
    serde_json::to_string(&Snapshot {
        free_bytes,
        floor_bytes,
        idle_secs_min,
        candidates,
        foreign_stale,
        hand_stale,
        next_stale_in_secs,
    })
    .map_err(|e| e.to_string())
}

/// Seconds, rounded up, until the soonest thing that is not stale yet is.
fn next_stale_in_secs(
    run: &std::path::Path,
    candidates: &[Candidate],
    idle_secs_min: u64,
    hand_roots: &[std::path::PathBuf],
    hand_idle_secs: u64,
) -> Option<u64> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let foreign = testenv::foreign::run_dirs(&run.join("foreign-cache"))
        .into_iter()
        .filter_map(|(_, age)| age)
        .filter_map(|a| STALE_RUN_AGE_SECS.checked_sub(a.as_secs()));
    let hand = testenv::hand::candidates(hand_roots)
        .into_iter()
        .filter_map(|t| testenv::hand::written_at(&t.path))
        .filter_map(|w| (w + hand_idle_secs).checked_sub(now));
    let idle = candidates
        .iter()
        .filter_map(|c| idle_secs_min.checked_sub(c.idle_secs));
    foreign
        .chain(hand)
        .chain(idle)
        .filter(|s| *s > 0)
        .min()
        .map(|s| s + 1)
}

/// Remove one idle target, re-checking at run time that it is neither busy nor younger than
/// the threshold. Answers the bytes freed.
pub fn remove_target(input: &str) -> Result<String, String> {
    remove_target_in(
        std::path::Path::new(&spira_config::process::cfg("SPIRA_RUN")?),
        input,
    )
}

pub fn remove_target_in(run: &std::path::Path, input: &str) -> Result<String, String> {
    let r: Removal =
        serde_json::from_str(input).map_err(|e| format!("{REMOVE_TARGET}: bad input: {e}"))?;
    let t = std::path::Path::new(&r.candidate.target);
    let dir = t
        .parent()
        .ok_or_else(|| format!("{REMOVE_TARGET}: {} has no worktree", t.display()))?;
    match testenv::reap::idle_age_secs(dir) {
        Some(a) if a >= r.idle_secs_min => {}
        _ => {
            return Err(format!(
                "{REMOVE_TARGET}: {} is no longer idle — refused",
                dir.display()
            ))
        }
    }
    let id = dir
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(testenv::reap::worktree_id)
        .ok_or_else(|| {
            format!(
                "{REMOVE_TARGET}: {} is no bead worktree — refused",
                dir.display()
            )
        })?;
    if hel::reap::holder_alive(run, id) {
        return Err(format!(
            "{REMOVE_TARGET}: {} is busy — refused",
            dir.display()
        ));
    }
    testenv::reap::remove_target(t).map(|n| n.to_string())
}

/// Remove one stale foreign run, re-checking that it is still stale and unbusy. Answers the
/// bytes freed.
pub fn remove_foreign_run(input: &str) -> Result<String, String> {
    let r: ForeignRun =
        serde_json::from_str(input).map_err(|e| format!("{REMOVE_FOREIGN_RUN}: bad input: {e}"))?;
    let path = std::path::Path::new(&r.path);
    if !path.exists() {
        return Ok("0".into());
    }
    let age = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok());
    let lock =
        cache_dir(path).and_then(|d| spira_config::foreign_cache::try_flock(d, libc::LOCK_EX));
    if lock.is_none()
        || !testenv::foreign::is_stale(
            age,
            std::time::Duration::from_secs(STALE_RUN_AGE_SECS),
            false,
        )
    {
        return Err(format!(
            "{REMOVE_FOREIGN_RUN}: {} is busy or young — refused",
            path.display()
        ));
    }
    let bytes = testenv::reap::size_of(path);
    let removed = testenv::runtime::declared_tree_remover()
        .map_err(|e| format!("{REMOVE_FOREIGN_RUN}: {e}"))?;
    if removed(path) {
        Ok(bytes.to_string())
    } else {
        Err(format!(
            "{REMOVE_FOREIGN_RUN}: {} could not be removed",
            path.display()
        ))
    }
}

/// A run directory is `<cache dir>/runs/<name>`.
fn cache_dir(run: &std::path::Path) -> Option<&std::path::Path> {
    run.parent()?.parent()
}

/// Busy while any run of the repository holds the cache lock shared; an unreadable lock is busy.
fn cache_locked(run: &std::path::Path) -> bool {
    cache_dir(run)
        .is_none_or(|d| spira_config::foreign_cache::try_flock(d, libc::LOCK_EX).is_none())
}

fn hand_roots() -> Result<Vec<std::path::PathBuf>, String> {
    Ok(spira_config::process::cfg("SPIRA_HAND_TARGET_ROOTS")?
        .split_whitespace()
        .map(std::path::PathBuf::from)
        .collect())
}

/// Every target under `roots` unwritten for `idle_secs`, sized.
pub fn observe_hand(
    roots: &[std::path::PathBuf],
    now: std::time::SystemTime,
    idle_secs: u64,
) -> Vec<HandTarget> {
    testenv::hand::candidates(roots)
        .into_iter()
        .filter_map(|t| {
            let written_at = testenv::hand::stale_written_at(&t.path, now, idle_secs)?;
            Some(HandTarget {
                bytes: testenv::reap::size_of(&t.path),
                path: t.path.display().to_string(),
                guard: t.guard.display().to_string(),
                written_at,
            })
        })
        .collect()
}

/// Remove one hand-built target, re-checking at run time that it is still unwritten past the
/// threshold and under a configured root. Answers the bytes freed.
pub fn remove_hand_target(input: &str) -> Result<String, String> {
    remove_hand(
        input,
        &hand_roots()?,
        std::time::SystemTime::now(),
        pinned_u64("SPIRA_HAND_TARGET_IDLE_SECS")?,
    )
}

pub fn remove_hand(
    input: &str,
    roots: &[std::path::PathBuf],
    now: std::time::SystemTime,
    idle_secs: u64,
) -> Result<String, String> {
    let h: HandTarget =
        serde_json::from_str(input).map_err(|e| format!("{REMOVE_HAND_TARGET}: bad input: {e}"))?;
    let t = testenv::hand::candidates(roots)
        .into_iter()
        .find(|t| t.path.as_os_str() == h.path.as_str())
        .ok_or_else(|| {
            format!(
                "{REMOVE_HAND_TARGET}: {} is under no configured root — refused",
                h.path
            )
        })?;
    if testenv::hand::stale_written_at(&t.path, now, idle_secs).is_none() {
        return Err(format!(
            "{REMOVE_HAND_TARGET}: {} was written within the threshold — refused",
            h.path
        ));
    }
    testenv::reap::remove_target(&t.path).map(|n| n.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use deciders::sweep_target as decider;

    #[test_id(t89u8j9)]
    #[test]
    fn the_deciders_copies_of_the_staleness_and_reaping_rules_agree_with_testenvs() {
        for age in [None, Some(0), Some(3_599), Some(3_600), Some(9_000)] {
            for busy in [false, true] {
                assert_eq!(
                    decider::is_stale(age, 3_600, busy),
                    testenv::foreign::is_stale(
                        age.map(std::time::Duration::from_secs),
                        std::time::Duration::from_secs(3_600),
                        busy
                    ),
                    "{age:?} {busy}"
                );
            }
        }
        let ours: Vec<Candidate> = [
            ("b", 90, false, 4),
            ("a", 90, false, 4),
            ("c", 10, false, 9),
            ("d", 99, true, 9),
            ("e", 50, false, 1),
        ]
        .into_iter()
        .map(|(id, idle_secs, busy, bytes)| Candidate {
            id: id.into(),
            target: String::new(),
            idle_secs,
            busy,
            bytes,
        })
        .collect();
        let theirs: Vec<testenv::reap::IdleTarget> = ours
            .iter()
            .map(|c| testenv::reap::IdleTarget {
                id: c.id.clone(),
                idle_secs: c.idle_secs,
                busy: c.busy,
                bytes: c.bytes,
            })
            .collect();
        for min in [0, 50, 91] {
            for deficit in [0, 1, 5, 9, 100] {
                assert_eq!(
                    decider::pick_idle(&ours, min, deficit),
                    testenv::reap::pick_idle(&theirs, min, Some(deficit)),
                    "{min} {deficit}"
                );
            }
        }
    }
}
