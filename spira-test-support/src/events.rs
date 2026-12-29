//! The descriptors a wait polls: a pidfd and inotify on Linux, a kqueue for each elsewhere.

use std::io::{Error, Result};
use std::os::fd::{FromRawFd, OwnedFd, RawFd};

pub(crate) use host::{exit_fd, MarkerWatch};

fn owned(fd: RawFd) -> Result<OwnedFd> {
    if fd < 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: a fresh descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

#[cfg(target_os = "linux")]
mod host {
    use super::owned;
    use std::ffi::CString;
    use std::io::{Error, Read, Result};
    use std::os::fd::{AsRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    pub(crate) fn exit_fd(pid: u32) -> Result<OwnedFd> {
        // SAFETY: pidfd_open takes no pointer.
        owned(unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) } as RawFd)
    }

    /// Readable once a file is made, written or moved into the marker's directory.
    pub(crate) struct MarkerWatch(std::fs::File);

    impl MarkerWatch {
        pub(crate) fn new(dir: &Path, _marker: &Path) -> Result<MarkerWatch> {
            let watched = CString::new(dir.as_os_str().as_bytes())?;
            // SAFETY: inotify_init1 takes no pointer.
            let fd = owned(unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) })?;
            let mask = libc::IN_CREATE | libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO;
            // SAFETY: `watched` outlives the call.
            if unsafe { libc::inotify_add_watch(fd.as_raw_fd(), watched.as_ptr(), mask) } < 0 {
                return Err(Error::last_os_error());
            }
            Ok(MarkerWatch(fd.into()))
        }

        pub(crate) fn fd(&self) -> RawFd {
            self.0.as_raw_fd()
        }

        pub(crate) fn drain(&mut self) {
            let mut buf = [0u8; 4096];
            while self.0.read(&mut buf).is_ok_and(|n| n > 0) {}
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod host {
    use super::owned;
    use std::fs::File;
    use std::io::{Error, Result};
    use std::os::fd::{AsRawFd, OwnedFd, RawFd};
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};

    fn queue() -> Result<OwnedFd> {
        // SAFETY: kqueue takes nothing.
        let queue = owned(unsafe { libc::kqueue() })?;
        // SAFETY: sets a flag on a descriptor this frame owns.
        if unsafe { libc::fcntl(queue.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(Error::last_os_error());
        }
        Ok(queue)
    }

    fn add(queue: &OwnedFd, ident: usize, filter: i16, flags: u16, fflags: u32) -> Result<()> {
        // SAFETY: an all-zero kevent is valid; the fields kqueue reads are set below.
        let mut change: libc::kevent = unsafe { std::mem::zeroed() };
        change.ident = ident;
        change.filter = filter;
        change.flags = libc::EV_ADD | flags;
        change.fflags = fflags;
        let (none, now) = (std::ptr::null_mut(), std::ptr::null());
        // SAFETY: one valid change and no event list.
        match unsafe { libc::kevent(queue.as_raw_fd(), &change, 1, none, 0, now) } {
            0 => Ok(()),
            _ => Err(Error::last_os_error()),
        }
    }

    pub(crate) fn exit_fd(pid: u32) -> Result<OwnedFd> {
        let queue = queue()?;
        let Err(e) = add(&queue, pid as usize, libc::EVFILT_PROC, 0, libc::NOTE_EXIT) else {
            return Ok(queue);
        };
        // SAFETY: signal 0 only asks whether the pid names a process.
        let unreaped = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0;
        if e.raw_os_error() == Some(libc::ESRCH) && unreaped {
            // Ended and not reaped: a socket whose peer is closed reads as ended at once.
            return Ok(std::os::unix::net::UnixStream::pair()?.0.into());
        }
        Err(e)
    }

    /// Readable once the marker's directory gains or loses a name, or the marker is written.
    pub(crate) struct MarkerWatch {
        queue: OwnedFd,
        path: PathBuf,
        _dir: File,
        marker: Option<File>,
    }

    impl MarkerWatch {
        pub(crate) fn new(dir: &Path, marker: &Path) -> Result<MarkerWatch> {
            let mut watch = MarkerWatch {
                queue: queue()?,
                path: marker.to_path_buf(),
                _dir: File::open(dir)?,
                marker: None,
            };
            watch.follow(watch._dir.as_raw_fd())?;
            watch.follow_marker();
            Ok(watch)
        }

        fn follow(&self, fd: RawFd) -> Result<()> {
            let on = libc::NOTE_WRITE | libc::NOTE_EXTEND;
            add(
                &self.queue,
                fd as usize,
                libc::EVFILT_VNODE,
                libc::EV_CLEAR,
                on,
            )
        }

        /// The file now at the path; closing the one followed before ends its watch.
        fn follow_marker(&mut self) {
            let mut open = File::options();
            open.read(true).custom_flags(libc::O_NONBLOCK);
            self.marker = open.open(&self.path).ok();
            if let Some(file) = &self.marker {
                let _ = self.follow(file.as_raw_fd());
            }
        }

        pub(crate) fn fd(&self) -> RawFd {
            self.queue.as_raw_fd()
        }

        pub(crate) fn drain(&mut self) {
            // SAFETY: an all-zero kevent is valid and is written by the call.
            let mut event: libc::kevent = unsafe { std::mem::zeroed() };
            let now = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // SAFETY: room for one event and a timeout, both outliving the call.
            while unsafe { libc::kevent(self.fd(), std::ptr::null(), 0, &mut event, 1, &now) } > 0 {
            }
            self.follow_marker();
        }
    }
}
