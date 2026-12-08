//! Names what a stalled queue is blocked on: each held landing, gate or queue lock, from the
//! record its locker wrote when it took it. Held-ness is a non-blocking `flock` probe; no
//! process table or fd walk. A held lock whose recorded holder is dead, or that has no
//! record, is a leaked-lock suspect.

use crate::incident::{self, Finding};
use crate::lc;
use crate::log::log;
use spira_config::admission;
use spira_store::lc_call::LcClient;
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
    pub lc: &'a LcClient,
}

const REFERENCE: &str = "incident:queue-lock-holders";

/// The stall ended: ends the alarm that named the holders.
pub fn unstalled(run_dir: &Path) {
    incident::clear_ended(run_dir, |r| r == REFERENCE);
}

/// The repository whose queue a live `round` verb holds; its open round accounts for the hold.
fn round_repo<'a>(h: &'a Holder, queue_dir: &Path) -> Option<&'a str> {
    let dir = h.lock.parent()?;
    if h.suspect() || !h.who.starts_with("round ") || dir.parent() != Some(queue_dir) {
        return None;
    }
    dir.file_name()?.to_str()
}

/// Called only once a stall is established. The alarm belongs to the stall: once raised it
/// stands until [`unstalled`], whatever later passes find held.
pub fn run(stalled_for: &str, ctx: &Ctx) {
    if incident::noted(ctx.run).iter().any(|r| r == REFERENCE) {
        return;
    }
    let locks = lock_files(ctx.run, ctx.queue_dir);
    let hs = holders(&locks);
    if hs.is_empty() {
        log(&format!("watchtower: lock-holders-check — stalled ({stalled_for}) but none of {} lock files is held", locks.len()));
        return;
    }
    let rounds: Option<Vec<&str>> = hs.iter().map(|h| round_repo(h, ctx.queue_dir)).collect();
    if let Some(repos) = rounds {
        // A hung round is cut by certify's own bound, not by this alarm.
        let Some(open) = lc::open_round_repos_on(ctx.lc) else {
            log("watchtower: lock-holders-check — cannot tell whether a round is open; nothing raised this pass");
            return;
        };
        if repos.iter().all(|r| open.contains(*r)) {
            log(&format!("watchtower: lock-holders-check — stalled ({stalled_for}); every held lock is an open round's own"));
            return;
        }
    }
    let suspects = hs.iter().filter(|h| h.suspect()).count();
    log(&format!("watchtower: lock-holders-check — stalled ({stalled_for}); {} holder(s), {suspects} suspect", hs.len()));
    let body = format!(
        "The queue has stalled ({stalled_for}). Held landing/gate lock files and their recorded holders:\n\n{}\nA suspect lock outlived its recorded holder: a process the holder started inherited the descriptor; killing it releases the lock.\n",
        render(&hs)
    );
    let f = Finding::new(ctx.db, ctx.home_repo, "QUEUE STALL: lock holders", &body)
        .priority(if suspects > 0 { 1 } else { 2 })
        .reference(REFERENCE)
        .cause("queue-lock-holders");
    incident::alarm(&f);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::incident::recorder;
    use crate::lc::scripted::scripted_by;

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

    const OPEN_ROUND: &str = r#"[{"batch_id":"spira-r1","repo":"spira","state":"CI_RUNNING"}]"#;
    const ENDED_ROUND: &str = r#"[{"batch_id":"spira-r1","repo":"spira","state":"LANDED"}]"#;

    fn pass(run_dir: &Path, rounds: (i32, &str)) {
        let queue = run_dir.join("queue");
        let lc = scripted_by(&[("list --batches", rounds.0, rounds.1)]).1;
        super::run(
            "depth 2, no landing for 60m",
            &Ctx {
                run: run_dir,
                queue_dir: &queue,
                db: "db",
                home_repo: "spira",
                lc: &lc,
            },
        );
    }

    /// What the intake keeps once it has taken a raise; the recorder stands in front of it.
    fn intake_holds_the_alarm(run_dir: &Path) {
        fs::write(
            run_dir.join("incident-alarms.tsv"),
            "incident:queue-lock-holders\t1\t1\tQUEUE STALL: lock holders\n",
        )
        .unwrap();
    }

    fn round_certify(run_dir: &Path) -> fs::File {
        hold(
            &run_dir.join("queue/spira/lock"),
            &format!("pid={} verb=round certify\n", std::process::id()),
        )
    }

    fn dead_landing(run_dir: &Path) -> fs::File {
        hold(
            &run_dir.join("landing.lock"),
            &format!("pid={} verb=landing\n", i32::MAX),
        )
    }

    fn raised() -> Vec<Finding> {
        recorder::calls()
            .into_iter()
            .filter_map(|c| match c {
                recorder::Call::Raised(f) => Some(f),
                recorder::Call::Cleared(_) => None,
            })
            .collect()
    }

    #[test_id(tfb2zji)]
    #[test]
    fn a_stall_held_only_by_the_open_rounds_own_verb_raises_nothing() {
        let (_d, run) = run_dir("wt-lock-holders-round");
        let _a = round_certify(&run);
        recorder::start();
        pass(&run, (0, OPEN_ROUND));
        assert_eq!(recorder::calls(), []);
    }

    #[test_id(t6ezwfl)]
    #[test]
    fn a_live_round_verb_with_no_open_round_in_its_repository_is_raised_at_priority_two() {
        for rounds in [
            "[]",
            ENDED_ROUND,
            r#"[{"batch_id":"o-1","repo":"other","state":"OPEN"}]"#,
        ] {
            let (_d, run) = run_dir("wt-lock-holders-noround");
            let _a = round_certify(&run);
            recorder::start();
            pass(&run, (0, rounds));
            let got = raised();
            assert_eq!(got.len(), 1, "{rounds}");
            assert_eq!(got[0].priority, 2, "{rounds}");
        }
    }

    #[test_id(ttwku89)]
    #[test]
    fn a_live_holder_that_is_no_round_verb_is_raised_beside_the_rounds_own_lock() {
        let (_d, run) = run_dir("wt-lock-holders-other");
        let _a = round_certify(&run);
        let _b = hold(
            &run.join("landing.lock"),
            &format!("pid={} verb=landing\n", std::process::id()),
        );
        recorder::start();
        pass(&run, (0, OPEN_ROUND));
        let got = raised();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].priority, 2);
        assert!(
            got[0].body.contains("round certify") && got[0].body.contains("landing.lock"),
            "{}",
            got[0].body
        );
    }

    #[test_id(trt4mv2)]
    #[test]
    fn a_round_holder_the_store_cannot_vouch_for_or_against_raises_nothing_this_pass() {
        let (_d, run) = run_dir("wt-lock-holders-unknown");
        let _a = round_certify(&run);
        recorder::start();
        pass(&run, (2, "cannot tell"));
        assert_eq!(recorder::calls(), []);
    }

    #[test_id(t8kghvi)]
    #[test]
    fn a_dead_holder_is_raised_at_priority_one_with_every_held_lock_named() {
        let (_d, run) = run_dir("wt-lock-holders-dead");
        let _a = round_certify(&run);
        let _b = dead_landing(&run);
        recorder::start();
        pass(&run, (0, OPEN_ROUND));
        let got = raised();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].priority, 1);
        assert!(
            got[0].body.contains("LEAKED-LOCK SUSPECT") && got[0].body.contains("round certify"),
            "{}",
            got[0].body
        );
    }

    #[test_id(tf384ow)]
    #[test]
    fn one_stall_raises_once_however_the_holders_come_and_go() {
        let (_d, run) = run_dir("wt-lock-holders-once");
        recorder::start();
        let suspect = dead_landing(&run);
        pass(&run, (0, "[]"));
        intake_holds_the_alarm(&run);
        drop(suspect);
        pass(&run, (0, "[]"));
        let _suspect = dead_landing(&run);
        pass(&run, (0, "[]"));
        assert_eq!(raised().len(), 1);
        assert_eq!(recorder::calls().len(), 1, "{:?}", recorder::calls());
    }

    #[test_id(tfctcog)]
    #[test]
    fn the_end_of_the_stall_clears_the_alarm_and_the_next_stall_raises_its_own() {
        let (_d, run) = run_dir("wt-lock-holders-end");
        let _a = dead_landing(&run);
        recorder::start();
        pass(&run, (0, "[]"));
        intake_holds_the_alarm(&run);
        unstalled(&run);
        assert_eq!(
            recorder::calls().last(),
            Some(&recorder::Call::Cleared(
                "incident:queue-lock-holders".into()
            ))
        );
        fs::write(run.join("incident-alarms.tsv"), "").unwrap();
        pass(&run, (0, "[]"));
        assert_eq!(raised().len(), 2);
    }
}
