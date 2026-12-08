//! A portable directory watch for the `mail.arrived` source: which watched directories gained a
//! file since the last wait. One trait, two backends: inotify on Linux (close-write and
//! moved-to), and a listing comparison
//! everywhere else. The listing backend is correct anywhere a directory can be read; kqueue can
//! replace it on the BSDs and macOS behind the same trait without the source changing.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use runtime::sources::on_pool;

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

/// How long the listing backend waits between looks at the directories.
const STEP: Duration = Duration::from_millis(250);

type Seen = BTreeMap<PathBuf, BTreeSet<String>>;

/// The listing backend: each look compares the directories' file names with the last look.
#[derive(Debug, Default)]
pub struct ListingWatch {
    dirs: Seen,
}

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

impl Watch for ListingWatch {
    fn add(&mut self, dir: &Path) -> Result<(), String> {
        let now = names(dir)?;
        self.dirs.insert(dir.to_path_buf(), now);
        Ok(())
    }

    fn changed(&mut self) -> Changed<'_> {
        Box::pin(async move {
            loop {
                let seen = self.dirs.clone();
                let (out, listed) = on_pool("mail.listing", Arc::new(move || look(&seen)))
                    .await
                    .map_err(|e| e.to_string())?;
                // No await from here to the return: a dropped wait records nothing it did not deliver.
                self.dirs.extend(listed);
                if !out.is_empty() {
                    return Ok(out);
                }
                tokio::time::sleep(STEP).await; // clock-safe: paces the listing backend's looks on the source's own task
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
        let fd = inotify::Inotify::init().map_err(|e| format!("inotify: {e}"))?;
        let fd = tokio::io::unix::AsyncFd::new(fd).map_err(|e| format!("inotify: {e}"))?;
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

/// The platform's best watch: inotify on Linux, the listing backend elsewhere. Called on the
/// runtime that will await it.
pub fn platform() -> Result<Box<dyn Watch>, String> {
    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(InotifyWatch::new()?))
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(Box::new(ListingWatch::default()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn quiet(w: &mut dyn Watch) -> bool {
        tokio::time::timeout(Duration::from_millis(400), w.changed())
            .await
            .is_err()
    }

    async fn exercise(mut w: Box<dyn Watch>) {
        let dir = testkit::TempDir::new("watch");
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("old"), "x").unwrap();
        w.add(&a).unwrap();
        w.add(&b).unwrap();
        assert!(
            w.add(&dir.path().join("missing")).is_err(),
            "a missing directory is refused"
        );
        assert!(
            quiet(&mut *w).await,
            "a file there before the watch is not news"
        );
        std::fs::write(b.join("m1"), "x").unwrap();
        let got = w.changed().await.unwrap();
        assert_eq!(got, vec![(b.clone(), vec![Heard::file("m1")])]);
        assert!(quiet(&mut *w).await, "each arrival is reported once");
    }

    #[test_id(t0x01hn)]
    #[tokio::test]
    async fn the_listing_watch_reports_each_new_file_once_by_directory() {
        exercise(Box::new(ListingWatch::default())).await;
    }

    struct Woken(std::sync::mpsc::Sender<()>);

    impl std::task::Wake for Woken {
        fn wake(self: Arc<Self>) {
            let _ = self.0.send(());
        }
    }

    #[test_id(t2zgrlr)]
    #[tokio::test]
    async fn a_listing_wait_dropped_after_its_look_ran_still_reports_the_file() {
        let dir = testkit::TempDir::new("watch-drop");
        let a = dir.path().join("a");
        std::fs::create_dir_all(&a).unwrap();
        let m1 = vec![(a.clone(), vec![Heard::file("m1")])];
        // A look that answers within the first poll was delivered, not dropped: try again.
        let mut dropped = None;
        for _ in 0..100 {
            let _ = std::fs::remove_file(a.join("m1"));
            let mut w = ListingWatch::default();
            w.add(&a).unwrap();
            std::fs::write(a.join("m1"), "x").unwrap();
            let (tx, woken) = std::sync::mpsc::channel();
            let waker = std::task::Waker::from(Arc::new(Woken(tx)));
            let spilled = runtime::offload::spilled_total("mail.listing");
            let mut wait = w.changed();
            match wait
                .as_mut()
                .poll(&mut std::task::Context::from_waker(&waker))
            {
                std::task::Poll::Ready(got) => assert_eq!(got, Ok(m1.clone())),
                // A refused look waits on this runtime's timer: blocking for its wake would hang.
                std::task::Poll::Pending
                    if runtime::offload::spilled_total("mail.listing") > spilled =>
                {
                    assert_eq!(wait.await, Ok(m1.clone()));
                }
                std::task::Poll::Pending => {
                    woken.recv().expect("the finished look wakes the wait");
                    drop(wait);
                    dropped = Some(w);
                    break;
                }
            }
        }
        let w = dropped.expect("every look finished within its first poll");
        assert!(
            !w.dirs[&a].contains("m1"),
            "the dropped wait recorded a file it never delivered"
        );
        assert_eq!(look(&w.dirs).0, m1);
    }

    #[cfg(target_os = "linux")]
    #[test_id(t53q3zm)]
    #[tokio::test]
    async fn the_inotify_watch_reports_each_new_file_once_by_directory() {
        exercise(Box::new(InotifyWatch::new().unwrap())).await;
    }

    #[cfg(target_os = "linux")]
    #[test_id(tkhy3v8)]
    #[tokio::test]
    async fn the_inotify_watch_says_whether_a_heard_name_is_a_directory() {
        let dir = testkit::TempDir::new("watch-kind");
        let mut w = InotifyWatch::new().unwrap();
        w.add_all(dir.path()).unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let got = w.changed().await.unwrap();
        assert_eq!(
            got,
            vec![(
                dir.path().to_path_buf(),
                vec![Heard {
                    name: "sub".into(),
                    dir: true,
                    gone: false
                }]
            )]
        );
        std::fs::write(dir.path().join("f"), "x").unwrap();
        let got = w.changed().await.unwrap();
        assert!(
            got.iter()
                .all(|(_, hs)| !hs.is_empty() && hs.iter().all(|h| h.name == "f" && !h.dir)),
            "{got:?}"
        );
    }
}
