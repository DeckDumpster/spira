//! When each sign-in was last given a session of a rune, kept in the run directory so it outlives
//! the scheduler and an activation.
//!
//! A pick only holds its sign-in, under the lock every pick of the rune takes: a dwarf picking at
//! the same moment sees it, and a hold whose process ends without a session moves no turn.

use crate::builder_load::alive;
use std::collections::BTreeMap;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Turns {
    /// Sessions given so far: the order turns are compared by.
    count: u64,
    given: BTreeMap<String, u64>,
    /// Picks not yet given a session, oldest first: the picking process and its sign-in.
    held: Vec<(u32, String)>,
}

impl Turns {
    /// How recently `entry` had its turn, higher being later; `None` when it never has. Another
    /// process's hold is later than any session given; `me`'s own holds count for nothing.
    pub fn last(&self, entry: &str, me: Option<u32>) -> Option<u64> {
        self.held
            .iter()
            .rposition(|(pid, e)| Some(*pid) != me && e == entry)
            .map(|i| self.count + 1 + i as u64)
            .or_else(|| self.given.get(entry).copied())
    }

    /// The other processes about to start a session on `entry`.
    pub fn holders<'a>(
        &'a self,
        entry: &'a str,
        me: Option<u32>,
    ) -> impl Iterator<Item = u32> + 'a {
        self.held
            .iter()
            .filter(move |(pid, e)| Some(*pid) != me && e == entry)
            .map(|(pid, _)| *pid)
    }

    pub fn hold(&mut self, me: u32, entry: &str) {
        self.held.push((me, entry.to_string()));
    }

    /// `me` starts its session on `entry`, or on no listed sign-in: its holds are over.
    fn give(&mut self, me: u32, entry: Option<&str>) {
        self.held.retain(|(pid, _)| *pid != me);
        if let Some(entry) = entry {
            self.count += 1;
            self.given.insert(entry.to_string(), self.count);
        }
    }
}

fn file(run: &Path, rune: &str) -> PathBuf {
    run.join("account-turns.d").join(rune)
}

/// The rune's turns as they stand, without the holds of processes that have ended.
pub fn read(run: &Path, rune: &str) -> Turns {
    let mut turns: Turns = std::fs::read(file(run, rune))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    turns.held.retain(|(pid, _)| alive(&pid.to_string()));
    turns
}

/// Reads, changes and writes the rune's turns with no other process between.
pub fn locked<T>(run: &Path, rune: &str, f: impl FnOnce(&mut Turns) -> T) -> T {
    let path = file(run, rune);
    let _ = std::fs::create_dir_all(path.parent().expect("has a parent"));
    let lock = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_file_name(format!(".{rune}.lock")));
    if let Ok(l) = &lock {
        // SAFETY: flock on a descriptor this function owns; closing it unlocks.
        unsafe { libc::flock(l.as_raw_fd(), libc::LOCK_EX) };
    }
    let mut turns = read(run, rune);
    let out = f(&mut turns);
    let tmp = path.with_file_name(format!(".{rune}.tmp"));
    if std::fs::write(&tmp, serde_json::to_string(&turns).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(tmp, path);
    }
    out
}

/// The session of process `me` starts on `entry`: that sign-in has had its turn.
pub fn give(run: &Path, rune: &str, me: u32, entry: Option<&str>) {
    locked(run, rune, |t| t.give(me, entry));
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    #[test_id(tat0001)]
    #[test]
    fn a_hold_is_seen_by_others_moves_no_turn_when_its_process_ends_and_a_given_turn_is_kept() {
        let d = testkit::TempDir::new("turns");
        let run = d.path();
        let me = std::process::id();
        // Beyond the kernel's largest pid: a process that has ended.
        let ended = i32::MAX as u32;
        give(run, "builder", me, Some("claude:a"));
        give(run, "builder", me, Some("claude:b"));
        locked(run, "builder", |t| {
            t.hold(me, "claude:a");
            t.hold(ended, "claude:b");
        });
        let t = read(run, "builder");
        assert!(t.last("claude:a", None) > t.last("claude:b", None));
        assert!(t.last("claude:a", Some(me)) < t.last("claude:b", Some(me)));
        assert_eq!(t.holders("claude:b", None).count(), 0);
        assert_eq!(t.last("claude:c", None), None);
        assert_eq!(
            read(run, "other").last("claude:a", None),
            None,
            "each rune has its own turns"
        );
    }
}
