//! The store is ready when Dolt has bound its listeners. Dolt binds its unix socket after its
//! TCP port and its engine load, so the socket's creation is the event; it is never probed. A
//! server that exits first is an event too, so its start fails at once.

use inotify::{EventMask, Inotify, WatchMask};
use std::ffi::OsString;
use std::io::ErrorKind;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Ready,
    Stopped,
    Exited,
}

/// The unit's main process, as `$MAINPID` gave it: readable once it exits.
pub struct ProcessWatch {
    /// `None` when it had already exited and been reaped.
    exit: Option<OwnedFd>,
}

impl ProcessWatch {
    pub fn arm(pid: libc::pid_t) -> Result<ProcessWatch, String> {
        // SAFETY: pidfd_open takes no pointer; the descriptor it returns is owned below.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        if fd < 0 {
            let e = std::io::Error::last_os_error();
            return match e.raw_os_error() {
                Some(libc::ESRCH) => Ok(ProcessWatch { exit: None }),
                _ => Err(format!("cannot watch the server's process {pid}: {e}")),
            };
        }
        // SAFETY: a fresh descriptor owned by nobody else.
        let exit = unsafe { OwnedFd::from_raw_fd(fd as i32) };
        Ok(ProcessWatch { exit: Some(exit) })
    }
}

/// The pid systemd names as the unit's main process.
pub fn main_pid(mainpid: Option<&str>) -> Result<libc::pid_t, String> {
    mainpid
        .and_then(|v| v.parse::<libc::pid_t>().ok())
        .filter(|pid| *pid > 0)
        .ok_or_else(|| {
            format!(
                "MAINPID is {}: systemd names no main process to watch, so the server may \
                 already have exited",
                mainpid.map_or("unset".to_string(), |v| format!("{v:?}"))
            )
        })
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

    /// Blocks until the socket exists, `main` exits or `stop` becomes readable. The socket is
    /// looked for once after arming, so one created before the watch was set is not missed.
    pub fn wait(&mut self, stop: BorrowedFd<'_>, main: &ProcessWatch) -> Result<Outcome, String> {
        let mut buf = [0u8; 4096];
        if self.path.symlink_metadata().is_ok() {
            return Ok(Outcome::Ready);
        }
        let Some(exit) = &main.exit else {
            return Ok(Outcome::Exited);
        };
        loop {
            let mut fds =
                [self.inotify.as_raw_fd(), stop.as_raw_fd(), exit.as_raw_fd()].map(|fd| {
                    libc::pollfd {
                        fd,
                        events: libc::POLLIN,
                        revents: 0,
                    }
                });
            // SAFETY: `fds` is a live array of pollfd structs, and the count is its length.
            let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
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
            // Read after the socket's events, so a socket bound before the exit still counts.
            if fds[2].revents != 0 {
                return Ok(Outcome::Exited);
            }
        }
    }
}

/// What the start step says of a wait: nothing when the store bound, else why its start fails.
pub fn verdict(outcome: Result<Outcome, String>) -> Result<(), String> {
    match outcome {
        Ok(Outcome::Ready) => Ok(()),
        Ok(Outcome::Stopped) => Err("the store did not bind its listeners".into()),
        Ok(Outcome::Exited) => Err("the server exited before it bound its listeners".into()),
        Err(e) => Err(format!("the store did not bind its listeners: {e}")),
    }
}

/// The whole readiness step: watches the process `mainpid` names and the socket `served` names.
pub fn await_ready(
    mainpid: Option<&str>,
    served: &Path,
    stop: BorrowedFd<'_>,
) -> Result<(), String> {
    verdict(
        main_pid(mainpid)
            .and_then(ProcessWatch::arm)
            .and_then(|main| SocketWatch::arm(&watched_socket(served)?)?.wait(stop, &main)),
    )
}

/// A descriptor that becomes readable when this process is sent SIGTERM, which systemd does to a
/// start step at the unit's start deadline.
pub fn on_sigterm() -> Result<OwnedFd, String> {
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
        Ok(OwnedFd::from_raw_fd(fd))
    }
}

/// The listener's unix socket in a Dolt server config: `None` when the file names none, which
/// Dolt reads as its shared default path.
pub fn socket_of(yaml: &str) -> Result<Option<PathBuf>, String> {
    let doc: serde_yaml::Value =
        serde_yaml::from_str(yaml).map_err(|e| format!("the server config is not yaml: {e}"))?;
    match doc.get("listener").and_then(|l| l.get("socket")) {
        None | Some(serde_yaml::Value::Null) => Ok(None),
        Some(serde_yaml::Value::String(s)) if s.is_empty() => Ok(None),
        Some(serde_yaml::Value::String(s)) => Ok(Some(PathBuf::from(s))),
        Some(_) => Err("listener.socket is not a path".into()),
    }
}

/// The unit's copy of the operator's server config: his socket when he set one, else `unit_socket`.
/// Dolt ignores a `--socket` flag beside `--config`, so the path has to ride in the config.
pub fn served_config(yaml: &str, unit_socket: &Path) -> Result<(String, PathBuf), String> {
    if let Some(chosen) = socket_of(yaml)? {
        return Ok((yaml.to_string(), chosen));
    }
    let mut doc: serde_yaml::Value =
        serde_yaml::from_str(yaml).map_err(|e| format!("the server config is not yaml: {e}"))?;
    let root = doc
        .as_mapping_mut()
        .ok_or("the server config is not a mapping")?;
    let listener = root
        .entry("listener".into())
        .or_insert_with(|| serde_yaml::Mapping::new().into());
    let listener = listener
        .as_mapping_mut()
        .ok_or("the server config's listener is not a mapping")?;
    listener.insert(
        "socket".into(),
        unit_socket.to_string_lossy().into_owned().into(),
    );
    let text = serde_yaml::to_string(&doc).map_err(|e| format!("cannot write the config: {e}"))?;
    Ok((text, unit_socket.to_path_buf()))
}

/// `yaml` with automatic collection at archive level 0, `None` when it already says so. Level 1 on
/// dolt 2.4.2 needs tens of GB, and the installed config is never re-rendered.
fn at_archive_level_0(yaml: &str) -> Option<String> {
    let mut changed = false;
    let text = yaml
        .split_inclusive('\n')
        .map(|line| {
            let body = line.trim_start();
            match body.strip_prefix("archive_level:") {
                Some(v) if v.split('#').next().map(str::trim) != Some("0") => {
                    changed = true;
                    let indent = &line[..line.len() - body.len()];
                    format!("{indent}archive_level: 0\n")
                }
                _ => line.to_string(),
            }
        })
        .collect();
    changed.then_some(text)
}

/// Replaced by rename: a torn server config stops the store from starting.
fn rewrite(path: &Path, text: &str) -> Result<(), String> {
    let cannot = |e: std::io::Error| format!("cannot rewrite {}: {e}", path.display());
    let path = std::fs::canonicalize(path).map_err(cannot)?;
    let tmp = path.with_extension("yaml.tmp");
    std::fs::write(&tmp, text).map_err(cannot)?;
    let mode = std::fs::metadata(&path).map_err(cannot)?.permissions();
    std::fs::set_permissions(&tmp, mode).map_err(cannot)?;
    std::fs::rename(&tmp, &path).map_err(cannot)
}

/// What the unit's start does before Dolt runs: derive the served config from the operator's, and
/// clear a stale socket at the path it names (Dolt would carry on without its unix listener, and
/// readiness would never be seen). Only `archive_level` is ever changed in the operator's file.
pub fn prepare(from: &Path, to: &Path, unit_socket: &Path) -> Result<PathBuf, String> {
    let mut yaml = std::fs::read_to_string(from)
        .map_err(|e| format!("cannot read {}: {e}", from.display()))?;
    if let Some(level_0) = at_archive_level_0(&yaml) {
        // What is served carries the level either way, so a read-only file does not stop the store.
        if let Err(e) = rewrite(from, &level_0) {
            eprintln!("store-persist: {e}");
        }
        yaml = level_0;
    }
    let (text, socket) = served_config(&yaml, unit_socket)?;
    match std::fs::symlink_metadata(&socket) {
        Ok(m) if m.file_type().is_socket() => std::fs::remove_file(&socket)
            .map_err(|e| format!("cannot remove {}: {e}", socket.display()))?,
        Ok(_) => return Err(format!("{} exists and is not a socket", socket.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot look at {}: {e}", socket.display())),
    }
    std::fs::write(to, text).map_err(|e| format!("cannot write {}: {e}", to.display()))?;
    Ok(socket)
}

/// The socket the served config names: what Dolt is given, and so what readiness watches.
pub fn watched_socket(served: &Path) -> Result<PathBuf, String> {
    let yaml = std::fs::read_to_string(served)
        .map_err(|e| format!("cannot read {}: {e}", served.display()))?;
    socket_of(&yaml)?.ok_or_else(|| format!("{} names no socket", served.display()))
}
