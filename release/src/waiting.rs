//! Whether an activation is running and which units it waits on.
//!
//! The running activation holds an exclusive `flock` on its record, so a crashed or killed one
//! releases it with the process and answers "none" with no staleness rule.

use std::fs::{self, File, OpenOptions};
use std::io::{Seek, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use file_watch::{Inotify, WatchMask};
use serde::{Deserialize, Serialize};

/// The record's file name under the release state directory; its holder closes it when it ends.
pub const RECORD: &str = "activating";
/// `start <epoch>` and `end <epoch>` lines, one pair per wait; the newest [`MARKS_KEPT`].
const SPANS: &str = "activation-spans";
const MARKS_KEPT: usize = 100;
/// The lock held from an activation's or rollback's first step to its last, and the `start <epoch> <sha>` /
/// `end <epoch>` lines of the runs that have ended.
const RUN_RECORD: &str = "activation-run";
const RUNS: &str = "activation-runs";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    pub sha: String,
    pub units: Vec<String>,
}

/// Held for the life of an activation's wait; dropping it ends the span, empties the record and
/// unlocks it.
pub struct Held {
    file: File,
    state: PathBuf,
    clock: Box<dyn Fn() -> u64>,
}

fn wall() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Never fails the activation: a span that is not written only leaves its restarts unexplained.
/// The caller holds the record's lock, so marks are not written concurrently.
fn mark(state: &Path, word: &str, at: u64) {
    mark_in(state, SPANS, &format!("{word} {at}"));
}

fn mark_in(state: &Path, file: &str, entry: &str) {
    let path = state.join(file);
    let old = fs::read_to_string(&path).unwrap_or_default();
    let lines: Vec<&str> = old.lines().collect();
    let mut text: String = lines[lines.len().saturating_sub(MARKS_KEPT - 1)..]
        .iter()
        .map(|l| format!("{l}\n"))
        .collect();
    text.push_str(&format!("{entry}\n"));
    if let Err(e) = crate::fsutil::write_atomic(&path, &text) {
        eprintln!("release: WARN: {e}");
    }
}

fn lock(file: &File, op: libc::c_int) -> std::io::Result<()> {
    match unsafe { libc::flock(file.as_raw_fd(), op | libc::LOCK_NB) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// The record's file, for a reader that wakes when it is closed.
pub fn record_path(state: &Path) -> PathBuf {
    state.join(RECORD)
}

/// What a wait is capped by, and the seam a test acts through once the waiter is waiting.
pub(crate) struct Wait<'a> {
    deadline: Duration,
    waiting: &'a dyn Fn(),
}

impl Wait<'_> {
    const CAP: Duration = Duration::from_secs(2);

    #[cfg(test)]
    pub(crate) fn on_waiting<'b>(self, waiting: &'b dyn Fn()) -> Wait<'b> {
        Wait {
            deadline: self.deadline,
            waiting,
        }
    }

    pub(crate) fn within(deadline: Duration) -> Wait<'static> {
        Wait {
            deadline,
            waiting: &|| {},
        }
    }
}

impl Default for Wait<'_> {
    fn default() -> Self {
        Wait::within(Wait::CAP)
    }
}

/// Takes `op` on `file`, blocked in the kernel until the lock is released; a timer interrupts
/// the wait at the deadline.
fn lock_within(
    file: &File,
    op: libc::c_int,
    path: &Path,
    wait: &Wait,
    what: &str,
) -> Result<(), String> {
    match lock(file, op) {
        Ok(()) => return Ok(()),
        Err(e) if e.raw_os_error() == Some(libc::EWOULDBLOCK) => {}
        Err(e) => return Err(format!("{}: {e}", path.display())),
    }
    (wait.waiting)();
    let end = Instant::now() + wait.deadline;
    #[cfg(target_os = "linux")]
    let timer = Timer::new().map_err(|e| format!("{}: {e}", path.display()))?;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(format!(
                "{}: timed out after {:?} waiting for {what} to be released",
                path.display(),
                wait.deadline
            ));
        }
        #[cfg(target_os = "linux")]
        timer.arm(left);
        #[cfg(target_os = "linux")]
        let (got, err) = (
            unsafe { libc::flock(file.as_raw_fd(), op) },
            std::io::Error::last_os_error(),
        );
        #[cfg(target_os = "linux")]
        timer.disarm();
        // No timer here can interrupt one thread's blocking call, so the lock is asked for again.
        #[cfg(not(target_os = "linux"))]
        let (got, err) = match lock(file, op) {
            Ok(()) => (0, std::io::Error::last_os_error()),
            Err(e) if e.raw_os_error() == Some(libc::EWOULDBLOCK) => {
                std::thread::sleep(left.min(Duration::from_millis(5)));
                continue;
            }
            Err(e) => (-1, e),
        };
        if got == 0 {
            return Ok(());
        }
        if err.raw_os_error() != Some(libc::EINTR) {
            return Err(format!("{}: {err}", path.display()));
        }
    }
}

#[cfg(target_os = "linux")]
extern "C" fn interrupt(_: libc::c_int) {}

#[cfg(target_os = "linux")]
/// A one-shot timer that interrupts this thread's blocking call with a signal whose handler
/// does nothing and is not restarted.
struct Timer(libc::timer_t);

#[cfg(target_os = "linux")]
impl Timer {
    fn signal() -> libc::c_int {
        libc::SIGRTMIN() + 1
    }

    fn new() -> std::io::Result<Timer> {
        static HANDLER: std::sync::Once = std::sync::Once::new();
        HANDLER.call_once(|| unsafe {
            let mut act: libc::sigaction = std::mem::zeroed();
            act.sa_sigaction = interrupt as extern "C" fn(libc::c_int) as usize;
            libc::sigemptyset(&mut act.sa_mask);
            libc::sigaction(Timer::signal(), &act, std::ptr::null_mut());
        });
        let mut event: libc::sigevent = unsafe { std::mem::zeroed() };
        event.sigev_notify = libc::SIGEV_THREAD_ID;
        event.sigev_signo = Timer::signal();
        event.sigev_notify_thread_id = unsafe { libc::gettid() };
        let mut id: libc::timer_t = std::ptr::null_mut();
        match unsafe { libc::timer_create(libc::CLOCK_MONOTONIC, &mut event, &mut id) } {
            0 => Ok(Timer(id)),
            _ => Err(std::io::Error::last_os_error()),
        }
    }

    /// The interval only re-sends a signal that arrived before the call blocked.
    fn arm(&self, left: Duration) {
        let at = |d: Duration| libc::timespec {
            tv_sec: d.as_secs() as libc::time_t,
            tv_nsec: d.subsec_nanos() as _,
        };
        let spec = libc::itimerspec {
            it_interval: at(left),
            it_value: at(left),
        };
        unsafe { libc::timer_settime(self.0, 0, &spec, std::ptr::null_mut()) };
    }

    fn disarm(&self) {
        let spec: libc::itimerspec = unsafe { std::mem::zeroed() };
        unsafe { libc::timer_settime(self.0, 0, &spec, std::ptr::null_mut()) };
    }
}

#[cfg(target_os = "linux")]
impl Drop for Timer {
    fn drop(&mut self) {
        unsafe { libc::timer_delete(self.0) };
    }
}

/// Wakes on a write to, or the close of, the file it watches.
struct Watch(Inotify);

impl Watch {
    fn new(path: &Path) -> Result<Watch, String> {
        let said = |e: std::io::Error| format!("{}: {e}", path.display());
        let watch = Inotify::init().map_err(said)?;
        let mask = WatchMask::MODIFY | WatchMask::CLOSE_WRITE;
        watch.watches().add(path, mask).map_err(said)?;
        Ok(Watch(watch))
    }

    /// Blocks until the file changes or `left` has passed; whether it changed.
    fn changed_within(&mut self, left: Duration) -> bool {
        let mut poll = libc::pollfd {
            fd: self.0.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = left.as_millis().saturating_add(1).min(i32::MAX as u128) as i32;
        let ready = unsafe { libc::poll(&mut poll, 1, ms) };
        if ready != 0 {
            let mut buf = [0u8; 4096];
            while self.0.read_events(&mut buf).is_ok() {}
        }
        ready != 0
    }
}

/// Records that `sha`'s activation waits on `units`. `Err` when another activation holds the
/// record or it cannot be written.
pub fn begin(state: &Path, sha: &str, units: &[String]) -> Result<Held, String> {
    begin_with(state, sha, units, Box::new(wall))
}

/// [`begin`], the span stamped by `clock`.
pub fn begin_with(
    state: &Path,
    sha: &str,
    units: &[String],
    clock: Box<dyn Fn() -> u64>,
) -> Result<Held, String> {
    begin_in(state, sha, units, clock, &Wait::default())
}

pub(crate) fn begin_in(
    state: &Path,
    sha: &str,
    units: &[String],
    clock: Box<dyn Fn() -> u64>,
    wait: &Wait,
) -> Result<Held, String> {
    let path = record_path(state);
    let said = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
        .map_err(|e| said(&e))?;
    lock_within(
        &file,
        libc::LOCK_EX,
        &path,
        wait,
        "a share lock or another activation",
    )?;
    let body = serde_json::to_string(&Waiting {
        sha: sha.to_string(),
        units: units.to_vec(),
    })
    .map_err(|e| said(&e))?;
    file.set_len(0)
        .and_then(|()| file.rewind())
        .and_then(|()| file.write_all(body.as_bytes()))
        .and_then(|()| file.sync_data())
        .map_err(|e| said(&e))?;
    mark(state, "start", clock());
    Ok(Held {
        file,
        state: state.to_path_buf(),
        clock,
    })
}

impl Held {
    #[cfg(test)]
    pub(crate) fn file(&self) -> &File {
        &self.file
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        mark(&self.state, "end", (self.clock)());
        let _ = self.file.set_len(0);
        // The kernel reports a close before it drops the lock, and a reader woken by it asks at once.
        let _ = lock(&self.file, libc::LOCK_UN);
    }
}

/// The activation running now and the units it waits on; `None` when none runs. `Err` when
/// one holds the record and it cannot be read: that is not "none".
pub fn query(state: &Path) -> Result<Option<Waiting>, String> {
    query_in(state, &Wait::default())
}

pub(crate) fn query_in(state: &Path, wait: &Wait) -> Result<Option<Waiting>, String> {
    let path = record_path(state);
    let file = match File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    held_record(&file, &path, wait)
}

/// When each activation was restarting units, rollbacks included, in epoch seconds with both
/// ends included; `None` ends the one running now. A wait whose process died wrote no end, so
/// it is no span.
pub fn spans(state: &Path) -> Result<Vec<(u64, Option<u64>)>, String> {
    // Asked first: a wait that ends between the two reads then has its end on file.
    let running = query(state)?.is_some();
    let path = state.join(SPANS);
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let mut spans = Vec::new();
    let mut open = None;
    for line in text.lines() {
        // A damaged line costs its own span, never the ones after it.
        match line
            .split_once(' ')
            .and_then(|(w, at)| Some((w, at.parse::<u64>().ok()?)))
        {
            Some(("start", at)) => open = Some(at),
            Some(("end", at)) => spans.extend(open.take().map(|from| (from, Some(at)))),
            _ => {}
        }
    }
    spans.extend(open.filter(|_| running).map(|from| (from, None)));
    Ok(spans)
}

/// Held for the whole of one `release activate` or `release rollback`: the exclusion between
/// them. Dropping it ends the run.
pub struct Run {
    file: File,
    state: PathBuf,
    started: bool,
}

/// Why a run could not be claimed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotClaimed {
    /// Another run holds it; its release, empty while it has not yet named one.
    Held(String),
    /// The record cannot be used, so no other run could be excluded.
    Unusable(String),
}

/// Takes the exclusion without waiting for another run; a reader's share lock is waited out.
pub fn claim(state: &Path) -> Result<Run, NotClaimed> {
    claim_in(state, &Wait::default())
}

pub(crate) fn claim_in(state: &Path, wait: &Wait) -> Result<Run, NotClaimed> {
    let path = state.join(RUN_RECORD);
    let unusable =
        |e: &dyn std::fmt::Display| NotClaimed::Unusable(format!("{}: {e}", path.display()));
    fs::create_dir_all(state).map_err(|e| unusable(&e))?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
        .map_err(|e| unusable(&e))?;
    match lock(&file, libc::LOCK_EX) {
        Ok(()) => {}
        Err(e) if e.raw_os_error() != Some(libc::EWOULDBLOCK) => return Err(unusable(&e)),
        Err(_) => {
            if let Some(sha) = holder(&file, &path, wait).map_err(NotClaimed::Unusable)? {
                return Err(NotClaimed::Held(sha));
            }
            let _ = lock(&file, libc::LOCK_UN);
            if let Err(timeout) =
                lock_within(&file, libc::LOCK_EX, &path, wait, "a reader's share lock")
            {
                return match holder(&file, &path, &Wait::within(Duration::ZERO)) {
                    Ok(Some(sha)) => Err(NotClaimed::Held(sha)),
                    _ => Err(NotClaimed::Unusable(timeout)),
                };
            }
        }
    }
    // A killed run leaves its sha behind; a contender must not be told that one.
    file.set_len(0).map_err(|e| unusable(&e))?;
    Ok(Run {
        file,
        state: state.to_path_buf(),
        started: false,
    })
}

impl Run {
    /// Names the release the claimed run is putting in force and records its start.
    pub fn start(&mut self, sha: &str) -> Result<(), String> {
        let path = self.state.join(RUN_RECORD);
        self.file
            .rewind()
            .and_then(|()| self.file.write_all(sha.as_bytes()))
            .and_then(|()| self.file.sync_data())
            .map_err(|e| format!("{}: {e}", path.display()))?;
        mark_in(&self.state, RUNS, &format!("start {} {sha}", wall()));
        self.started = true;
        Ok(())
    }
}

/// [`claim`] and [`Run::start`] in one.
pub fn begin_run(state: &Path, sha: &str) -> Result<Run, NotClaimed> {
    let mut run = claim(state)?;
    run.start(sha).map_err(NotClaimed::Unusable)?;
    Ok(run)
}

impl Drop for Run {
    fn drop(&mut self) {
        if self.started {
            mark_in(&self.state, RUNS, &format!("end {}", wall()));
        }
        let _ = self.file.set_len(0);
        let _ = lock(&self.file, libc::LOCK_UN);
    }
}

/// The release named by the run holding the record open in `file`; `None` when none holds it,
/// leaving `file` share-locked.
fn holder(file: &File, path: &Path, wait: &Wait) -> Result<Option<String>, String> {
    settled(file, path, wait)
}

/// The text a holder of `file` has written, waiting for it to write or let go; `None` when
/// none holds it, leaving `file` share-locked.
fn settled(file: &File, path: &Path, wait: &Wait) -> Result<Option<String>, String> {
    if lock(file, libc::LOCK_SH).is_ok() {
        return Ok(None);
    }
    let mut watch = Watch::new(path)?;
    let end = Instant::now() + wait.deadline;
    let mut announced = false;
    loop {
        let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if !text.is_empty() {
            return Ok(Some(text));
        }
        if lock(file, libc::LOCK_SH).is_ok() {
            return Ok(None);
        }
        if !announced {
            announced = true;
            (wait.waiting)();
        }
        if !watch.changed_within(end.saturating_duration_since(Instant::now()))
            && Instant::now() >= end
        {
            return Err(format!(
                "{}: timed out after {:?} waiting for the holder to write its record",
                path.display(),
                wait.deadline
            ));
        }
    }
}

/// What `release activating` answers: the units wait of the activation running now, else the
/// run itself, which waits on none yet. It says "none" only when another run would be let in.
pub fn activating(state: &Path) -> Result<Option<Waiting>, String> {
    activating_in(state, &Wait::default())
}

pub(crate) fn activating_in(state: &Path, wait: &Wait) -> Result<Option<Waiting>, String> {
    if let Some(waiting) = query_in(state, wait)? {
        return Ok(Some(waiting));
    }
    let path = state.join(RUN_RECORD);
    let file = match File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    Ok(holder(&file, &path, wait)?.map(|sha| Waiting {
        sha,
        units: Vec::new(),
    }))
}

/// The sha of an activation that was running at any moment from `from` to `to` (epoch
/// seconds, both included), the newest when several were. A run whose process died wrote no
/// end and is not counted. `Err` when the record cannot be read: that is not "none".
pub fn ran_between(state: &Path, from: u64, to: u64) -> Result<Option<String>, String> {
    let path = state.join(RUN_RECORD);
    let mut found = None;
    match File::open(&path) {
        Ok(file) => found = holder(&file, &path, &Wait::default())?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {e}", path.display())),
    }
    let runs = state.join(RUNS);
    let text = match fs::read_to_string(&runs) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{}: {e}", runs.display())),
    };
    let mut ended = None;
    let mut open: Option<(u64, &str)> = None;
    for line in text.lines() {
        let mut w = line.split(' ');
        match (w.next(), w.next().and_then(|a| a.parse::<u64>().ok())) {
            (Some("start"), Some(at)) => open = w.next().map(|sha| (at, sha)),
            (Some("end"), Some(at)) => {
                if let Some((_, sha)) = open.take().filter(|(s, _)| *s <= to && at >= from) {
                    ended = Some(sha.to_string());
                }
            }
            _ => {}
        }
    }
    Ok(found.or(ended))
}

fn held_record(file: &File, path: &Path, wait: &Wait) -> Result<Option<Waiting>, String> {
    let Some(text) = settled(file, path, wait)? else {
        return Ok(None);
    };
    serde_json::from_str(&text).map(Some).map_err(|e| {
        format!(
            "{}: an activation holds it but its record is unreadable: {e}",
            path.display()
        )
    })
}

#[cfg(test)]
mod writer_closing_tests {
    #[test_id(tlrqsfy)]
    #[test]
    fn an_empty_record_whose_holder_has_gone_is_none() {
        let state = testkit::TempDir::new("waiting-closing");
        let path = crate::waiting::record_path(state.path());
        let file = std::fs::File::create(&path).unwrap();
        assert_eq!(
            crate::waiting::held_record(&file, &path, &Default::default()),
            Ok(None)
        );
    }
}
