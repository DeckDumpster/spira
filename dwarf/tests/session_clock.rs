//! The session cap, through the real launcher on a virtual clock: it counts the session's own
//! time and not the time a `work test` inside it spends compiling.

use spira_test_id::test_id;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use dwarf::session::{RealLauncher, SessionClock, SessionSpec, Stop};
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
}

impl SessionClock for Virtual {
    fn now(&self) -> Duration {
        self.at.get()
    }
    fn compiling(&self, marks: &Path) -> bool {
        let at = self.at.get();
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
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The exit code and the launcher's line about the cap.
fn run(from: u64, until: u64, dies: bool) -> (i32, String) {
    let d = testkit::TempDir::new("session-clock");
    std::fs::write(d.join("task"), "").unwrap();
    let spec = SessionSpec {
        prog: "sleep".into(),
        args: vec!["600".into()],
        stdin_file: d.join("task"),
        log: d.join("sp-a.log"),
        cwd: d.to_path_buf(),
        env: BTreeMap::from([("PATH".to_string(), std::env::var("PATH").unwrap())]),
        timeout: Some(CAP_SECS),
        halted: None,
    };
    let clock = Virtual {
        at: Cell::new(Duration::ZERO),
        from: secs(from),
        until: secs(until),
        dies,
        held: Cell::new(None),
    };
    let rc = RealLauncher.run_on(&spec, &Stop::default(), &clock);
    let log = std::fs::read_to_string(&spec.log).unwrap();
    (rc, log.trim().to_string())
}

#[test_id(tm5o0c6)]
#[test]
fn a_session_that_compiles_is_cut_when_its_own_time_reaches_the_cap() {
    let (rc, said) = run(3, 8, false);
    assert_eq!(rc, 124);
    assert_eq!(
        said,
        "dwarf: session cap of 10s reached: 15s elapsed, 5s of them compiling"
    );
}

#[test_id(t7b3els)]
#[test]
fn a_session_that_compiles_nothing_is_cut_at_the_cap() {
    let (rc, said) = run(1000, 1000, false);
    assert_eq!(rc, 124);
    assert_eq!(
        said,
        "dwarf: session cap of 10s reached: 10s elapsed, 0s of them compiling"
    );
}

#[test_id(t6ym6g1)]
#[test]
fn a_compile_whose_work_test_died_stops_holding_the_clock() {
    let (rc, said) = run(3, 7, true);
    assert_eq!(rc, 124);
    assert_eq!(
        said,
        "dwarf: session cap of 10s reached: 14s elapsed, 4s of them compiling"
    );
}
