//! The session cap, through the real launcher on a virtual clock: it counts the session's own
//! time and not the time a `work test` inside it spends compiling.

use spira_test_id::test_id;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use dwarf::session::{RealLauncher, SessionClock, SessionSpec, Stop, WallClock};
use spira_config::admission::{Procs, RealProcs};
use spira_config::compile_clock;

const CAP_SECS: u64 = 10;
const PID: u32 = 41;
const START: u64 = 7;

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// A clock that moves only when the launcher pauses. A compile's marker is written at
/// `from`; at `until` it either ends (the marker goes) or its process dies (the marker stays).
struct Virtual {
    at: Cell<Duration>,
    from: Duration,
    until: Duration,
    dies: bool,
    held: Cell<Option<compile_clock::Compiling>>,
    published: Cell<Option<u64>>,
}

impl SessionClock for Virtual {
    fn now(&self) -> Duration {
        self.at.get()
    }
    fn compiling(&self, marks: &Path) -> bool {
        let at = self.at.get();
        if let Ok(s) = std::fs::read_to_string(marks.join(compile_clock::COMPILED_SECS_FILE)) {
            self.published.set(s.parse().ok());
        }
        let over = at > self.until;
        let held = self.held.take();
        self.held.set(match held {
            None if at > self.from && !over => {
                Some(compile_clock::mark(marks, PID, START).unwrap())
            }
            held => held.filter(|_| !over || self.dies),
        });
        compile_clock::any_running(marks, &|pid| {
            (pid == PID && !(over && self.dies)).then_some(START)
        })
    }
    fn pause(&self, d: Duration) {
        self.at.set(self.at.get() + d);
        std::thread::yield_now();
    }
}

fn spec(d: &Path, prog: &str, args: &[&str]) -> SessionSpec {
    std::fs::write(d.join("task"), "").unwrap();
    SessionSpec {
        prog: prog.into(),
        args: args.iter().map(|a| a.to_string()).collect(),
        stdin_file: d.join("task"),
        log: d.join("sp-a.log"),
        cwd: d.to_path_buf(),
        env: BTreeMap::from([("PATH".to_string(), std::env::var("PATH").unwrap())]),
        timeout: Some(CAP_SECS),
        halted: None,
        boxed: None,
    }
}

/// The exit code, the launcher's line about the cap, and the compiled seconds it last
/// published to the session.
fn run(from: u64, until: u64, dies: bool) -> (i32, String, Option<u64>) {
    let d = testkit::TempDir::new("session-clock");
    let spec = spec(&d, "sleep", &["600"]);
    let clock = Virtual {
        at: Cell::new(Duration::ZERO),
        from: secs(from),
        until: secs(until),
        dies,
        held: Cell::new(None),
        published: Cell::new(None),
    };
    let rc = RealLauncher.run_on(&spec, &Stop::default(), &clock);
    let log = std::fs::read_to_string(&spec.log).unwrap();
    (rc, log.trim().to_string(), clock.published.get())
}

#[test_id(tm5o0c6)]
#[test]
fn a_session_that_compiles_is_cut_when_its_own_time_reaches_the_cap() {
    let (rc, said, published) = run(3, 8, false);
    assert_eq!(published, Some(5));
    assert_eq!(rc, 124);
    assert_eq!(
        said,
        "dwarf: session cap of 10s reached: 15s elapsed, 5s of them compiling"
    );
}

#[test_id(t7b3els)]
#[test]
fn a_session_that_compiles_nothing_is_cut_at_the_cap() {
    let (rc, said, published) = run(1000, 1000, false);
    assert_eq!(published, None);
    assert_eq!(rc, 124);
    assert_eq!(
        said,
        "dwarf: session cap of 10s reached: 10s elapsed, 0s of them compiling"
    );
}

#[test_id(t6ym6g1)]
#[test]
fn a_compile_whose_work_test_died_stops_holding_the_clock() {
    let (rc, said, _) = run(3, 7, true);
    assert_eq!(rc, 124);
    assert_eq!(
        said,
        "dwarf: session cap of 10s reached: 14s elapsed, 4s of them compiling"
    );
}

/// Holds time still until the session has said what it was given, then passes the cap. The
/// launcher's first reading is its start, so it is 0 even if the session has already spoken.
struct AfterItSpoke {
    log: PathBuf,
    asked: RefCell<Option<PathBuf>>,
    started: Cell<bool>,
}

impl SessionClock for AfterItSpoke {
    fn now(&self) -> Duration {
        if !self.started.replace(true) {
            return Duration::ZERO;
        }
        let spoke = std::fs::read_to_string(&self.log).is_ok_and(|l| l.ends_with(".\n"));
        secs(if spoke { 1000 } else { 0 })
    }
    fn compiling(&self, marks: &Path) -> bool {
        *self.asked.borrow_mut() = Some(marks.to_path_buf());
        false
    }
    fn pause(&self, _: Duration) {
        std::thread::yield_now();
    }
}

#[test_id(tlgbmsv)]
#[test]
fn the_session_is_told_the_directory_its_clock_watches() {
    let d = testkit::TempDir::new("session-clock-env");
    let spec = spec(
        &d,
        "sh",
        &["-c", "echo \"$WORK_COMPILE_MARKS.\"; exec sleep 600"],
    );
    let clock = AfterItSpoke {
        log: spec.log.clone(),
        asked: RefCell::new(None),
        started: Cell::new(false),
    };
    assert_eq!(RealLauncher.run_on(&spec, &Stop::default(), &clock), 124);
    let asked = clock.asked.into_inner().expect("the clock was asked");
    let log = std::fs::read_to_string(&spec.log).unwrap();
    assert_eq!(
        log.lines().next(),
        Some(format!("{}.", asked.display()).as_str())
    );
}

#[test_id(tfnwg08)]
#[test]
fn a_marker_counts_while_its_process_runs_and_not_once_it_has_exited_unreaped() {
    let d = testkit::TempDir::new("session-clock-proc");
    let mut child = std::process::Command::new("sleep")
        .arg("600")
        .spawn()
        .unwrap();
    let pid = child.id();
    let start = RealProcs.start_of(pid).unwrap();
    let _held = compile_clock::mark(&d, pid, start).unwrap();
    let clock = WallClock::default();
    assert!(clock.compiling(&d), "running");
    child.kill().unwrap();
    // SAFETY: waitid fills the zeroed siginfo it is given; WNOWAIT leaves the child unreaped.
    let waited = unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        libc::waitid(libc::P_PID, pid, &mut info, libc::WEXITED | libc::WNOWAIT)
    };
    assert_eq!(waited, 0);
    assert_eq!(
        RealProcs.start_of(pid),
        Some(start),
        "the zombie is still listed"
    );
    assert!(!clock.compiling(&d), "exited");
    child.wait().unwrap();
}
