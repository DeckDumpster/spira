//! A program and everything it starts: when it is over, what it left running is ended with it.
//! The caller becomes the one its orphans come to, so leaving the session or losing the parent
//! takes nothing out of reach.

use std::io::{self, Read};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::process::{ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

use crate::bounded::{Bounded, BoundedChild};
use spira_provider_sdk::{exit_fd, process};

/// A killed process that will not die (another user's) is left after this.
const REAP_LIMIT: Duration = Duration::from_secs(5);

/// How often an orphan that has ended is reaped while the program runs.
const REAP_EVERY: Duration = Duration::from_millis(100);

/// A process that was still running when its end was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Left {
    pub pid: u32,
    /// Its command line, the arguments separated by spaces.
    pub command: String,
    /// It outlived its kill, so it is running still.
    pub survived: bool,
}

pub struct Ended {
    pub left: Vec<Left>,
    /// False when a process outlived its kill.
    pub all_died: bool,
}

/// Makes this process the one that orphans of what it starts come to. A Mac runs this program
/// again in its place to do so: call it before anything that must not happen twice.
pub fn adopt_orphans() -> io::Result<()> {
    // SAFETY: prctl with integer arguments.
    #[cfg(target_os = "linux")]
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) } != 0 {
        return Err(io::Error::last_os_error());
    }
    #[cfg(target_os = "macos")]
    spira_provider_sdk::answerable::answer_for_self()?;
    Ok(())
}

/// Every process `me` started, and all that those did. A subreaper's orphans are its children.
#[cfg(target_os = "linux")]
pub fn below(me: u32) -> Vec<u32> {
    let mut out = crate::bounded::children(me);
    let mut i = 0;
    while let Some(&pid) = out.get(i) {
        out.extend(crate::bounded::children(pid));
        i += 1;
    }
    out
}

/// Every process `me` started, and all that those did. launchd takes a Mac's orphans, which
/// still have whom they answer to.
#[cfg(target_os = "macos")]
pub fn below(me: u32) -> Vec<u32> {
    use spira_provider_sdk::answerable::answers_for;
    let mut out = Vec::new();
    let mut others: Vec<(u32, u32, Option<u32>)> = process::all()
        .into_iter()
        .filter_map(|p| Some((p, answers_for(p)?, process::info(p).map(|i| i.parent))))
        .collect();
    loop {
        let known = |pid: u32, out: &[u32]| pid == me || out.contains(&pid);
        others.retain(|(p, ..)| !known(*p, &out));
        let Some(at) = others
            .iter()
            .position(|(_, by, parent)| known(*by, &out) || parent.is_some_and(|p| known(p, &out)))
        else {
            return out;
        };
        out.push(others.swap_remove(at).0);
    }
}

fn signal(pid: u32, sig: libc::c_int) {
    if let Ok(pid @ 2..) = libc::pid_t::try_from(pid) {
        // SAFETY: kill takes two integers and touches no memory of ours.
        unsafe { libc::kill(pid, sig) };
    }
}

fn running(pid: u32) -> Option<Left> {
    process::info(pid).filter(|i| !i.ended && !i.exiting)?;
    let argv = process::cmdline(pid).unwrap_or_default();
    let command = String::from_utf8_lossy(&argv)
        .split(['\0', '\n'])
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string();
    Some(Left {
        pid,
        command,
        survived: false,
    })
}

fn poll(fds: &[RawFd], limit: Option<Instant>) -> io::Result<Vec<bool>> {
    let mut polled: Vec<libc::pollfd> = fds
        .iter()
        .map(|&fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    loop {
        let ms = limit.map_or(-1, |l| {
            let left = l.saturating_duration_since(Instant::now());
            left.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32
        });
        // SAFETY: the array is ours and its length is passed with it.
        let n = unsafe { libc::poll(polled.as_mut_ptr(), polled.len() as libc::nfds_t, ms) };
        if n >= 0 {
            return Ok(polled.iter().map(|p| p.revents != 0).collect());
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

/// Reaps the orphans that have ended, so one the program waits to see gone is gone. Those in `own`
/// have a waiter of their own.
fn reap_ended(own: &[u32]) {
    for p in crate::bounded::children(std::process::id()) {
        if !own.contains(&p) && process::info(p).is_some_and(|i| i.ended) {
            // SAFETY: a null status pointer is allowed.
            unsafe { libc::waitpid(p as libc::pid_t, std::ptr::null_mut(), libc::WNOHANG) };
        }
    }
}

/// `program`'s status once it has ended, its orphans reaped as they end.
pub fn wait(program: &mut BoundedChild) -> io::Result<ExitStatus> {
    let exited = exit_fd::exit_fd(program.id())?;
    let tick = || Some(Instant::now() + REAP_EVERY);
    while !poll(&[exited.as_raw_fd()], tick())?[0] {
        reap_ended(&[program.id()]);
    }
    program.wait()
}

/// Ends every process below this one and reaps them, but for those in `keep` and what is below
/// them. All are stopped before any is killed, so none can start another behind the walk. Reap
/// every child of your own first: it reaps any.
pub fn end_all(keep: &[u32]) -> Ended {
    end_but_unlisted(keep, None)
}

/// [`end_all`], not listing the members of `killed`, a group its deadline has already killed: one
/// may not have gone yet, and is not something left running unless it survives.
fn end_but_unlisted(keep: &[u32], killed: Option<u32>) -> Ended {
    let me = std::process::id();
    let limit = Instant::now() + REAP_LIMIT;
    let mut left: Vec<Left> = Vec::new();
    let mut unlisted: Vec<u32> = Vec::new();
    let listed = |mut left: Vec<Left>, unlisted: &[u32]| {
        left.retain(|l| l.survived || !unlisted.contains(&l.pid));
        left
    };
    loop {
        let mut stopped: Vec<u32> = Vec::new();
        loop {
            let kept: Vec<u32> = keep
                .iter()
                .flat_map(|&k| std::iter::once(k).chain(below(k)))
                .collect();
            let new: Vec<u32> = below(me)
                .into_iter()
                .filter(|p| !stopped.contains(p) && !kept.contains(p))
                .collect();
            if new.is_empty() {
                break;
            }
            new.iter().for_each(|&p| signal(p, libc::SIGSTOP));
            stopped.extend(new);
        }
        if stopped.is_empty() {
            return Ended {
                left: listed(left, &unlisted),
                all_died: true,
            };
        }
        for &p in &stopped {
            if !left.iter().any(|l| l.pid == p) {
                if process::info(p).is_some_and(|i| Some(i.group) == killed) {
                    unlisted.push(p);
                }
                left.extend(running(p));
            }
        }
        let exits: Vec<OwnedFd> = stopped
            .iter()
            .filter_map(|&p| exit_fd::exit_fd(p).ok())
            .collect();
        stopped.iter().for_each(|&p| signal(p, libc::SIGKILL));
        for fd in &exits {
            let _ = poll(&[fd.as_raw_fd()], Some(limit));
        }
        // SAFETY: a null status pointer is allowed.
        while unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } > 0 {}
        if Instant::now() >= limit {
            for l in &mut left {
                l.survived = running(l.pid).is_some();
            }
            return Ended {
                left: listed(left, &unlisted),
                all_died: false,
            };
        }
    }
}

/// Reads what `pipe` holds now into `into`; false at its end.
fn take(pipe: &mut impl Read, into: &mut Vec<u8>) -> io::Result<bool> {
    let mut buf = [0u8; 65536];
    match pipe.read(&mut buf) {
        Ok(0) => Ok(false),
        Ok(n) => {
            into.extend_from_slice(&buf[..n]);
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(true),
        Err(e) => Err(e),
    }
}

/// `program`'s output and status once it has ended or met its deadline, whatever still holds its
/// pipes, and what it left running, ended.
pub fn output(program: &mut Bounded) -> io::Result<(Output, Vec<Left>)> {
    adopt_orphans()?;
    // What was here before `program` is not its doing.
    let before = below(std::process::id());
    // The deadline kills the group alone: what left it is ended, and listed, by `end_all`.
    let mut child = program
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut out = child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
    let mut err = child.stderr.take().ok_or(io::ErrorKind::BrokenPipe)?;
    let exited = exit_fd::exit_fd(child.id())?;
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let mut open = [true, true];
    // A negative descriptor is one `poll` passes over.
    let fds = |open: [bool; 2], out: RawFd, err: RawFd| {
        [
            if open[0] { out } else { -1 },
            if open[1] { err } else { -1 },
        ]
    };
    let own: Vec<u32> = before.iter().copied().chain([child.id()]).collect();
    loop {
        let [o, e] = fds(open, out.as_raw_fd(), err.as_raw_fd());
        let tick = Some(Instant::now() + REAP_EVERY);
        let ready = poll(&[exited.as_raw_fd(), o, e], tick)?;
        reap_ended(&own);
        if ready[0] {
            break;
        }
        if ready[1] {
            open[0] = take(&mut out, &mut stdout)?;
        }
        if ready[2] {
            open[1] = take(&mut err, &mut stderr)?;
        }
    }
    let status = child.wait()?;
    let ended = end_but_unlisted(&before, child.expired().then(|| child.id()));
    // Only what is there already, and no longer than a reap takes: a process out of reach may
    // hold a pipe open, or keep writing to it, for ever.
    let limit = Instant::now() + REAP_LIMIT;
    while Instant::now() < limit {
        let [o, e] = fds(open, out.as_raw_fd(), err.as_raw_fd());
        let ready = poll(&[o, e], Some(Instant::now()))?;
        if !ready[0] && !ready[1] {
            break;
        }
        if ready[0] {
            open[0] = take(&mut out, &mut stdout)?;
        }
        if ready[1] {
            open[1] = take(&mut err, &mut stderr)?;
        }
    }
    let output = Output {
        status,
        stdout,
        stderr,
    };
    Ok((output, ended.left))
}
