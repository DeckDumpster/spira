//! A directory is watched by an FSEvents stream, which alone reports a file rewritten in place;
//! a single file by a kqueue vnode filter, which alone reports a write to a file held open.
//! FSEvents says nothing of a socket, so a directory has a vnode filter too, and its sockets are
//! listed again when that fires.
//! Both feed one queue, behind one kqueue descriptor that is readable while anything is queued.
//!
//! Where inotify and FSEvents differ: a stream may also report a change made just before the
//! watch, and changes to one entry close together come as one event, read here by whether the
//! entry exists now.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::{c_char, c_void, CStr, OsStr, OsString};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::{EventMask, WatchMask};

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WatchDescriptor(i32);

impl WatchDescriptor {
    pub fn get_watch_descriptor_id(&self) -> i32 {
        self.0
    }
}

/// The descriptor inotify puts on an event of no one watch.
const NO_WATCH: i32 = -1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event<S> {
    pub wd: WatchDescriptor,
    pub mask: EventMask,
    pub cookie: u32,
    pub name: Option<S>,
}

pub type Events<'a> = std::vec::IntoIter<Event<&'a OsStr>>;

struct Queue {
    events: VecDeque<Event<OsString>>,
    /// Holds one byte exactly while `events` is not empty.
    bell: UnixStream,
}

struct Shared {
    queue: Mutex<Queue>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn push(&self, wd: i32, mask: EventMask, name: Option<&OsStr>) {
        let mut q = lock(&self.queue);
        if q.events.is_empty() {
            let _ = q.bell.write(&[1]);
        }
        q.events.push_back(Event {
            wd: WatchDescriptor(wd),
            mask,
            cookie: 0,
            name: name.map(OsStr::to_os_string),
        });
    }
}

enum Kind {
    Dir {
        _stream: Stream,
        held: std::fs::File,
        /// By name, the inode: a socket made anew under a name the last one left is another.
        sockets: BTreeMap<OsString, u64>,
    },
    File {
        file: std::fs::File,
    },
}

struct Watched {
    path: PathBuf,
    mask: Arc<AtomicU32>,
    kind: Kind,
}

#[derive(Default)]
struct Table {
    last: i32,
    watched: BTreeMap<i32, Watched>,
}

pub struct Inotify {
    kq: Arc<OwnedFd>,
    ring: UnixStream,
    shared: Arc<Shared>,
    table: Arc<Mutex<Table>>,
}

/// Adds and removes watches of the [`Inotify`] it came from.
#[derive(Clone)]
pub struct Watches {
    kq: Arc<OwnedFd>,
    shared: Arc<Shared>,
    table: Arc<Mutex<Table>>,
}

fn change(kq: &OwnedFd, ident: RawFd, filter: i16, flags: u16, fflags: u32) -> io::Result<()> {
    // SAFETY: an all-zero kevent is valid; the fields kqueue reads are set below.
    let mut ev: libc::kevent = unsafe { std::mem::zeroed() };
    ev.ident = ident as libc::uintptr_t;
    ev.filter = filter;
    ev.flags = flags;
    ev.fflags = fflags;
    let none = std::ptr::null_mut();
    // SAFETY: one valid change and no event list.
    if unsafe { libc::kevent(kq.as_raw_fd(), &ev, 1, none, 0, std::ptr::null()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

impl Inotify {
    pub fn init() -> io::Result<Inotify> {
        // SAFETY: kqueue takes nothing; the descriptor is checked, then owned.
        let raw = unsafe { libc::kqueue() };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a fresh descriptor that nothing else owns.
        let kq = unsafe { OwnedFd::from_raw_fd(raw) };
        // SAFETY: sets a flag on a descriptor this frame owns.
        if unsafe { libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let (bell, ring) = UnixStream::pair()?;
        bell.set_nonblocking(true)?;
        ring.set_nonblocking(true)?;
        change(&kq, ring.as_raw_fd(), libc::EVFILT_READ, libc::EV_ADD, 0)?;
        Ok(Inotify {
            kq: Arc::new(kq),
            ring,
            shared: Arc::new(Shared {
                queue: Mutex::new(Queue {
                    events: VecDeque::new(),
                    bell,
                }),
            }),
            table: Arc::default(),
        })
    }

    pub fn watches(&self) -> Watches {
        Watches {
            kq: self.kq.clone(),
            shared: self.shared.clone(),
            table: self.table.clone(),
        }
    }

    /// The events queued now, as many as `buffer` holds the names of; `WouldBlock` for none.
    pub fn read_events<'a>(&mut self, buffer: &'a mut [u8]) -> io::Result<Events<'a>> {
        self.collect_files()?;
        let mut q = lock(&self.shared.queue);
        if q.events.is_empty() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let mut out = Vec::new();
        let mut room = buffer;
        while let Some(next) = q.events.front() {
            let len = next.name.as_ref().map_or(0, |n| n.len());
            if len > room.len() {
                break;
            }
            let Some(ev) = q.events.pop_front() else {
                break;
            };
            let name = ev.name.map(|n| {
                let (held, rest) = std::mem::take(&mut room).split_at_mut(n.len());
                held.copy_from_slice(n.as_bytes());
                room = rest;
                OsStr::from_bytes(held)
            });
            out.push(Event {
                wd: ev.wd,
                mask: ev.mask,
                cookie: ev.cookie,
                name,
            });
        }
        if out.is_empty() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if q.events.is_empty() {
            let _ = self.ring.read(&mut [0u8; 8]);
        }
        Ok(out.into_iter())
    }

    pub fn read_events_blocking<'a>(&mut self, buffer: &'a mut [u8]) -> io::Result<Events<'a>> {
        loop {
            self.collect_files()?;
            if !lock(&self.shared.queue).events.is_empty() {
                return self.read_events(buffer);
            }
            let mut p = libc::pollfd {
                fd: self.kq.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one pollfd for the length of the call.
            if unsafe { libc::poll(&mut p, 1, -1) } < 0 {
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::Interrupted {
                    return Err(e);
                }
            }
        }
    }

    /// Moves what kqueue holds about single files into the queue.
    fn collect_files(&self) -> io::Result<()> {
        loop {
            // SAFETY: an all-zero kevent is valid; kqueue overwrites the ones it returns.
            let mut heard: [libc::kevent; 32] = unsafe { std::mem::zeroed() };
            let now = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            let (none, room) = (std::ptr::null(), heard.len() as libc::c_int);
            // SAFETY: the list holds `room` events and the zero timeout never blocks.
            let n = unsafe {
                libc::kevent(self.kq.as_raw_fd(), none, 0, heard.as_mut_ptr(), room, &now)
            };
            let n = usize::try_from(n).map_err(|_| io::Error::last_os_error())?;
            for ev in heard[..n].iter().filter(|e| e.filter == libc::EVFILT_VNODE) {
                self.sockets_changed(ev.ident as RawFd);
                self.file_changed(ev.ident as RawFd, ev.fflags);
            }
            if n < heard.len() {
                return Ok(());
            }
        }
    }

    fn sockets_changed(&self, fd: RawFd) {
        let mut table = lock(&self.table);
        for (id, w) in table.watched.iter_mut() {
            let Kind::Dir { held, sockets, .. } = &mut w.kind else {
                continue;
            };
            if held.as_raw_fd() != fd {
                continue;
            }
            let now = sockets_in(&w.path);
            let mask = w.mask.load(Ordering::SeqCst);
            let lacks = |other: &BTreeMap<OsString, u64>, (n, i): (&OsString, &u64)| {
                other.get(n) != Some(i)
            };
            let gone = sockets.iter().filter(|e| lacks(&now, *e));
            let made = now.iter().filter(|e| lacks(sockets, *e));
            let gone = gone.map(|(n, _)| (EventMask::DELETE, n));
            let made = made.map(|(n, _)| (EventMask::CREATE, n));
            for (ev, name) in gone.chain(made) {
                if ev.bits() & mask != 0 {
                    self.shared.push(*id, ev, Some(name));
                }
            }
            *sockets = now;
        }
    }

    fn file_changed(&self, fd: RawFd, notes: u32) {
        let mut table = lock(&self.table);
        let Some((id, mask)) = table.watched.iter().find_map(|(id, w)| match &w.kind {
            Kind::File { file } if file.as_raw_fd() == fd => {
                Some((*id, w.mask.load(Ordering::SeqCst)))
            }
            _ => None,
        }) else {
            return;
        };
        let mut said = 0;
        if notes & (libc::NOTE_WRITE | libc::NOTE_EXTEND) != 0 {
            said |= EventMask::MODIFY.bits();
        }
        if notes & libc::NOTE_RENAME != 0 {
            said |= EventMask::MOVE_SELF.bits();
        }
        if notes & libc::NOTE_DELETE != 0 {
            said |= EventMask::DELETE_SELF.bits();
        }
        if said & mask != 0 {
            self.shared
                .push(id, EventMask::from_bits(said & mask), None);
        }
        if notes & libc::NOTE_DELETE != 0 {
            table.watched.remove(&id);
            self.shared.push(id, EventMask::IGNORED, None);
        }
    }
}

impl AsRawFd for Inotify {
    fn as_raw_fd(&self) -> RawFd {
        self.kq.as_raw_fd()
    }
}

impl AsFd for Inotify {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.kq.as_fd()
    }
}

impl Watches {
    pub fn add(&mut self, path: impl AsRef<Path>, mask: WatchMask) -> io::Result<WatchDescriptor> {
        let path = std::fs::canonicalize(path)?;
        let is_dir = path.metadata()?.is_dir();
        if mask.contains(WatchMask::ONLYDIR) && !is_dir {
            return Err(io::Error::from_raw_os_error(libc::ENOTDIR));
        }
        let mut table = lock(&self.table);
        let known = table.watched.iter().find(|(_, w)| match &w.kind {
            Kind::Dir { .. } => w.path == path,
            Kind::File { file } => !is_dir && same_file(file, &path),
        });
        if let Some((id, w)) = known {
            w.mask.store(mask.bits(), Ordering::SeqCst);
            return Ok(WatchDescriptor(*id));
        }
        table.last += 1;
        let id = table.last;
        let held = Arc::new(AtomicU32::new(mask.bits()));
        let kind = if is_dir {
            let seen = DirWatch {
                id,
                dir: path.clone(),
                mask: held.clone(),
                shared: self.shared.clone(),
            };
            Kind::Dir {
                _stream: Stream::start(&path, seen)?,
                held: self.filtered(&path, libc::NOTE_WRITE)?,
                sockets: sockets_in(&path),
            }
        } else {
            let notes =
                libc::NOTE_WRITE | libc::NOTE_EXTEND | libc::NOTE_RENAME | libc::NOTE_DELETE;
            Kind::File {
                file: self.filtered(&path, notes)?,
            }
        };
        let watched = Watched {
            path,
            mask: held,
            kind,
        };
        table.watched.insert(id, watched);
        Ok(WatchDescriptor(id))
    }

    /// `path` opened for events alone, with a vnode filter on it that closing it takes away.
    fn filtered(&self, path: &Path, notes: u32) -> io::Result<std::fs::File> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_EVTONLY)
            .open(path)?;
        let flags = libc::EV_ADD | libc::EV_CLEAR;
        change(&self.kq, file.as_raw_fd(), libc::EVFILT_VNODE, flags, notes)?;
        Ok(file)
    }

    pub fn remove(&mut self, wd: WatchDescriptor) -> io::Result<()> {
        let gone = lock(&self.table).watched.remove(&wd.0);
        match gone {
            Some(_) => {
                self.shared.push(wd.0, EventMask::IGNORED, None);
                Ok(())
            }
            None => Err(io::ErrorKind::InvalidInput.into()),
        }
    }
}

fn sockets_in(dir: &Path) -> BTreeMap<OsString, u64> {
    use std::os::unix::fs::{DirEntryExt, FileTypeExt};
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    entries
        .filter(|e| e.file_type().is_ok_and(|t| t.is_socket()))
        .map(|e| (e.file_name(), e.ino()))
        .collect()
}

fn same_file(file: &std::fs::File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (file.metadata(), path.metadata()) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => false,
    }
}

const DROPPED: u32 = 0x1 | 0x2 | 0x4;
const ROOT_CHANGED: u32 = 0x20;
const ITEM_CREATED: u32 = 0x100;
const ITEM_REMOVED: u32 = 0x200;
const ITEM_RENAMED: u32 = 0x800;
const ITEM_MODIFIED: u32 = 0x1000;
const ITEM_IS_DIR: u32 = 0x2_0000;

/// What one directory's stream reports to.
struct DirWatch {
    id: i32,
    dir: PathBuf,
    mask: Arc<AtomicU32>,
    shared: Arc<Shared>,
}

/// inotify's events, in its order, for one entry's flags and whether the entry is there now.
fn events_of(flags: u32, there: bool) -> Vec<EventMask> {
    let mut out = Vec::new();
    let has = |f: u32| flags & f != 0;
    if !there {
        if has(ITEM_REMOVED) {
            out.push(EventMask::DELETE);
        } else if has(ITEM_RENAMED) {
            out.push(EventMask::MOVED_FROM);
        }
    } else {
        if has(ITEM_CREATED) {
            out.push(EventMask::CREATE);
        }
        if has(ITEM_RENAMED) {
            out.push(EventMask::MOVED_TO);
        }
        if has(ITEM_MODIFIED) {
            out.push(EventMask::MODIFY);
        }
        if has(ITEM_MODIFIED | ITEM_CREATED) && !has(ITEM_IS_DIR) {
            out.push(EventMask::CLOSE_WRITE);
        }
    }
    out
}

impl DirWatch {
    fn heard(&self, path: &Path, flags: u32) {
        if flags & DROPPED != 0 {
            self.shared.push(NO_WATCH, EventMask::Q_OVERFLOW, None);
            return;
        }
        let wanted = self.mask.load(Ordering::SeqCst);
        if flags & ROOT_CHANGED != 0 {
            let gone = if self.dir.exists() {
                return;
            } else {
                EventMask::DELETE_SELF | EventMask::MOVE_SELF
            };
            if gone.bits() & wanted != 0 {
                self.shared
                    .push(self.id, EventMask::from_bits(gone.bits() & wanted), None);
            }
            self.shared.push(self.id, EventMask::IGNORED, None);
            return;
        }
        if path.parent() != Some(self.dir.as_path()) {
            return;
        }
        let kind = if flags & ITEM_IS_DIR != 0 {
            EventMask::ISDIR.bits()
        } else {
            0
        };
        for ev in events_of(flags, path.symlink_metadata().is_ok()) {
            if ev.bits() & wanted != 0 {
                let mask = EventMask::from_bits(ev.bits() | kind);
                self.shared.push(self.id, mask, path.file_name());
            }
        }
    }
}

type Ref = *const c_void;

#[repr(C)]
struct Context {
    version: isize,
    info: *mut c_void,
    retain: Option<extern "C" fn(Ref) -> Ref>,
    release: Option<extern "C" fn(Ref)>,
    describe: Option<extern "C" fn(Ref) -> Ref>,
}

type Callback =
    extern "C" fn(Ref, *mut c_void, usize, *const *const c_char, *const u32, *const u64);

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFTypeArrayCallBacks: c_void;
    fn CFStringCreateWithFileSystemRepresentation(alloc: Ref, path: *const c_char) -> Ref;
    fn CFArrayCreate(alloc: Ref, values: *const Ref, n: isize, callbacks: Ref) -> Ref;
    fn CFRelease(r: Ref);
}

#[link(name = "CoreServices", kind = "framework")]
extern "C" {
    fn FSEventStreamCreate(
        alloc: Ref,
        callback: Callback,
        context: *const Context,
        paths: Ref,
        since: u64,
        latency: f64,
        flags: u32,
    ) -> *mut c_void;
    fn FSEventStreamSetDispatchQueue(stream: *mut c_void, queue: *mut c_void);
    fn FSEventStreamStart(stream: *mut c_void) -> u8;
    fn FSEventStreamStop(stream: *mut c_void);
    fn FSEventStreamInvalidate(stream: *mut c_void);
    fn FSEventStreamRelease(stream: *mut c_void);
}

extern "C" {
    fn dispatch_queue_create(label: *const c_char, attr: Ref) -> *mut c_void;
    fn dispatch_release(object: *mut c_void);
}

const SINCE_NOW: u64 = u64::MAX;
const NO_DEFER: u32 = 0x2;
const WATCH_ROOT: u32 = 0x4;
const FILE_EVENTS: u32 = 0x10;

extern "C" fn retain(info: Ref) -> Ref {
    // SAFETY: `info` is the pointer of an `Arc<DirWatch>` the stream holds.
    unsafe { Arc::increment_strong_count(info.cast::<DirWatch>()) };
    info
}

extern "C" fn release(info: Ref) {
    // SAFETY: gives back one count [`retain`] took.
    unsafe { Arc::decrement_strong_count(info.cast::<DirWatch>()) };
}

extern "C" fn heard(
    _: Ref,
    info: *mut c_void,
    n: usize,
    paths: *const *const c_char,
    flags: *const u32,
    _: *const u64,
) {
    // SAFETY: the stream holds a count on `info`, and both arrays hold `n` entries.
    let (watch, paths, flags) = unsafe {
        (
            &*info.cast::<DirWatch>(),
            std::slice::from_raw_parts(paths, n),
            std::slice::from_raw_parts(flags, n),
        )
    };
    for (path, flags) in paths.iter().zip(flags) {
        // SAFETY: each path is a NUL-terminated string for the length of the callback.
        let path = unsafe { CStr::from_ptr(*path) };
        watch.heard(Path::new(OsStr::from_bytes(path.to_bytes())), *flags);
    }
}

struct Stream(*mut c_void);

// SAFETY: a stream on a dispatch queue may be stopped from any thread.
unsafe impl Send for Stream {}

impl Stream {
    fn start(dir: &Path, watch: DirWatch) -> io::Result<Stream> {
        let c = std::ffi::CString::new(dir.as_os_str().as_bytes())?;
        let refused = || io::Error::other(format!("FSEvents refused {}", dir.display()));
        let watch = Arc::new(watch);
        let context = Context {
            version: 0,
            info: Arc::as_ptr(&watch) as *mut c_void,
            retain: Some(retain),
            release: Some(release),
            describe: None,
        };
        let null = std::ptr::null();
        // SAFETY: every reference made here is released here or owned by the returned stream;
        // the stream copies `context` and takes its own count on `watch`.
        unsafe {
            let path = CFStringCreateWithFileSystemRepresentation(null, c.as_ptr());
            if path.is_null() {
                return Err(refused());
            }
            let paths = CFArrayCreate(null, &path, 1, std::ptr::addr_of!(kCFTypeArrayCallBacks));
            CFRelease(path);
            if paths.is_null() {
                return Err(refused());
            }
            let flags = NO_DEFER | WATCH_ROOT | FILE_EVENTS;
            let raw = FSEventStreamCreate(null, heard, &context, paths, SINCE_NOW, 0.0, flags);
            CFRelease(paths);
            if raw.is_null() {
                return Err(refused());
            }
            let queue = dispatch_queue_create(c"file-watch".as_ptr(), null);
            FSEventStreamSetDispatchQueue(raw, queue);
            dispatch_release(queue);
            if FSEventStreamStart(raw) == 0 {
                FSEventStreamInvalidate(raw);
                FSEventStreamRelease(raw);
                return Err(refused());
            }
            Ok(Stream(raw))
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: a started stream this value owns, stopped once.
        unsafe {
            FSEventStreamStop(self.0);
            FSEventStreamInvalidate(self.0);
            FSEventStreamRelease(self.0);
        }
    }
}

#[cfg(test)]
mod tests;
