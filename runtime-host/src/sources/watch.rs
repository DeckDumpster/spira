//! A portable directory watch for the `mail.arrived` source: which watched directories gained a
//! file since the last wait. One trait, two backends: inotify on Linux (close-write and
//! moved-to), and elsewhere a listing comparison made only when kqueue says a directory changed.

use std::collections::BTreeMap;
#[cfg(any(test, not(target_os = "linux")))]
use std::collections::BTreeSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
#[cfg(any(test, not(target_os = "linux")))]
use std::sync::Arc;

#[cfg(any(test, not(target_os = "linux")))]
use runtime::offload::Pool;
#[cfg(any(test, not(target_os = "linux")))]
use runtime::sources::on_pool_over;

/// Each watched directory that gained files, with their names, in directory order. A directory
/// with no names is one whose events were lost: anything in it may have changed.
pub type Changes = Vec<(PathBuf, Vec<Heard>)>;

/// One name heard in a watched directory. `dir` is true for a directory entry created, deleted or
/// renamed; an empty `name` is the watched directory itself. `gone` is true for a file deleted or renamed away.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heard {
    pub name: String,
    pub dir: bool,
    pub gone: bool,
}

impl Heard {
    pub fn file(name: impl Into<String>) -> Self {
        Heard {
            name: name.into(),
            dir: false,
            gone: false,
        }
    }
}

impl From<&str> for Heard {
    fn from(name: &str) -> Self {
        Heard::file(name)
    }
}

pub type Changed<'a> = Pin<Box<dyn Future<Output = Result<Changes, String>> + Send + 'a>>;

/// Directories watched for new files.
pub trait Watch: Send {
    /// Starts watching `dir`. A directory that does not exist is refused, naming it.
    fn add(&mut self, dir: &Path) -> Result<(), String>;

    /// Like [`Watch::add`], and also reports a name created, deleted or renamed away. A backend
    /// that cannot see those reports only what `add` does.
    fn add_all(&mut self, dir: &Path) -> Result<(), String> {
        self.add(dir)
    }

    /// Resolves with each watched directory that gained a file since the last answer, with the
    /// names of the files that arrived, in directory order. Never resolves with an empty answer.
    /// A call dropped before it resolves loses nothing.
    fn changed(&mut self) -> Changed<'_>;
}

/// What the kernel's change notice says: a watched directory changed, or notices were lost.
#[cfg(any(test, not(target_os = "linux")))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    Dir(PathBuf),
    Lost,
}

/// Where [`ListingWatch`] hears that a watched directory changed.
#[cfg(any(test, not(target_os = "linux")))]
pub trait Notices: Send {
    /// Starts noticing `dir`.
    fn add(&mut self, dir: &Path) -> Result<(), String>;
    /// Resolves with the notices that arrived, at least one. A call dropped before it resolves
    /// loses nothing.
    fn next(&mut self) -> Pin<Box<dyn Future<Output = Result<Vec<Notice>, String>> + Send + '_>>;
}

#[cfg(any(test, not(target_os = "linux")))]
type Seen = BTreeMap<PathBuf, BTreeSet<String>>;

/// The listing backend: a directory's file names are compared with the last listing only when its
/// notice has fired.
#[cfg(any(test, not(target_os = "linux")))]
pub struct ListingWatch<N> {
    notices: N,
    dirs: Seen,
    noticed: BTreeSet<PathBuf>,
    lost: bool,
    pool: Arc<Pool>,
}

#[cfg(any(test, not(target_os = "linux")))]
impl<N: Notices> ListingWatch<N> {
    pub fn new(notices: N) -> Self {
        Self::over(notices, Pool::global())
    }

    /// Lists on `pool` rather than the global offload pool.
    pub fn over(notices: N, pool: Arc<Pool>) -> Self {
        ListingWatch {
            notices,
            dirs: Seen::new(),
            noticed: BTreeSet::new(),
            lost: false,
            pool,
        }
    }
}

#[cfg(any(test, not(target_os = "linux")))]
fn names(dir: &Path) -> Result<BTreeSet<String>, String> {
    let rd = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(rd
        .flatten()
        .filter(|e| e.path().is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect())
}

/// Reads only: the pool runs a look to the end even when its wait was dropped. Returns the
/// files new since `seen` and the listing of each directory it could read.
#[cfg(any(test, not(target_os = "linux")))]
fn look(seen: &Seen) -> (Changes, Seen) {
    let (mut fresh, mut listed) = (vec![], Seen::new());
    for (dir, seen) in seen {
        let Ok(now) = names(dir) else { continue };
        let new: Vec<Heard> = now.difference(seen).map(Heard::file).collect();
        if !new.is_empty() {
            fresh.push((dir.clone(), new));
        }
        listed.insert(dir.clone(), now);
    }
    (fresh, listed)
}

#[cfg(any(test, not(target_os = "linux")))]
impl<N: Notices> Watch for ListingWatch<N> {
    fn add(&mut self, dir: &Path) -> Result<(), String> {
        names(dir)?;
        self.notices.add(dir)?;
        self.dirs.insert(dir.to_path_buf(), names(dir)?);
        Ok(())
    }

    fn changed(&mut self) -> Changed<'_> {
        Box::pin(async move {
            loop {
                if self.noticed.is_empty() && !self.lost {
                    for notice in self.notices.next().await? {
                        match notice {
                            Notice::Dir(dir) => {
                                self.noticed.insert(dir);
                            }
                            Notice::Lost => self.lost = true,
                        }
                    }
                }
                let due: Seen = self
                    .dirs
                    .iter()
                    .filter(|(dir, _)| self.noticed.contains(*dir))
                    .map(|(dir, names)| (dir.clone(), names.clone()))
                    .collect();
                let (out, listed) =
                    on_pool_over(&self.pool, "mail.listing", Arc::new(move || look(&due)))
                        .await
                        .map_err(|e| e.to_string())?;
                // No await from here to the return: a dropped wait records nothing it did not deliver.
                self.dirs.extend(listed);
                self.noticed.clear();
                if std::mem::take(&mut self.lost) {
                    return Ok(self.dirs.keys().map(|d| (d.clone(), vec![])).collect());
                }
                if !out.is_empty() {
                    return Ok(out);
                }
            }
        })
    }
}

/// The notices for kevents given as (ident, errored): an error is lost notices, an ident that is
/// no watched directory is nothing.
#[cfg(any(test, not(target_os = "linux")))]
fn notices_of(heard: &[(usize, bool)], dirs: &BTreeMap<usize, PathBuf>) -> Vec<Notice> {
    heard
        .iter()
        .filter_map(|(ident, errored)| {
            if *errored {
                return Some(Notice::Lost);
            }
            dirs.get(ident).cloned().map(Notice::Dir)
        })
        .collect()
}

/// kqueue: one vnode filter on each watched directory, on a descriptor the runtime's reactor
/// watches.
#[cfg(not(target_os = "linux"))]
pub struct Kqueue {
    fd: tokio::io::unix::AsyncFd<std::os::fd::OwnedFd>,
    dirs: BTreeMap<usize, (std::fs::File, PathBuf)>,
}

#[cfg(not(target_os = "linux"))]
impl Kqueue {
    /// Must be called on the runtime that will await [`Notices::next`].
    pub fn new() -> Result<Self, String> {
        use std::os::fd::{FromRawFd, OwnedFd};
        // SAFETY: kqueue() returns a new descriptor that nothing else owns, or -1.
        let raw = unsafe { libc::kqueue() };
        if raw < 0 {
            return Err(format!("kqueue: {}", std::io::Error::last_os_error()));
        }
        // SAFETY: `raw` is open and owned only here.
        let owned = unsafe { OwnedFd::from_raw_fd(raw) };
        // SAFETY: `owned` owns the kqueue descriptor for the life of the AsyncFd.
        let fd = unsafe {
            tokio::io::unix::AsyncFd::register_with_interest(owned, tokio::io::Interest::READABLE)
        }
        .map_err(|e| format!("kqueue: {e}"))?;
        Ok(Kqueue {
            fd,
            dirs: BTreeMap::new(),
        })
    }
}

#[cfg(not(target_os = "linux"))]
impl Notices for Kqueue {
    fn add(&mut self, dir: &Path) -> Result<(), String> {
        use std::os::fd::AsRawFd;
        if self.dirs.values().any(|(_, known)| known == dir) {
            return Ok(());
        }
        let file = std::fs::File::open(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        // SAFETY: an all-zero kevent is valid; the fields kqueue reads are set below.
        let mut change: libc::kevent = unsafe { std::mem::zeroed() };
        change.ident = file.as_raw_fd() as _;
        change.filter = libc::EVFILT_VNODE as _;
        change.flags = (libc::EV_ADD | libc::EV_CLEAR) as _;
        change.fflags = (libc::NOTE_WRITE
            | libc::NOTE_EXTEND
            | libc::NOTE_LINK
            | libc::NOTE_RENAME
            | libc::NOTE_DELETE) as _;
        // SAFETY: one valid change, no event list.
        let n = unsafe {
            libc::kevent(
                self.fd.get_ref().as_raw_fd(),
                &change,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        };
        if n < 0 {
            return Err(format!(
                "kqueue watch {}: {}",
                dir.display(),
                std::io::Error::last_os_error()
            ));
        }
        self.dirs
            .insert(file.as_raw_fd() as usize, (file, dir.to_path_buf()));
        Ok(())
    }

    fn next(&mut self) -> Pin<Box<dyn Future<Output = Result<Vec<Notice>, String>> + Send + '_>> {
        use std::os::fd::AsRawFd;
        Box::pin(async move {
            loop {
                let mut ready = self
                    .fd
                    .readable()
                    .await
                    .map_err(|e| format!("kqueue: {e}"))?;
                // SAFETY: an all-zero kevent is valid; kqueue overwrites the ones it returns.
                let mut events: [libc::kevent; 64] = unsafe { std::mem::zeroed() };
                let none = libc::timespec {
                    tv_sec: 0,
                    tv_nsec: 0,
                };
                // SAFETY: the list holds 64 events and the zero timeout never blocks.
                let n = unsafe {
                    libc::kevent(
                        self.fd.get_ref().as_raw_fd(),
                        std::ptr::null(),
                        0,
                        events.as_mut_ptr(),
                        events.len() as _,
                        &none,
                    )
                };
                if n < 0 {
                    return Err(format!("kqueue: {}", std::io::Error::last_os_error()));
                }
                if n as usize == events.len() {
                    ready.retain_ready();
                } else {
                    ready.clear_ready();
                }
                let heard: Vec<(usize, bool)> = events[..n as usize]
                    .iter()
                    .map(|ev| (ev.ident, ev.flags & libc::EV_ERROR != 0))
                    .collect();
                let by_ident: BTreeMap<usize, PathBuf> = self
                    .dirs
                    .iter()
                    .map(|(id, (_, dir))| (*id, dir.clone()))
                    .collect();
                let out = notices_of(&heard, &by_ident);
                if !out.is_empty() {
                    return Ok(out);
                }
            }
        })
    }
}

/// The inotify backend: the descriptor is registered with the runtime's reactor, so a quiet
/// mailbox costs no wake-ups.
#[cfg(target_os = "linux")]
pub struct InotifyWatch {
    fd: tokio::io::unix::AsyncFd<inotify::Inotify>,
    dirs: BTreeMap<i32, PathBuf>,
    buf: Vec<u8>,
}

/// Every event already queued on `fd`, by directory; ends at `WouldBlock`.
#[cfg(target_os = "linux")]
fn drain(
    fd: &mut inotify::Inotify,
    buf: &mut [u8],
    dirs: &BTreeMap<i32, PathBuf>,
) -> Result<Changes, String> {
    let mut by_dir: BTreeMap<PathBuf, Vec<Heard>> = BTreeMap::new();
    let mut overflow = false;
    loop {
        let events = match fd.read_events(buf) {
            Ok(ev) => ev,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(e) => return Err(format!("inotify read: {e}")),
        };
        let mut any = false;
        for ev in events {
            any = true;
            overflow |= ev.mask.contains(inotify::EventMask::Q_OVERFLOW);
            let Some(dir) = dirs.get(&ev.wd.get_watch_descriptor_id()) else {
                continue;
            };
            let name = ev
                .name
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let entry_event = inotify::EventMask::CREATE
                | inotify::EventMask::DELETE
                | inotify::EventMask::MOVED_FROM
                | inotify::EventMask::MOVED_TO;
            let dir_entry =
                ev.mask.contains(inotify::EventMask::ISDIR) && ev.mask.intersects(entry_event);
            let gone = !dir_entry
                && ev
                    .mask
                    .intersects(inotify::EventMask::DELETE | inotify::EventMask::MOVED_FROM);
            by_dir.entry(dir.clone()).or_default().push(Heard {
                name,
                dir: dir_entry,
                gone,
            });
        }
        if !any {
            break;
        }
    }
    if overflow {
        for dir in dirs.values() {
            by_dir.entry(dir.clone()).or_default();
        }
    }
    Ok(by_dir.into_iter().collect())
}

#[cfg(target_os = "linux")]
impl InotifyWatch {
    fn add_masked(&mut self, dir: &Path, mask: inotify::WatchMask) -> Result<(), String> {
        if !dir.is_dir() {
            return Err(format!("{}: not a directory", dir.display()));
        }
        let wd = self
            .fd
            .get_ref()
            .watches()
            .add(dir, mask)
            .map_err(|e| format!("inotify watch {}: {e}", dir.display()))?;
        self.dirs
            .insert(wd.get_watch_descriptor_id(), dir.to_path_buf());
        Ok(())
    }

    /// Must be called on the runtime that will await [`Watch::changed`].
    pub fn new() -> Result<Self, String> {
        let fd = inotify::Inotify::init()
            .map_err(|e| format!("inotify: {}", file_watch::explain(&e)))?;
        // SAFETY: `fd` owns the inotify descriptor for the life of the AsyncFd.
        let fd = unsafe {
            tokio::io::unix::AsyncFd::register_with_interest(fd, tokio::io::Interest::READABLE)
        }
        .map_err(|e| format!("inotify: {e}"))?;
        Ok(InotifyWatch {
            fd,
            dirs: BTreeMap::new(),
            buf: vec![0; 64 * 1024],
        })
    }
}

#[cfg(target_os = "linux")]
impl Watch for InotifyWatch {
    fn add(&mut self, dir: &Path) -> Result<(), String> {
        self.add_masked(
            dir,
            inotify::WatchMask::CLOSE_WRITE | inotify::WatchMask::MOVED_TO,
        )
    }

    fn add_all(&mut self, dir: &Path) -> Result<(), String> {
        self.add_masked(
            dir,
            inotify::WatchMask::CLOSE_WRITE
                | inotify::WatchMask::MOVED_TO
                | inotify::WatchMask::CREATE
                | inotify::WatchMask::DELETE
                | inotify::WatchMask::MOVED_FROM,
        )
    }

    fn changed(&mut self) -> Changed<'_> {
        Box::pin(async move {
            loop {
                let mut ready = self
                    .fd
                    .readable_mut()
                    .await
                    .map_err(|e| format!("inotify: {e}"))?;
                let out = drain(ready.get_inner_mut(), &mut self.buf, &self.dirs)?;
                ready.clear_ready();
                if !out.is_empty() {
                    return Ok(out);
                }
            }
        })
    }
}

/// The platform's best watch: inotify on Linux, kqueue's notices over the listing comparison elsewhere. Called on the
/// runtime that will await it.
pub fn platform() -> Result<Box<dyn Watch>, String> {
    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(InotifyWatch::new()?))
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(Box::new(ListingWatch::new(Kqueue::new()?)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(ty0alr6)]
    #[test]
    fn a_name_heard_by_the_listing_is_a_file_that_arrived() {
        assert_eq!(
            Heard::from("m1"),
            Heard {
                name: "m1".into(),
                dir: false,
                gone: false
            }
        );
    }

    struct Given(tokio::sync::mpsc::UnboundedReceiver<Notice>);

    impl Notices for Given {
        fn add(&mut self, _: &Path) -> Result<(), String> {
            Ok(())
        }
        fn next(
            &mut self,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<Notice>, String>> + Send + '_>> {
            Box::pin(async move {
                let first = self.0.recv().await.ok_or("notices closed")?;
                let mut all = vec![first];
                while let Ok(more) = self.0.try_recv() {
                    all.push(more);
                }
                Ok(all)
            })
        }
    }

    #[test_id(t8zc5ge)]
    #[tokio::test(start_paused = true)]
    async fn a_directory_is_listed_only_when_its_notice_fires() {
        let dir = testkit::TempDir::new("watch-notice");
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut watch = ListingWatch::new(Given(rx));
        watch.add(dir.path()).unwrap();
        std::fs::write(dir.path().join("m1"), b"x").unwrap();
        tokio::select! {
            heard = watch.changed() => panic!("looked without a notice: {heard:?}"),
            () = tokio::time::sleep(std::time::Duration::from_secs(2)) => {}
        }
        tx.send(Notice::Dir(dir.path().to_path_buf())).unwrap();
        let heard = watch.changed().await.unwrap();
        assert_eq!(
            heard,
            vec![(dir.path().to_path_buf(), vec![Heard::file("m1")])]
        );
    }

    #[test_id(twwkpk8)]
    #[tokio::test(start_paused = true)]
    async fn lost_notices_report_each_directory_with_no_names() {
        let dir = testkit::TempDir::new("watch-lost");
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut watch = ListingWatch::new(Given(rx));
        watch.add(dir.path()).unwrap();
        tx.send(Notice::Lost).unwrap();
        let heard = watch.changed().await.unwrap();
        assert_eq!(heard, vec![(dir.path().to_path_buf(), vec![])]);
    }

    #[test_id(tcrcybi)]
    #[tokio::test(start_paused = true)]
    async fn a_wait_dropped_while_listing_loses_the_notice() {
        let dir = testkit::TempDir::new("watch-dropped");
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let pool = Pool::new(1, 4);
        let (hold, held) = std::sync::mpsc::channel::<()>();
        let busy = pool
            .offload("test.hold", None, move || held.recv())
            .unwrap();
        let mut watch = ListingWatch::over(Given(rx), pool);
        watch.add(dir.path()).unwrap();
        std::fs::write(dir.path().join("m1"), b"x").unwrap();
        tx.send(Notice::Dir(dir.path().to_path_buf())).unwrap();
        {
            let mut wait = watch.changed();
            assert!(futures_poll_once(&mut wait).is_none());
        }
        hold.send(()).unwrap();
        busy.await.unwrap().unwrap();
        let heard = watch.changed().await.unwrap();
        assert_eq!(
            heard,
            vec![(dir.path().to_path_buf(), vec![Heard::file("m1")])]
        );
    }

    fn futures_poll_once<F: Future + Unpin>(f: &mut F) -> Option<F::Output> {
        let waker = std::task::Waker::noop();
        match Pin::new(f).poll(&mut std::task::Context::from_waker(waker)) {
            std::task::Poll::Ready(v) => Some(v),
            std::task::Poll::Pending => None,
        }
    }

    #[test_id(t00cqnd)]
    #[tokio::test]
    async fn an_error_event_is_lost_notices_and_an_unknown_ident_is_nothing() {
        let dirs = BTreeMap::from([(7, PathBuf::from("d"))]);
        assert_eq!(
            notices_of(&[(7, false), (9, false), (3, true)], &dirs),
            vec![Notice::Dir("d".into()), Notice::Lost]
        );
    }
}
