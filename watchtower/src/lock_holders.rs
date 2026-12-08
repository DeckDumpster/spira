//! Names what a stalled queue is blocked on: each held landing, gate or queue lock, from the
//! record its locker wrote when it took it. Held-ness is a non-blocking `flock` probe; no
//! process table or fd walk. A held lock whose recorded holder is dead, or that has no
//! record, is a leaked-lock suspect.

use crate::incident::{self, Finding};
use crate::log::log;
use spira_config::admission;
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    pub lock: PathBuf,
    pub pid: Option<u32>,
    pub who: String,
    pub alive: bool,
}

impl Holder {
    pub fn suspect(&self) -> bool {
        self.pid.is_none() || !self.alive
    }
}

fn lock_names_in(dir: &Path, out: &mut BTreeSet<PathBuf>, keep: impl Fn(&str) -> bool) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if n.ends_with(".lock") && keep(&n) && e.path().is_file() {
            out.insert(e.path());
        }
    }
}

/// The lock files the landing and gate paths take that exist now: the landing lock and
/// landing-pass lock, gate admission slots, per-tree gate locks, per-repo queue/step locks.
pub fn lock_files(run: &Path, queue_dir: &Path) -> Vec<PathBuf> {
    let mut set = BTreeSet::new();
    lock_names_in(run, &mut set, |n| {
        n == "landing.lock" || n == "landing-pass.lock"
    });
    lock_names_in(&run.join("gate-admission"), &mut set, |_| true);
    lock_names_in(&run.join("worktree"), &mut set, |n| n.starts_with(".gate."));
    if let Ok(rd) = fs::read_dir(queue_dir) {
        for e in rd.flatten() {
            lock_names_in(&e.path(), &mut set, |n| {
                n == "lock.lock" || n == "step.lock"
            });
            for f in ["lock", "step.lock"] {
                let p = e.path().join(f);
                if p.is_file() {
                    set.insert(p);
                }
            }
        }
    }
    set.into_iter().collect()
}

fn alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid as i32, 0) == 0 || *libc::__errno_location() == libc::EPERM }
}

fn is_held(lock: &Path) -> bool {
    let Ok(f) = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC)
        .open(lock)
    else {
        return false;
    };
    // SAFETY: flock on a descriptor we own.
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_UN) };
        return false;
    }
    true
}

fn record_of(lock: &Path) -> Option<(u32, String)> {
    let name = lock.file_name()?.to_string_lossy().into_owned();
    if let Some(slot) = name
        .strip_prefix("slot.")
        .and_then(|n| n.strip_suffix(".lock"))
    {
        let text = fs::read_to_string(lock.with_file_name(format!("slot.{slot}.holder"))).ok()?;
        let l = admission::Lease::parse(slot.parse().ok()?, &text)?;
        return Some((l.pid, l.who));
    }
    if name.starts_with(".gate.") {
        let mut p = lock.as_os_str().to_owned();
        p.push(".holder");
        let text = fs::read_to_string(PathBuf::from(p)).ok()?;
        let pid = text.split_whitespace().next()?.parse().ok()?;
        return Some((pid, "gate".into()));
    }
    let text = fs::read_to_string(lock).ok()?;
    let rest = text.trim().strip_prefix("pid=")?;
    let (pid, verb) = rest.split_once(" verb=").unwrap_or((rest, ""));
    Some((pid.parse().ok()?, verb.to_string()))
}

/// Each of `locks` that is held now, with the record its locker wrote. A lock nobody holds
/// is opened and probed, never read.
pub fn holders(locks: &[PathBuf]) -> Vec<Holder> {
    let mut out: Vec<Holder> = locks
        .iter()
        .filter(|l| is_held(l))
        .map(|l| match record_of(l) {
            Some((pid, who)) => Holder {
                lock: l.clone(),
                pid: Some(pid),
                who,
                alive: alive(pid),
            },
            None => Holder {
                lock: l.clone(),
                pid: None,
                who: String::new(),
                alive: false,
            },
        })
        .collect();
    out.sort_by(|a, b| a.lock.cmp(&b.lock));
    out
}

pub fn render(hs: &[Holder]) -> String {
    let mut s = String::new();
    for h in hs {
        let lock = h.lock.display();
        match (h.pid, h.suspect()) {
            (None, _) => s.push_str(&format!("{lock}  held, no holder record  LEAKED-LOCK SUSPECT (the locker wrote no record; `fuser -v {lock}` names the holder)\n")),
            (Some(pid), false) => s.push_str(&format!("{lock}  pid {pid}  {}\n", h.who)),
            (Some(pid), true) => s.push_str(&format!(
                "{lock}  pid {pid}  {}  LEAKED-LOCK SUSPECT (the lock outlived its recorded holder, so a process it started still holds the descriptor; `fuser -v {lock}` names it)\n",
                h.who
            )),
        }
    }
    s
}

pub struct Ctx<'a> {
    pub run: &'a Path,
    pub queue_dir: &'a Path,
    pub db: &'a str,
    pub home_repo: &'a str,
}

/// No lock is stalling the queue: ends the alarm that named the holders.
pub fn unstalled(run_dir: &Path) {
    incident::clear_ended(run_dir, |r| r == "incident:queue-lock-holders");
}

/// Called only once a stall is established. Files nothing when no lock is held: then the
/// stall is not a lock stall and the throttle's own finding stands alone.
pub fn run(stalled_for: &str, ctx: &Ctx) {
    let locks = lock_files(ctx.run, ctx.queue_dir);
    let hs = holders(&locks);
    if hs.is_empty() {
        log(&format!("watchtower: lock-holders-check — stalled ({stalled_for}) but none of {} lock files is held", locks.len()));
        unstalled(ctx.run);
        return;
    }
    let suspects = hs.iter().filter(|h| h.suspect()).count();
    log(&format!("watchtower: lock-holders-check — stalled ({stalled_for}); {} holder(s), {suspects} suspect", hs.len()));
    let body = format!(
        "The queue has stalled ({stalled_for}). Held landing/gate lock files and their recorded holders:\n\n{}\nA suspect lock outlived its recorded holder: a process the holder started inherited the descriptor; killing it releases the lock.\n",
        render(&hs)
    );
    let f = Finding::new(ctx.db, ctx.home_repo, "QUEUE STALL: lock holders", &body)
        .priority(if suspects > 0 { 1 } else { 2 })
        .reference("incident:queue-lock-holders")
        .cause("queue-lock-holders");
    incident::alarm(&f);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hold(path: &Path, record: &str) -> fs::File {
        let f = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(path)
            .unwrap();
        assert_eq!(
            unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        fs::write(path, record).unwrap();
        f
    }

    fn run_dir(name: &str) -> (testkit::TempDir, PathBuf) {
        let dir = testkit::TempDir::new(name);
        let run = dir.join("run");
        fs::create_dir_all(run.join("gate-admission")).unwrap();
        fs::create_dir_all(run.join("queue/spira")).unwrap();
        (dir, run)
    }

    #[test_id(t112l8x)]
    #[test]
    fn a_lock_whose_recorded_holder_is_dead_is_a_suspect_and_a_live_holder_is_not() {
        let (_d, run) = run_dir("wt-lock-holders");
        let _a = hold(
            &run.join("landing.lock"),
            &format!("pid={} verb=landing\n", i32::MAX),
        );
        let _b = hold(
            &run.join("queue/spira/lock"),
            &format!("pid={} verb=round open\n", std::process::id()),
        );
        fs::write(run.join("gate-admission/slot.1.lock"), "").unwrap();

        let locks = lock_files(&run, &run.join("queue"));
        assert_eq!(locks.len(), 3);
        let hs = holders(&locks);
        assert_eq!(hs.len(), 2, "{hs:?}");
        let leaked = hs
            .iter()
            .find(|h| h.lock.ends_with("landing.lock"))
            .unwrap();
        assert_eq!(leaked.pid, Some(i32::MAX as u32));
        assert!(leaked.suspect());
        let live = hs.iter().find(|h| h.lock.ends_with("spira/lock")).unwrap();
        assert_eq!(
            (live.pid, live.who.as_str()),
            (Some(std::process::id()), "round open")
        );
        assert!(!live.suspect());
        let text = render(&hs);
        assert!(
            text.contains("LEAKED-LOCK SUSPECT")
                && text.contains(&i32::MAX.to_string())
                && text.contains("fuser -v"),
            "{text}"
        );
        assert_eq!(text.matches("LEAKED-LOCK SUSPECT").count(), 1);
    }

    #[test_id(t5zyzbl)]
    #[test]
    fn idle_locks_are_probed_without_a_single_read() {
        let (_d, run) = run_dir("wt-lock-holders-none");
        fs::write(run.join("landing.lock"), "").unwrap();
        fs::write(run.join("gate-admission/slot.1.lock"), "").unwrap();
        fs::write(run.join("queue/spira/lock"), "").unwrap();
        let locks = lock_files(&run, &run.join("queue"));
        assert_eq!(locks.len(), 3);
        let before = ports::thread_read_calls().unwrap();
        let hs = holders(&locks);
        let reads = ports::read_calls_since(before).unwrap();
        assert!(hs.is_empty());
        assert_eq!(reads, 0);
    }

    #[test_id(tx7zhuy)]
    #[test]
    fn a_held_lock_with_no_record_is_a_suspect() {
        let (_d, run) = run_dir("wt-lock-holders-norec");
        let _a = hold(&run.join("landing.lock"), "");
        let hs = holders(&lock_files(&run, &run.join("queue")));
        assert_eq!(hs.len(), 1);
        assert!(hs[0].suspect());
    }

    #[test_id(t8g8pzl)]
    #[test]
    fn a_gate_slot_is_named_from_its_lease_record() {
        let (_d, run) = run_dir("wt-lock-holders-slot");
        let _a = hold(&run.join("gate-admission/slot.1.lock"), "");
        fs::write(
            run.join("gate-admission/slot.1.holder"),
            admission::gate_holder_line(std::process::id(), 1, "gate-x", 2),
        )
        .unwrap();
        let hs = holders(&lock_files(&run, &run.join("queue")));
        assert_eq!(hs.len(), 1);
        assert_eq!(
            (hs[0].pid, hs[0].who.as_str()),
            (Some(std::process::id()), "gate-x")
        );
        assert!(!hs[0].suspect());
    }

    #[test_id(tui30ff)]
    #[test]
    fn a_tree_lock_is_named_from_its_dot_holder_file_and_a_dead_pid_is_a_suspect() {
        let (_d, run) = run_dir("wt-lock-holders-tree");
        fs::create_dir_all(run.join("worktree")).unwrap();
        let lock = run.join("worktree/.gate.r.k.lock");
        let _a = hold(&lock, "");
        fs::write(
            run.join("worktree/.gate.r.k.lock.holder"),
            format!("{} 1\n", i32::MAX),
        )
        .unwrap();
        let hs = holders(&lock_files(&run, &run.join("queue")));
        assert_eq!(hs.len(), 1);
        assert_eq!(hs[0].pid, Some(i32::MAX as u32));
        assert!(hs[0].suspect());
    }
}
