//! A descriptor that turns readable when a process ends: a pidfd on Linux, a kqueue holding one
//! process filter elsewhere. Either is waited on with `poll`.

use std::io;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};

/// A descriptor `poll` reports readable once `pid` has ended, reaped or not. An `ESRCH` error
/// says no such process is left to wait for.
#[cfg(target_os = "linux")]
pub fn exit_fd(pid: u32) -> io::Result<OwnedFd> {
    // SAFETY: pidfd_open takes no pointer; the descriptor it returns is owned below.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    owned(fd as RawFd)
}

/// A descriptor `poll` reports readable once `pid` has ended, reaped or not. An `ESRCH` error
/// says no such process is left to wait for.
#[cfg(not(target_os = "linux"))]
pub fn exit_fd(pid: u32) -> io::Result<OwnedFd> {
    use std::os::fd::AsRawFd;
    // SAFETY: kqueue takes nothing; the descriptor it returns is owned below.
    let queue = owned(unsafe { libc::kqueue() })?;
    // SAFETY: sets a flag on a descriptor this frame owns.
    if unsafe { libc::fcntl(queue.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: an all-zero kevent is valid; the fields kqueue reads are set below.
    let mut change: libc::kevent = unsafe { std::mem::zeroed() };
    change.ident = pid as libc::uintptr_t;
    change.filter = libc::EVFILT_PROC;
    change.flags = libc::EV_ADD;
    change.fflags = libc::NOTE_EXIT;
    // SAFETY: one valid change and no event list.
    let added = unsafe {
        libc::kevent(
            queue.as_raw_fd(),
            &change,
            1,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
        )
    };
    if added == 0 {
        return Ok(queue);
    }
    let e = io::Error::last_os_error();
    // SAFETY: signal 0 only asks whether the pid names a process.
    let unreaped = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0;
    if e.raw_os_error() == Some(libc::ESRCH) && unreaped {
        return already_ended();
    }
    Err(e)
}

/// kqueue refuses a process that has ended and is not reaped yet: a socket whose peer is closed
/// reads as ended at once.
#[cfg(not(target_os = "linux"))]
fn already_ended() -> io::Result<OwnedFd> {
    Ok(std::os::unix::net::UnixStream::pair()?.0.into())
}

fn owned(fd: RawFd) -> io::Result<OwnedFd> {
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a fresh descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::process::{Command, Stdio};

    fn readable(fd: &OwnedFd, ms: i32) -> bool {
        let mut p = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one pollfd for the length of the call.
        unsafe { libc::poll(&mut p, 1, ms) > 0 }
    }

    #[test_id(t70psqq)]
    #[test]
    fn a_running_child_is_quiet_until_it_ends() {
        let mut child = Command::new("cat").stdin(Stdio::piped()).spawn().unwrap();
        let fd = exit_fd(child.id()).unwrap();
        assert!(!readable(&fd, 50));
        drop(child.stdin.take());
        assert!(readable(&fd, 10_000));
        child.wait().unwrap();
        assert!(readable(&fd, 0));
    }

    #[test_id(thx4caf)]
    #[test]
    fn a_child_that_ended_first_reads_as_ended_until_it_is_reaped() {
        let mut child = Command::new("true").spawn().unwrap();
        let first = exit_fd(child.id()).unwrap();
        assert!(readable(&first, 10_000));
        let late = exit_fd(child.id()).unwrap();
        assert!(readable(&late, 0));
        child.wait().unwrap();
        let gone = exit_fd(child.id()).unwrap_err();
        assert_eq!(gone.raw_os_error(), Some(libc::ESRCH));
    }
}
