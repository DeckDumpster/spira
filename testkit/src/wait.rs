//! Waits that are an event and a deadline: each blocks on a signal and, at its deadline, says
//! what never came.

use std::ffi::CString;
use std::io::{Error, ErrorKind, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// When to stop waiting, shared by every wake of one wait.
#[derive(Debug, Clone, Copy)]
pub struct Deadline {
    at: Instant,
    within: Duration,
}

impl Deadline {
    pub fn after(within: Duration) -> Deadline {
        Deadline {
            at: Instant::now() + within,
            within,
        }
    }

    /// The time still to wait. Panics once there is none, naming what never came.
    pub fn left(&self, missing: impl std::fmt::Display) -> Duration {
        let left = self.at.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "{missing} (waited {:?})", self.within);
        left
    }
}

/// State whose every change wakes whoever waits on it.
#[derive(Debug, Default)]
pub struct Signal<S> {
    state: Mutex<S>,
    changed: Condvar,
}

impl<S> Signal<S> {
    pub fn new(state: S) -> Signal<S> {
        Signal {
            state: Mutex::new(state),
            changed: Condvar::new(),
        }
    }

    pub fn read(&self) -> MutexGuard<'_, S> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Changes the state and wakes every waiter.
    pub fn tell<T>(&self, change: impl FnOnce(&mut S) -> T) -> T {
        let told = change(&mut self.read());
        self.changed.notify_all();
        told
    }

    /// Blocks until `probe` answers `Ok`, asking again only when the state is told. Panics at
    /// the deadline with the last `Err`, which names what never came.
    pub fn wait<T>(&self, within: Duration, mut probe: impl FnMut(&S) -> Result<T, String>) -> T {
        let deadline = Deadline::after(within);
        let mut state = self.read();
        loop {
            let missing = match probe(&state) {
                Ok(found) => return found,
                Err(missing) => missing,
            };
            let (woken, slept) = self
                .changed
                .wait_timeout(state, deadline.left(&missing))
                .unwrap_or_else(|e| e.into_inner());
            // A probe that would answer now was told of nothing: a lost wake is a failure.
            assert!(!slept.timed_out(), "{missing} (waited {within:?})");
            state = woken;
        }
    }
}

/// Blocks until one of `fds` is readable and answers which were; all false at the deadline.
pub(crate) fn readable<const N: usize>(fds: [RawFd; N], within: Duration) -> [bool; N] {
    let deadline = Instant::now() + within;
    let mut polls = fds.map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let ms = left.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32;
        // SAFETY: `polls` is an array of N initialised pollfds.
        let n = unsafe { libc::poll(polls.as_mut_ptr(), N as libc::nfds_t, ms) };
        if n >= 0 {
            return polls.map(|p| p.revents != 0);
        }
        let e = Error::last_os_error();
        assert_eq!(e.kind(), ErrorKind::Interrupted, "poll: {e}");
    }
}

/// A descriptor that turns readable when `pid` exits; `None` once it has been reaped.
pub(crate) fn pidfd(pid: u32) -> Option<OwnedFd> {
    // SAFETY: pidfd_open takes no pointer; the descriptor it returns is owned below.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    if fd < 0 {
        let e = Error::last_os_error();
        assert_eq!(e.raw_os_error(), Some(libc::ESRCH), "pidfd_open {pid}: {e}");
        return None;
    }
    // SAFETY: a fresh descriptor that nothing else owns.
    Some(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
}

/// Blocks until `probe` of the marker `path` answers, asking when a file is made, written or
/// moved into its directory, which must already exist. Panics at the deadline naming `path`.
pub fn await_file<T>(
    path: &Path,
    within: Duration,
    mut probe: impl FnMut(&Path) -> Option<T>,
) -> T {
    let dir = path.parent().expect("a marker inside a directory");
    let watched = CString::new(dir.as_os_str().as_bytes()).expect("a path without NUL");
    // SAFETY: the fd is checked, then owned by `events`; `watched` outlives the call.
    let mut events = unsafe {
        let fd = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
        assert!(fd >= 0, "inotify_init1: {}", Error::last_os_error());
        std::fs::File::from_raw_fd(fd)
    };
    let mask = libc::IN_CREATE | libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO;
    // SAFETY: as above.
    let added = unsafe { libc::inotify_add_watch(events.as_raw_fd(), watched.as_ptr(), mask) };
    assert!(
        added >= 0,
        "watch {}: {}",
        dir.display(),
        Error::last_os_error()
    );
    let deadline = Deadline::after(within);
    let never = format!("{} never came", path.display());
    let mut buf = [0u8; 4096];
    // The watch is placed before the first look, so nothing written in between is missed.
    loop {
        if let Some(found) = probe(path) {
            return found;
        }
        assert!(
            readable([events.as_raw_fd()], deadline.left(&never))[0],
            "{never} (waited {within:?})"
        );
        while events.read(&mut buf).is_ok_and(|n| n > 0) {}
    }
}
