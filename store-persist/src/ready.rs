//! The store is ready when Dolt has bound its listeners. Dolt binds its unix socket after its
//! TCP port and its engine load, so the socket's creation is the event; it is never probed.

use inotify::{EventMask, Inotify, WatchMask};
use std::ffi::OsString;
use std::io::ErrorKind;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Ready,
    Stopped,
}

pub struct SocketWatch {
    inotify: Inotify,
    path: PathBuf,
    file: OsString,
}

impl SocketWatch {
    pub fn arm(socket: &Path) -> Result<SocketWatch, String> {
        let dir = socket
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let file = socket
            .file_name()
            .ok_or_else(|| format!("{} names no file", socket.display()))?
            .to_os_string();
        let inotify = Inotify::init().map_err(|e| format!("inotify: {e}"))?;
        inotify
            .watches()
            .add(dir, WatchMask::CREATE)
            .map_err(|e| format!("cannot watch {}: {e}", dir.display()))?;
        Ok(SocketWatch {
            inotify,
            path: socket.to_path_buf(),
            file,
        })
    }

    /// Blocks until the socket exists or `stop` becomes readable. The socket is looked for once
    /// after arming, so one created before the watch was set is not missed.
    pub fn wait(&mut self, stop: BorrowedFd<'_>) -> Result<Outcome, String> {
        let mut buf = [0u8; 4096];
        if self.path.symlink_metadata().is_ok() {
            return Ok(Outcome::Ready);
        }
        loop {
            let mut fds = [
                libc::pollfd {
                    fd: self.inotify.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: stop.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // SAFETY: `fds` is a live array of two pollfd structs, and the count says so.
            let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
            if n < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() == ErrorKind::Interrupted {
                    continue;
                }
                return Err(format!("poll: {e}"));
            }
            if fds[1].revents != 0 {
                return Ok(Outcome::Stopped);
            }
            match self.inotify.read_events(&mut buf) {
                Ok(events) => {
                    for e in events {
                        if (e.mask.contains(EventMask::Q_OVERFLOW) && self.path.exists())
                            || e.name == Some(self.file.as_os_str())
                        {
                            return Ok(Outcome::Ready);
                        }
                    }
                }
                Err(e)
                    if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(format!("inotify: {e}")),
            }
        }
    }
}

/// A descriptor that becomes readable when this process is sent SIGTERM, which systemd does to a
/// start step at the unit's start deadline.
pub fn on_sigterm() -> Result<std::os::fd::OwnedFd, String> {
    use std::os::fd::FromRawFd;
    // SAFETY: the sigset is initialised by sigemptyset before use; signalfd returns a fresh fd
    // that OwnedFd then owns.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        if libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) != 0 {
            return Err(format!("sigprocmask: {}", std::io::Error::last_os_error()));
        }
        let fd = libc::signalfd(-1, &set, libc::SFD_CLOEXEC);
        if fd < 0 {
            return Err(format!("signalfd: {}", std::io::Error::last_os_error()));
        }
        Ok(std::os::fd::OwnedFd::from_raw_fd(fd))
    }
}

/// The operator's server config with the listener's unix socket pinned to `socket`. Dolt ignores
/// a `--socket` flag when it is given a config file, so the path has to ride in the file.
pub fn with_socket(yaml: &str, socket: &Path) -> Result<String, String> {
    let mut out = String::with_capacity(yaml.len() + 64);
    let mut inserted = false;
    for line in yaml.lines() {
        if line.trim_start().starts_with("socket:") {
            return Err("the server config already sets a socket".into());
        }
        out.push_str(line);
        out.push('\n');
        if line.trim_end() == "listener:" && !inserted {
            out.push_str(&format!("  socket: \"{}\"\n", socket.display()));
            inserted = true;
        }
    }
    if !inserted {
        return Err("the server config has no top-level `listener:` section".into());
    }
    Ok(out)
}

/// What the unit's start does before Dolt runs: no stale socket (Dolt would carry on without its
/// unix listener, and readiness would never be seen), and a config that names the socket.
pub fn prepare(from: &Path, to: &Path, socket: &Path) -> Result<(), String> {
    match std::fs::remove_file(socket) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot remove {}: {e}", socket.display())),
    }
    let yaml = std::fs::read_to_string(from)
        .map_err(|e| format!("cannot read {}: {e}", from.display()))?;
    let text = with_socket(&yaml, socket)?;
    std::fs::write(to, text).map_err(|e| format!("cannot write {}: {e}", to.display()))
}
