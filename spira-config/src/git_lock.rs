//! A git command that fails on a dead writer's lock file: find the lock in git's message, and
//! remove it only when it is older than the bound. Git records no pid in a lock, so age is the
//! only evidence the harness acts on.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, PartialEq, Eq)]
pub enum Cleared {
    Removed { age: Duration },
    Young { age: Duration },
    Gone,
}

/// The `….lock` path in git's `Unable to create '<path>': File exists.`
pub fn lock_in(stderr: &str) -> Option<PathBuf> {
    let rest = &stderr[stderr.find("Unable to create '")? + "Unable to create '".len()..];
    let (path, tail) = rest.split_once('\'')?;
    (tail.starts_with(": File exists") && path.ends_with(".lock")).then(|| PathBuf::from(path))
}

pub fn clear_if_stale(lock: &Path, stale: Duration, now: SystemTime) -> io::Result<Cleared> {
    let modified = match std::fs::metadata(lock) {
        Ok(m) => m.modified()?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Cleared::Gone),
        Err(e) => return Err(e),
    };
    let age = now.duration_since(modified).unwrap_or_default();
    if age < stale {
        return Ok(Cleared::Young { age });
    }
    match std::fs::remove_file(lock) {
        Ok(()) => Ok(Cleared::Removed { age }),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Cleared::Gone),
        Err(e) => Err(e),
    }
}

/// When `stderr` names a stale lock, remove it and return the `landing.log` line that records
/// it; the caller runs its command once more. `None` leaves the original failure standing:
/// `stale_secs` of 0 (recovery off), no lock named, a young lock, or a removal that failed.
pub fn recover(stderr: &str, repo: &Path, stale_secs: u64, now: SystemTime) -> Option<String> {
    if stale_secs == 0 {
        return None;
    }
    let lock = lock_in(stderr)?;
    match clear_if_stale(&lock, Duration::from_secs(stale_secs), now) {
        Ok(Cleared::Removed { age }) => Some(format!(
            "GIT_LOCK_CLEARED {} repo={} lock={} age_s={}",
            now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(),
            repo.display(),
            lock.display(),
            age.as_secs()
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    const REF: &str = "error: cannot lock ref 'refs/remotes/origin/main': Unable to create 'r/.git/refs/remotes/origin/main.lock': File exists.\n\nAnother git process seems to be running in this repository, e.g.\n";
    const INDEX: &str = "fatal: Unable to create 'r/.git/index.lock': File exists.\n\nAnother git process seems to be running";

    #[test_id(txbe0cy)]
    #[test]
    fn lock_in_reads_a_ref_lock_and_an_index_lock_from_gits_line() {
        assert_eq!(
            lock_in(REF),
            Some(PathBuf::from("r/.git/refs/remotes/origin/main.lock"))
        );
        assert_eq!(lock_in(INDEX), Some(PathBuf::from("r/.git/index.lock")));
    }

    #[test_id(t7r5dcb)]
    #[test]
    fn lock_in_is_none_for_a_failure_that_names_no_lock() {
        assert_eq!(lock_in("fatal: couldn't find remote ref main"), None);
        assert_eq!(
            lock_in("fatal: Unable to create 'r/x.txt': File exists."),
            None
        );
    }

    fn lock_aged(dir: &Path, age: Duration, now: SystemTime) -> PathBuf {
        let p = dir.join("x.lock");
        File::create(&p).unwrap().set_modified(now - age).unwrap();
        p
    }

    #[test_id(t97f4zs)]
    #[test]
    fn a_lock_twice_the_bound_old_is_removed() {
        let dir = testkit::TempDir::new("git-lock-old");
        let (now, bound) = (SystemTime::now(), Duration::from_secs(600));
        let p = lock_aged(dir.path(), bound * 2, now);
        assert_eq!(
            clear_if_stale(&p, bound, now).unwrap(),
            Cleared::Removed { age: bound * 2 }
        );
        assert!(!p.exists());
    }

    #[test_id(taf5au6)]
    #[test]
    fn a_young_lock_stays_and_a_missing_one_is_gone() {
        let dir = testkit::TempDir::new("git-lock-young");
        let (now, bound) = (SystemTime::now(), Duration::from_secs(600));
        let p = lock_aged(dir.path(), Duration::from_secs(5), now);
        assert_eq!(
            clear_if_stale(&p, bound, now).unwrap(),
            Cleared::Young {
                age: Duration::from_secs(5)
            }
        );
        assert!(p.exists());
        std::fs::remove_file(&p).unwrap();
        assert_eq!(clear_if_stale(&p, bound, now).unwrap(), Cleared::Gone);
    }

    #[test_id(t5ac1s3)]
    #[test]
    fn recover_returns_the_log_line_only_for_a_stale_lock_and_not_when_off() {
        let dir = testkit::TempDir::new("git-lock-recover");
        let now = SystemTime::now();
        let p = lock_aged(dir.path(), Duration::from_secs(1200), now);
        let err = format!("fatal: Unable to create '{}': File exists.", p.display());
        assert_eq!(recover(&err, Path::new("r"), 0, now), None);
        assert!(p.exists());
        let line = recover(&err, Path::new("r"), 600, now).unwrap();
        assert!(
            line.starts_with("GIT_LOCK_CLEARED ")
                && line.contains(&format!("lock={}", p.display()))
                && line.ends_with("age_s=1200"),
            "{line}"
        );
        assert!(!p.exists());
    }
}
