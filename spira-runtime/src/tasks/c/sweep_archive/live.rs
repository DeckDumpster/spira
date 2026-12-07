//! The incremental probe: which transcripts to look at, without walking the roots or reading the index.
//!
//! A [`Sweeper`] watches every directory under the transcript roots itself, so a pass looks at
//! what was written since the last one. Across a restart it looks at [`State::live`] (the
//! transcripts written in the last [`LIVE_SECS`]) and at the names a changed directory has gained.
//! A transcript idle longer than that, appended to while the runtime is stopped and never again,
//! is not found: nothing short of a stat of every source can see it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use inotify::{EventMask, Inotify, WatchDescriptor, WatchMask};
use serde::{Deserialize, Serialize};

use super::archive::{self, Paths};
use super::{Row, Snapshot, Source, WorktreeDir, PASS_MAX};

/// How long after its last write a transcript is still looked at when the runtime starts.
pub const LIVE_SECS: u64 = 24 * 3600;
/// A directory timestamp lags the clock by the kernel's coarse tick; this is well over it.
const SLACK_NS: u128 = 2_000_000_000;

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    /// When the set was last written: a directory changed after it may hold a new transcript.
    since_ns: u128,
    roots: Vec<PathBuf>,
    /// Rel to the mtime last seen; 0 until it has been looked at.
    live: BTreeMap<String, u64>,
}

#[derive(Default)]
struct Heard {
    files: BTreeSet<PathBuf>,
    dirs: BTreeSet<PathBuf>,
    /// Directories something happened in, for the reclaim window.
    touched: BTreeSet<PathBuf>,
    lost: bool,
}

struct Queue {
    inotify: Inotify,
    dirs: HashMap<WatchDescriptor, PathBuf>,
    heard: Heard,
}

impl Queue {
    fn drain(&mut self) {
        let mut buf = [0u8; 16 * 1024];
        loop {
            let events = match self.inotify.read_events(&mut buf) {
                Ok(events) => events,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return,
                Err(_) => {
                    self.heard.lost = true;
                    return;
                }
            };
            let mut any = false;
            for ev in events {
                any = true;
                if ev.mask.contains(EventMask::Q_OVERFLOW) {
                    self.heard.lost = true;
                }
                if ev.mask.contains(EventMask::IGNORED) {
                    self.dirs.remove(&ev.wd);
                    continue;
                }
                let (Some(dir), Some(name)) = (self.dirs.get(&ev.wd), ev.name) else { continue };
                self.heard.touched.insert(dir.clone());
                if ev.mask.intersects(EventMask::DELETE | EventMask::MOVED_FROM) {
                    continue;
                }
                let path = dir.join(name);
                if ev.mask.contains(EventMask::ISDIR) {
                    self.heard.dirs.insert(path);
                } else if path.extension().is_some_and(|x| x == "jsonl") {
                    self.heard.files.insert(path);
                }
            }
            if !any {
                return;
            }
        }
    }
}

/// The watch, and the thread that empties the kernel's bounded queue between passes. Dropping `_stop` ends the thread.
struct Watcher {
    queue: Arc<Mutex<Queue>>,
    _stop: UnixStream,
}

fn lock(queue: &Mutex<Queue>) -> MutexGuard<'_, Queue> {
    queue.lock().unwrap_or_else(|e| e.into_inner())
}

impl Watcher {
    fn new() -> Result<Watcher, String> {
        let inotify = Inotify::init().map_err(|e| format!("inotify: {e}"))?;
        let events = inotify.as_raw_fd();
        let queue = Arc::new(Mutex::new(Queue { inotify, dirs: HashMap::new(), heard: Heard::default() }));
        let (stop, stopped) = UnixStream::pair().map_err(|e| e.to_string())?;
        let held = queue.clone();
        std::thread::Builder::new()
            .name("sweep-archive-watch".into())
            .spawn(move || loop {
                let mut fds = [libc::pollfd { fd: events, events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: stopped.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
                // SAFETY: both descriptors are open: `held` owns the inotify one and this closure the other.
                let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
                if fds[1].revents != 0 || (ready < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted) {
                    return;
                }
                lock(&held).drain();
            })
            .map_err(|e| format!("sweep.archive watch thread: {e}"))?;
        Ok(Watcher { queue, _stop: stop })
    }

    fn add(&self, dir: &Path) -> Result<(), String> {
        let mut q = lock(&self.queue);
        let mask = WatchMask::MODIFY | WatchMask::CLOSE_WRITE | WatchMask::CREATE | WatchMask::MOVED_TO | WatchMask::MOVED_FROM | WatchMask::DELETE | WatchMask::ONLYDIR;
        match q.inotify.watches().add(dir, mask) {
            Ok(wd) => {
                q.dirs.insert(wd, dir.to_path_buf());
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("inotify watch {}: {e}", dir.display())),
        }
    }

    fn take(&self) -> Heard {
        let mut q = lock(&self.queue);
        q.drain();
        std::mem::take(&mut q.heard)
    }
}

/// A project directory named like a worktree's; `newest` is walked once, when the worktree is first found retired, then kept by events.
struct Worktree {
    name: String,
    dir: PathBuf,
    newest: Option<u64>,
}

#[derive(Default)]
pub struct Sweeper {
    watcher: Option<Watcher>,
    state: State,
    changed: bool,
    /// Rels to look at; one leaves when its record matches it.
    dirty: BTreeSet<String>,
    /// Rels carried over a restart, whose bodies are looked for once.
    unverified: BTreeSet<String>,
    worktrees: BTreeMap<String, Worktree>,
    missing_roots: BTreeSet<PathBuf>,
}

fn state_path(p: &Paths) -> PathBuf {
    p.archive.join("live.json")
}

fn roots(p: &Paths) -> Vec<(Option<&str>, &Path)> {
    std::iter::once((None, p.projects.as_path())).chain(p.extra.iter().map(|(label, root)| (Some(label.as_str()), root.as_path()))).collect()
}

/// Every rel `path` is a source or a directory under: one per root that holds it.
fn rels_of(p: &Paths, path: &Path) -> Vec<String> {
    roots(p)
        .into_iter()
        .filter_map(|(label, root)| {
            let under = path.strip_prefix(root).ok()?.to_string_lossy().into_owned();
            Some(label.map_or_else(|| under.clone(), |l| format!("{}/{l}/{under}", archive::EXTRA_PREFIX)))
        })
        .collect()
}

fn since_epoch() -> std::time::Duration {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default()
}

impl Sweeper {
    /// The transcripts a pass must decide on, and the retired worktrees' directories. The first
    /// call is the pass after a start. A watch that cannot be kept falls back to the full walk.
    pub fn observe(&mut self, p: &Paths) -> Result<Snapshot, String> {
        let now = since_epoch();
        let found = match &self.watcher {
            Some(w) => {
                let heard = w.take();
                if heard.lost {
                    self.reconcile(p)
                } else {
                    self.hear(p, heard)
                }
            }
            None => self.start(p),
        };
        if let Err(why) = found {
            eprintln!("spira-runtime: sweep.archive: {why}; walking every root");
            *self = Sweeper::default();
            return Ok(archive::observe(p));
        }
        let snapshot = self.look(p, now.as_secs());
        self.save(p, now.as_nanos(), now.as_secs())?;
        Ok(snapshot)
    }

    fn mark(&mut self, rel: String) {
        self.changed |= !self.state.live.contains_key(&rel);
        self.state.live.entry(rel.clone()).or_insert(0);
        self.dirty.insert(rel);
    }

    /// Watches `dir` and everything below, then lists it, so a write between the two is heard or listed.
    fn adopt(&mut self, p: &Paths, dir: &Path, since: Option<u128>) -> Result<(), String> {
        let Some(w) = &self.watcher else { return Ok(()) };
        w.add(dir)?;
        let Some(entries) = archive::list(dir) else { return Ok(()) };
        if roots(p).iter().any(|(_, root)| dir.parent() == Some(root)) {
            let prefix = archive::prefix(&p.worktree_root);
            let name = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
            if name.starts_with(&prefix) {
                for key in rels_of(p, dir) {
                    self.worktrees.insert(key, Worktree { name: name.clone(), dir: dir.to_path_buf(), newest: None });
                }
            }
        }
        let gained = since.is_none_or(|s| archive::stat(dir).ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).is_none_or(|t| t.as_nanos() + SLACK_NS >= s));
        let mut names = vec![];
        for e in entries {
            match e.file_type() {
                Ok(t) if t.is_dir() => self.adopt(p, &e.path(), since)?,
                Ok(_) if gained && e.path().extension().is_some_and(|x| x == "jsonl") => names.push(e.path()),
                _ => {}
            }
        }
        if names.is_empty() {
            return Ok(());
        }
        for key in rels_of(p, dir) {
            let known: BTreeSet<std::ffi::OsString> = match since {
                Some(_) => [p.records(), p.pending()].iter().filter_map(|r| archive::list(&r.join(&key))).flatten().map(|e| e.file_name()).collect(),
                None => BTreeSet::new(),
            };
            for path in &names {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                if !known.contains(std::ffi::OsStr::new(&format!("{name}.json"))) {
                    self.mark(if key.is_empty() { name.into_owned() } else { format!("{}/{name}", key.trim_end_matches('/')) });
                }
            }
        }
        Ok(())
    }

    fn start(&mut self, p: &Paths) -> Result<(), String> {
        let held: Option<State> = archive::read(&state_path(p)).ok().and_then(|b| serde_json::from_slice(&b).ok());
        let Some(held) = held else { return self.reconcile(p) };
        self.watcher = Some(Watcher::new()?);
        self.state = held;
        self.dirty = self.state.live.keys().cloned().collect();
        self.unverified = self.dirty.clone();
        for (_, root) in roots(p) {
            let known = self.state.roots.iter().any(|r| r == root);
            self.changed |= !known;
            self.root(p, root, known.then_some(self.state.since_ns))?;
        }
        Ok(())
    }

    fn root(&mut self, p: &Paths, root: &Path, since: Option<u128>) -> Result<(), String> {
        if archive::is_dir(root) {
            self.missing_roots.remove(root);
            self.adopt(p, root, since)
        } else {
            self.missing_roots.insert(root.to_path_buf());
            Ok(())
        }
    }

    /// The one whole walk, for an archive with no live set yet and a watch that lost events:
    /// every source is compared with the index, and each is given its record.
    fn reconcile(&mut self, p: &Paths) -> Result<(), String> {
        *self = Sweeper { watcher: Some(Watcher::new()?), changed: true, ..Sweeper::default() };
        for (_, root) in roots(p) {
            self.root(p, root, Some(u128::MAX))?;
        }
        let all = archive::observe(p);
        archive::record_all(p, &all.sources)?;
        let horizon = all.now.saturating_sub(LIVE_SECS);
        for src in &all.sources {
            let current = all.index.get(&src.rel).is_some_and(|r| r.bytes == src.size && r.mtime == src.mtime && r.body_exists);
            if !current {
                self.mark(src.rel.clone());
            } else if src.mtime >= horizon {
                self.state.live.insert(src.rel.clone(), src.mtime);
            }
        }
        Ok(())
    }

    fn hear(&mut self, p: &Paths, heard: Heard) -> Result<(), String> {
        for root in self.missing_roots.clone() {
            self.root(p, &root, None)?;
        }
        for dir in heard.dirs {
            self.adopt(p, &dir, None)?;
        }
        for file in heard.files {
            for rel in rels_of(p, &file) {
                self.mark(rel);
            }
        }
        for dir in heard.touched {
            let now = since_epoch().as_secs();
            for w in self.worktrees.values_mut().filter(|w| dir.starts_with(&w.dir)) {
                w.newest = w.newest.map(|_| now);
            }
        }
        Ok(())
    }

    /// The retired worktrees' directories. One is walked once, when first found retired, and
    /// what it holds unarchived is marked.
    fn retired(&mut self, p: &Paths) -> (Vec<String>, String, Vec<WorktreeDir>) {
        if self.worktrees.is_empty() {
            return Default::default();
        }
        let Some(live) = archive::live_slugs(&p.worktree_root) else { return Default::default() };
        let prefix = archive::prefix(&p.worktree_root);
        let (mut out, mut gone, mut found) = (vec![], vec![], vec![]);
        for (key, w) in self.worktrees.iter_mut().filter(|(_, w)| archive::retired(&w.name, &prefix, &live)) {
            if !archive::is_dir(&w.dir) {
                gone.push(key.clone());
                continue;
            }
            if w.newest.is_none() {
                let mut files = vec![];
                let mut newest = 0;
                archive::walk(&w.dir, &mut files, &mut newest);
                w.newest = Some(newest);
                found.extend(files.into_iter().filter_map(|f| Some(format!("{key}/{}", f.strip_prefix(&w.dir).ok()?.to_string_lossy()))));
            }
            out.push(WorktreeDir { key: key.clone(), name: w.name.clone(), newest: w.newest.unwrap_or_default() });
        }
        for key in gone {
            self.worktrees.remove(&key);
        }
        for rel in found {
            self.dirty.insert(rel);
        }
        (live, prefix, out)
    }

    /// Looks at the marked transcripts until one more than a pass can store is found stale.
    fn look(&mut self, p: &Paths, now: u64) -> Snapshot {
        let (live, prefix, dirs) = self.retired(p);
        let exists = roots(p).iter().any(|(_, root)| archive::is_dir(root));
        let horizon = now.saturating_sub(LIVE_SECS);
        let indexed = !self.dirty.is_empty() && archive::is_file(&p.index());
        let (mut sources, mut index) = (vec![], BTreeMap::new());
        for rel in self.dirty.clone() {
            if sources.len() > PASS_MAX {
                break;
            }
            let Some(m) = p.source(&rel).and_then(|s| archive::stat(&s).ok()).filter(|m| m.is_file()) else {
                self.dirty.remove(&rel);
                self.unverified.remove(&rel);
                self.changed |= self.state.live.remove(&rel).is_some();
                continue;
            };
            let (size, mtime) = (m.len(), archive::mtime_of(&m));
            let verify = self.unverified.remove(&rel);
            let record = if indexed { archive::record(p, &rel) } else { None };
            let matches = record.as_ref().is_some_and(|r| r.bytes == size && r.mtime == mtime);
            let body_exists = matches && (!verify || record.as_ref().is_some_and(|r| r.body.as_ref().is_some_and(|b| archive::is_file(b))));
            if body_exists {
                self.dirty.remove(&rel);
                if mtime < horizon {
                    self.changed |= self.state.live.remove(&rel).is_some();
                } else {
                    self.changed |= self.state.live.insert(rel, mtime) != Some(mtime);
                }
                continue;
            }
            if verify {
                self.unverified.insert(rel.clone());
            }
            self.changed |= self.state.live.insert(rel.clone(), mtime) != Some(mtime);
            if let Some(r) = record {
                index.insert(rel.clone(), Row { bytes: r.bytes, mtime: r.mtime, body_exists: false });
            }
            sources.push(Source { rel, size, mtime });
        }
        let unindexed = archive::list(&p.pending()).is_some_and(|mut l| l.next().is_some());
        Snapshot { sources, index, projects_dir_exists: exists, projects_dir_configured: p.projects != p.default_projects, live, prefix, dirs, now, unindexed }
    }

    fn save(&mut self, p: &Paths, now_ns: u128, now: u64) -> Result<(), String> {
        if !std::mem::take(&mut self.changed) {
            return Ok(());
        }
        let horizon = now.saturating_sub(LIVE_SECS);
        let dirty = &self.dirty;
        self.state.live.retain(|rel, mtime| *mtime >= horizon || dirty.contains(rel));
        self.state.since_ns = now_ns;
        self.state.roots = roots(p).into_iter().map(|(_, root)| root.to_path_buf()).collect();
        let bytes = serde_json::to_vec(&self.state).map_err(|e| e.to_string())?;
        archive::write_atomic("live", &state_path(p), &bytes).map_err(|e| format!("{}: {e}", state_path(p).display()))
    }
}
