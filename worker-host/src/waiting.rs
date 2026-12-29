//! What a held answer waits on: inotify watches, and a pidfd for each process whose death no
//! file reports. Arm before reading, so a change made during the read is still heard.

use std::collections::{BTreeSet, HashMap};
use std::ffi::{OsStr, OsString};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;

use file_watch::{EventMask, Inotify, WatchDescriptor, WatchMask};

/// Which names of a watched directory count.
pub enum Filter {
    Any,
    /// Not hidden: lock files a reader takes and staging directories are dot-named.
    Visible,
    Named(OsString),
    /// The run directory's holder records, world stops and pause.
    Run,
}

impl Filter {
    fn takes(&self, name: &OsStr) -> bool {
        let text = name.to_string_lossy();
        match self {
            Filter::Any => true,
            Filter::Visible => !text.starts_with('.'),
            Filter::Named(n) => n == name,
            Filter::Run => {
                text.starts_with("world.")
                    || text == "capacity-pause"
                    || text == "queue-throttled"
                    || ((text.starts_with("dwarf-") || text.starts_with("hold-"))
                        && !text.ends_with(".log"))
            }
        }
    }
}

pub struct Waiting {
    inotify: Option<Inotify>,
    wanted: HashMap<WatchDescriptor, Vec<Filter>>,
    processes: Vec<OwnedFd>,
    /// Names that count nowhere: the leases whose renewal decides nothing.
    ignored: BTreeSet<OsString>,
    /// Something could not be watched, so nothing can be said to be unmoved.
    deaf: bool,
}

impl Default for Waiting {
    fn default() -> Self {
        let inotify = Inotify::init().ok();
        Waiting {
            deaf: inotify.is_none(),
            inotify,
            wanted: HashMap::new(),
            processes: Vec::new(),
            ignored: BTreeSet::new(),
        }
    }
}

fn mask() -> WatchMask {
    let mask = WatchMask::CREATE
        | WatchMask::DELETE
        | WatchMask::MOVED_FROM
        | WatchMask::MOVED_TO
        | WatchMask::MODIFY
        | WatchMask::CLOSE_WRITE
        | WatchMask::DELETE_SELF
        | WatchMask::MOVE_SELF;
    // A program made executable mends a refusal.
    #[cfg(target_os = "linux")]
    let mask = mask | WatchMask::ATTRIB;
    mask
}

impl Waiting {
    pub fn deaf(&self) -> bool {
        self.deaf
    }

    pub fn ignore(&mut self, name: OsString) {
        self.ignored.insert(name);
    }

    /// The names `filter` takes in `dir`; while `dir` is absent, its arrival.
    pub fn dir(&mut self, dir: &Path, filter: Filter) {
        let Some(inotify) = self.inotify.as_mut() else {
            return;
        };
        match inotify.watches().add(dir, mask()) {
            Ok(wd) => self.wanted.entry(wd).or_default().push(filter),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let (Some(parent), Some(name)) = (dir.parent(), dir.file_name()) else {
                    self.deaf = true;
                    return;
                };
                self.dir(parent, Filter::Named(name.to_os_string()));
                // Made between the two watches: watch it itself.
                if dir.exists() {
                    self.dir(dir, filter);
                }
            }
            Err(_) => self.deaf = true,
        }
    }

    /// `path` by its name in its directory, and the file a link there leads to.
    pub fn file(&mut self, path: &Path) {
        let target = std::fs::canonicalize(path).ok().filter(|t| t != path);
        for p in std::iter::once(path).chain(target.as_deref()) {
            if let (Some(parent), Some(name)) = (p.parent(), p.file_name()) {
                self.dir(parent, Filter::Named(name.to_os_string()));
            }
        }
    }

    /// The end of process `pid`; one already gone needs no watch. Only Linux can watch one: elsewhere
    /// no answer over a live holder is held.
    #[cfg(target_os = "linux")]
    pub fn process(&mut self, pid: u32) {
        // SAFETY: pidfd_open takes a pid and flags and returns a new descriptor or -1.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
        if fd >= 0 {
            // SAFETY: the descriptor is new and ours alone.
            self.processes
                .push(unsafe { OwnedFd::from_raw_fd(fd as i32) });
        } else if std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) {
            self.deaf = true;
        }
    }

    #[cfg(not(target_os = "linux"))]
    pub fn process(&mut self, _pid: u32) {
        self.deaf = true;
    }

    fn ended(&self) -> bool {
        let mut polled: Vec<libc::pollfd> = self
            .processes
            .iter()
            .map(|fd| libc::pollfd {
                fd: fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        // SAFETY: `polled` is a live array of its own length; a zero timeout never blocks.
        !polled.is_empty()
            && unsafe { libc::poll(polled.as_mut_ptr(), polled.len() as libc::nfds_t, 0) } != 0
    }

    /// Whether anything watched has happened since it was armed. Consumes what was queued.
    pub fn moved(&mut self) -> bool {
        if self.deaf || self.ended() {
            return true;
        }
        let Some(inotify) = self.inotify.as_mut() else {
            return true;
        };
        let mut buf = [0u8; 4096];
        let mut moved = false;
        loop {
            match inotify.read_events(&mut buf) {
                Ok(events) => {
                    let mut any = false;
                    for e in events {
                        any = true;
                        moved |= e
                            .mask
                            .intersects(EventMask::Q_OVERFLOW | EventMask::IGNORED)
                            || match (e.name, self.wanted.get(&e.wd)) {
                                (Some(name), Some(filters)) => {
                                    !self.ignored.contains(name)
                                        && filters.iter().any(|f| f.takes(name))
                                }
                                _ => true,
                            };
                    }
                    if !any {
                        return moved;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return moved,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return true,
            }
        }
    }
}
