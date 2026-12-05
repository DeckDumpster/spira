//! The real `file.changed` source: one watch over the union of the files and directories every
//! task row declares, one `file.changed` per drained batch. The source knows nothing of who
//! consumes it; the engine's subscriptions match the paths to the tasks that declared them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use runtime::event::{FileChanged, FileIndex, FILE_STREAM};
use runtime::host::Submit;
use runtime::sources::{on_pool, Running, Source};
use tokio::sync::mpsc;

use super::watch::{Changes, Watch};

/// The filesystem questions the placement table asks, so a test can count them.
trait Disk: Send + Sync {
    fn is_dir(&self, p: &Path) -> bool;
    fn exists(&self, p: &Path) -> bool;
}

struct Real;

impl Disk for Real {
    fn is_dir(&self, p: &Path) -> bool {
        p.is_dir()
    }
    fn exists(&self, p: &Path) -> bool {
        p.exists()
    }
}

/// What the source keeps to tell a rewrite from a change: the digest each content-only file held when it was last heard.
#[derive(Default)]
struct Content {
    only: BTreeSet<PathBuf>,
    seen: BTreeMap<String, u64>,
}

fn digest(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

/// The digest of each content-only file `changes` names, read on the pool: `None` for one that cannot be read now.
async fn digests_of(changes: &Changes, content: &Content) -> BTreeMap<String, Option<u64>> {
    let named: Vec<String> = changes.iter().flat_map(|(dir, heard)| heard.iter().map(move |h| dir.join(&h.name))).filter(|p| content.only.contains(p)).map(|p| p.to_string_lossy().into_owned()).collect();
    if named.is_empty() {
        return BTreeMap::new();
    }
    on_pool(FILE_STREAM, Arc::new(move || read_digests(&named))).await.unwrap_or_default()
}

fn read_digests(named: &[String]) -> BTreeMap<String, Option<u64>> {
    named.iter().map(|p| (p.clone(), std::fs::read(p).ok().map(|b| digest(&b)))).collect()
}

/// How long the source backs off after its watch fails.
const BACKOFF: Duration = Duration::from_millis(500);

pub struct FileChanges {
    /// Every declared file or directory.
    pub declared: Vec<PathBuf>,
    /// Declared files whose change is their content: a rewrite with the content they held is no change.
    pub content_only: Vec<PathBuf>,
    /// Where the stamps of what was last delivered are kept across a restart; `None` keeps none.
    pub stamps: Option<PathBuf>,
}

impl Source for FileChanges {
    fn name(&self) -> &str {
        FILE_STREAM
    }

    fn run(self: Box<Self>, tx: mpsc::Sender<Submit>) -> Running {
        Box::pin(async move {
            if tx.is_closed() {
                return;
            }
            match super::watch::platform() {
                Ok(watch) => run_on(&self.declared, &self.content_only, self.stamps.as_deref(), watch, tx, &Real).await,
                Err(e) => say(e).await,
            }
        })
    }
}

async fn say(what: String) {
    let _ = on_pool(FILE_STREAM, Arc::new(move || eprintln!("spira-runtime: source {FILE_STREAM}: {what}"))).await;
}

/// The directory to watch for `declared`: itself when it is one, else its nearest existing ancestor,
/// so a path not made yet is heard when it is.
fn watched_dir(declared: &Path, disk: &dyn Disk) -> Option<PathBuf> {
    declared.ancestors().find(|p| disk.is_dir(p)).map(Path::to_path_buf)
}

/// The change one drained batch is, or `None` when nothing in it was declared or every path
/// was a rewrite with the content it held. A directory answered with no names lost its events,
/// so the whole change is an overflow.
fn batch(changes: Changes, declared: &FileIndex, seq: u64, content: &mut Content, digests: &BTreeMap<String, Option<u64>>) -> Option<FileChanged> {
    let overflow = changes.iter().any(|(_, names)| names.is_empty());
    let mut heard: BTreeMap<String, bool> = BTreeMap::new();
    for (dir, names) in changes {
        for name in names {
            let path = dir.join(name.name).to_string_lossy().into_owned();
            if declared.covers(&path) {
                *heard.entry(path).or_insert(true) &= name.gone;
            }
        }
    }
    let (mut gone, mut unchanged) = (vec![], vec![]);
    for (path, only_removed) in &heard {
        if *only_removed {
            content.seen.remove(path);
            gone.push(path.clone());
        } else if content.only.contains(Path::new(path)) {
            match digests.get(path).copied().flatten() {
                Some(now) if content.seen.insert(path.clone(), now) == Some(now) => unchanged.push(path.clone()),
                Some(_) => {}
                None => {
                    content.seen.remove(path);
                }
            }
        }
    }
    let moved = heard.len() > unchanged.len();
    (overflow || moved).then(|| FileChanged { seq, paths: heard.into_keys().collect(), overflow, unchanged, gone })
}

/// Every declared path and each of its ancestors: the paths whose creation, removal or rename
/// can move a placement.
fn reaches_of(declared: &[PathBuf]) -> BTreeSet<PathBuf> {
    declared.iter().flat_map(|d| d.ancestors()).map(Path::to_path_buf).collect()
}

/// Whether a batch can have moved a placement: an overflow, a nameless event (a watched
/// directory went away), or a directory entry made, removed or renamed at a path in `reaches`.
fn moves(changes: &Changes, reaches: &BTreeSet<PathBuf>) -> bool {
    changes.iter().any(|(dir, heard)| heard.is_empty() || heard.iter().any(|h| h.name.is_empty() || (h.dir && reaches.contains(&dir.join(&h.name)))))
}

type Shared = Arc<tokio::sync::Mutex<Box<dyn Watch>>>;

/// Watches `dir` for creations and deletions too; a directory that cannot be watched is said once on stderr.
async fn add(watch: &Shared, dir: PathBuf) {
    let (w, d) = (watch.clone(), dir.clone());
    let added = on_pool(FILE_STREAM, Arc::new(move || w.blocking_lock().add_all(&d))).await.map_err(|e| e.to_string()).and_then(|r| r);
    if let Err(e) = added {
        say(format!("{}: not watched: {e}", dir.display())).await;
    }
}

fn watching(declared: &[PathBuf], disk: &dyn Disk) -> BTreeMap<PathBuf, PathBuf> {
    declared.iter().filter_map(|d| watched_dir(d, disk).map(|w| (d.clone(), w))).collect()
}

/// Runs the source over `declared` on `watch` until `tx` closes. The placement table is rebuilt
/// only for a batch that [`moves`] it; any other batch costs the match in [`batch`]. A path whose directory cannot be
/// watched is said once on stderr and left out; the rest are still watched. A declared path not
/// made yet is watched through its nearest existing ancestor and moves down as the path is made.
pub async fn run(declared: &[PathBuf], watch: Box<dyn Watch>, tx: mpsc::Sender<Submit>) {
    run_with(declared, &[], watch, tx).await
}

/// [`run`] with `content_only` files: a write that leaves one holding the content it held wakes nobody.
pub async fn run_with(declared: &[PathBuf], content_only: &[PathBuf], watch: Box<dyn Watch>, tx: mpsc::Sender<Submit>) {
    run_on(declared, content_only, None, watch, tx, &Real).await
}

/// [`run_with`] that, at start, delivers what changed on disk since the stamps kept at `stamps` and keeps them current after.
pub async fn run_stamped(declared: &[PathBuf], content_only: &[PathBuf], stamps: &Path, watch: Box<dyn Watch>, tx: mpsc::Sender<Submit>) {
    run_on(declared, content_only, Some(stamps), watch, tx, &Real).await
}

/// [`run`] on `disk`. Rebuilds the placement table for an overflow, a nameless event, or a
/// directory entry created, deleted or renamed at a declared path or one of its ancestors.
async fn run_on(declared: &[PathBuf], content_only: &[PathBuf], stamps: Option<&Path>, watch: Box<dyn Watch>, tx: mpsc::Sender<Submit>, disk: &dyn Disk) {
    let watch: Shared = Arc::new(tokio::sync::Mutex::new(watch));
    let mut placed = watching(declared, disk);
    for dir in placed.values().collect::<BTreeSet<_>>() {
        add(&watch, dir.clone()).await;
    }
    let reaches = reaches_of(declared);
    let index = FileIndex::of(declared.iter().cloned());
    let mut content = Content { only: content_only.iter().cloned().collect(), ..Content::default() };
    let mut seq = 0;
    let mut kept = None;
    if let Some(file) = stamps {
        let Some((stamped, start)) = start_delivery(declared, content_only, file).await else {
            return;
        };
        for (path, stamp) in &stamped {
            if let Some(sum) = stamp.strip_prefix(SUM) {
                content.seen.insert(path.clone(), u64::from_str_radix(sum, 16).unwrap_or_default());
            }
        }
        if let Some(change) = start {
            seq += 1;
            if tx.send(change.submit()).await.is_err() {
                return;
            }
        }
        save(file, &stamped).await;
        kept = Some((file, stamped));
    }
    loop {
        let changed = {
            let mut guard = watch.lock().await;
            tokio::select! {
                _ = tx.closed() => return,
                c = guard.changed() => c,
            }
        };
        let changed = match changed {
            Ok(c) => c,
            Err(e) => {
                say(e).await;
                tokio::time::sleep(BACKOFF).await; // clock-safe: backs off a failing watch on the source's own task
                continue;
            }
        };
        let (now, arrived) = if moves(&changed, &reaches) {
            let now = watching(declared, disk);
            let deeper: Vec<&PathBuf> = now.iter().filter(|(d, w)| placed.get(*d) != Some(*w)).map(|(d, _)| d).collect();
            for dir in deeper.iter().map(|d| &now[*d]).collect::<BTreeSet<_>>() {
                add(&watch, dir.clone()).await;
            }
            let arrived: Vec<String> = deeper.iter().filter(|d| disk.exists(d)).map(|d| d.to_string_lossy().into_owned()).collect();
            (now, arrived)
        } else {
            (placed, vec![])
        };
        let digests = digests_of(&changed, &content).await;
        let change = match batch(changed, &index, seq, &mut content, &digests) {
            Some(mut c) => {
                c.paths.extend(arrived);
                c.paths.sort();
                c.paths.dedup();
                Some(c)
            }
            None => (!arrived.is_empty()).then_some(FileChanged { seq, paths: arrived, overflow: false, ..Default::default() }),
        };
        placed = now;
        if let Some(change) = change {
            seq += 1;
            let sent = tx.send(change.submit()).await.is_ok();
            if !sent {
                return;
            }
            if let Some((file, stamped)) = kept.as_mut() {
                restamp(stamped, &change, declared, content_only).await;
                save(file, stamped).await;
            }
        }
    }
}

pub const STAMPS_FILE: &str = "file-stamps.json";
const SUM: &str = "sum:";
const UNREADABLE: &str = "unreadable";

/// The stamp of `path`: `None` when it is not there. A file moves its stamp when its identity, mtime or size does,
/// a content-only file when its digest does, a directory when its identity does.
fn stamp_of(path: &Path, content_only: bool) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    match std::fs::metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => Some(UNREADABLE.into()),
        Ok(m) if m.is_dir() => Some(format!("dir:{}:{}", m.dev(), m.ino())),
        Ok(_) if content_only => Some(std::fs::read(path).map_or_else(|_| UNREADABLE.into(), |b| format!("{SUM}{:x}", digest(&b)))),
        Ok(m) => Some(format!("file:{}:{}:{}:{}:{}", m.dev(), m.ino(), m.mtime(), m.mtime_nsec(), m.len())),
    }
}

type Stamps = BTreeMap<String, String>;

/// The stamp of every declared path and of each file directly inside a declared directory.
fn snapshot(declared: &[PathBuf], content_only: &[PathBuf]) -> Stamps {
    let mut out = Stamps::new();
    for d in declared {
        let Some(stamp) = stamp_of(d, content_only.contains(d)) else {
            continue;
        };
        let dir = stamp.starts_with("dir:");
        out.insert(d.to_string_lossy().into_owned(), stamp);
        if dir {
            match std::fs::read_dir(d) {
                Ok(entries) => {
                    for entry in entries.flatten() {
                        let p = entry.path();
                        if let Some(s) = stamp_of(&p, content_only.contains(&p)) {
                            out.insert(p.to_string_lossy().into_owned(), s);
                        }
                    }
                }
                Err(_) => {
                    out.insert(d.to_string_lossy().into_owned(), UNREADABLE.into());
                }
            }
        }
    }
    out
}

/// What the kept stamps hold: `None` for a first start, `Err` for stamps that cannot be trusted.
fn load(file: &Path) -> Result<Option<Stamps>, String> {
    match std::fs::read_to_string(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: unreadable: {e}", file.display())),
        Ok(raw) => serde_json::from_str(&raw).map(Some).map_err(|e| format!("{}: unparseable: {e}", file.display())),
    }
}

/// The change from `kept` to `now`: every path whose stamp moved, appeared or went, and every path that cannot be read.
fn delta(kept: &Stamps, now: &Stamps, seq: u64) -> Option<FileChanged> {
    let (mut paths, mut gone) = (vec![], vec![]);
    for path in kept.keys().chain(now.keys()).collect::<BTreeSet<_>>() {
        match (kept.get(path), now.get(path)) {
            (Some(was), Some(is)) if was == is && is != UNREADABLE => {}
            (_, Some(_)) => paths.push(path.clone()),
            (Some(_), None) => {
                paths.push(path.clone());
                gone.push(path.clone());
            }
            (None, None) => {}
        }
    }
    (!paths.is_empty()).then(|| FileChanged { seq, paths, overflow: false, gone, ..Default::default() })
}

/// The current stamps and the change since the kept ones. Stamps that cannot be read are an overflow; a first start keeps a baseline and delivers nothing.
/// `None` when the pool is gone.
async fn start_delivery(declared: &[PathBuf], content_only: &[PathBuf], file: &Path) -> Option<(Stamps, Option<FileChanged>)> {
    let (d, c, f) = (declared.to_vec(), content_only.to_vec(), file.to_path_buf());
    let (kept, now) = on_pool(FILE_STREAM, Arc::new(move || (load(&f), snapshot(&d, &c)))).await.ok()?;
    let change = match kept {
        Ok(None) => None,
        Ok(Some(kept)) => delta(&kept, &now, 0),
        Err(why) => {
            say(format!("{why}: every declared path is delivered as changed")).await;
            Some(FileChanged { seq: 0, paths: vec![], overflow: true, ..Default::default() })
        }
    };
    for path in now.iter().filter(|(_, s)| *s == UNREADABLE).map(|(p, _)| p) {
        say(format!("{path}: cannot be read: delivered as changed")).await;
    }
    Some((now, change))
}

/// Brings the stamps of the paths `change` names up to date: all of them when it overflowed.
async fn restamp(stamped: &mut Stamps, change: &FileChanged, declared: &[PathBuf], content_only: &[PathBuf]) {
    let (d, c, named, overflow) = (declared.to_vec(), content_only.to_vec(), change.paths.clone(), change.overflow);
    let fresh = on_pool(FILE_STREAM, Arc::new(move || if overflow { (snapshot(&d, &c), vec![]) } else { (Stamps::new(), named.iter().map(|p| (p.clone(), stamp_of(Path::new(p), c.iter().any(|x| x == Path::new(p))))).collect()) })).await;
    match fresh {
        Ok((all, _)) if change.overflow => *stamped = all,
        Ok((_, some)) => {
            for (path, stamp) in some {
                match stamp {
                    Some(s) => stamped.insert(path, s),
                    None => stamped.remove(&path),
                };
            }
        }
        Err(_) => {}
    }
}

/// Keeps `stamped` at `file`, by a rename so a stop mid-write leaves the earlier stamps whole.
async fn save(file: &Path, stamped: &Stamps) {
    let (f, body) = (file.to_path_buf(), serde_json::to_string(stamped).unwrap_or_default());
    let wrote = on_pool(
        FILE_STREAM,
        Arc::new(move || {
            let tmp = f.with_extension("tmp");
            std::fs::write(&tmp, &body).and_then(|_| std::fs::rename(&tmp, &f))
        }),
    )
    .await;
    if let Ok(Err(e)) | Err(e) = wrote.map_err(|e| std::io::Error::other(e.to_string())) {
        say(format!("{}: stamps not kept: {e}", file.display())).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::watch::Heard;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test_id(tfs0001)]
    #[test]
    fn a_batch_names_only_declared_paths_and_an_empty_one_is_nothing() {
        let declared = FileIndex::of([p("w/dir"), p("w/other/one.json")]);
        let changes = vec![(p("w/dir"), vec!["a".into(), "b".into()]), (p("w/other"), vec!["one.json".into(), "noise".into()])];
        let got = batch(changes, &declared, 4, &mut Content::default(), &BTreeMap::new()).unwrap();
        assert_eq!(got, FileChanged { seq: 4, paths: vec!["w/dir/a".into(), "w/dir/b".into(), "w/other/one.json".into()], overflow: false, ..Default::default() });
        assert_eq!(batch(vec![(p("w/other"), vec!["noise".into()])], &declared, 5, &mut Content::default(), &BTreeMap::new()), None, "the matcher must be silent for an undeclared path");
    }

    #[test_id(tqx1w9m)]
    #[test]
    fn a_content_only_file_rewritten_with_its_content_is_unchanged_and_a_file_only_taken_away_is_gone() {
        let dir = testkit::TempDir::new("files-batch-content");
        let seen = dir.path().join("seen.json");
        let queue = dir.path().join("queue");
        std::fs::create_dir_all(&queue).unwrap();
        let (file, shipped) = (seen.to_string_lossy().into_owned(), queue.join("7").to_string_lossy().into_owned());
        let declared = FileIndex::of([dir.path().to_path_buf(), queue.clone()]);
        let mut content = Content { only: [seen.clone()].into(), ..Content::default() };
        let heard = |gone: bool| vec![(dir.path().to_path_buf(), vec!["seen.json".into()]), (queue.clone(), vec![Heard { name: "7".into(), dir: false, gone }])];
        let read = |what: Option<&str>| BTreeMap::from([(file.clone(), what.map(|c| digest(c.as_bytes())))]);
        let first = batch(heard(false), &declared, 0, &mut content, &read(Some("a1"))).unwrap();
        assert_eq!((first.unchanged, first.gone), (vec![], vec![]), "a first sight is a change");
        let again = batch(heard(true), &declared, 1, &mut content, &read(Some("a1"))).unwrap();
        assert_eq!((again.unchanged, again.gone), (vec![file.clone()], vec![shipped]), "the same content is no change; a file taken away is gone");
        let one = || vec![(dir.path().to_path_buf(), vec!["seen.json".into()])];
        let changed = batch(one(), &declared, 2, &mut content, &read(Some("a2"))).unwrap();
        assert_eq!(changed.unchanged, Vec::<String>::new(), "other content is a change");
        assert_eq!(batch(one(), &declared, 3, &mut content, &read(Some("a2"))).map(|c| c.unchanged), None, "a batch of nothing but unchanged rewrites is no event");
        let unreadable = batch(one(), &declared, 4, &mut content, &read(None)).unwrap();
        assert_eq!(unreadable.unchanged, Vec::<String>::new(), "a file that cannot be read now is a change, and forgotten");
        assert_eq!(batch(one(), &declared, 5, &mut content, &read(Some("a2"))).map(|c| c.unchanged), Some(vec![]), "its content after that is a first sight again");
    }

    #[test_id(t5jv7ra)]
    #[tokio::test]
    async fn a_content_only_file_written_twice_with_the_same_bytes_reaches_the_engine_once() {
        let dir = testkit::TempDir::new("files-source-content");
        let (seen, marker) = (dir.path().join("seen.json"), dir.path().join("marker"));
        let (tx, mut rx) = mpsc::channel(8);
        let mut watch = crate::sources::watch::platform().unwrap();
        watch.add_all(dir.path()).unwrap();
        let declared = vec![dir.path().to_path_buf()];
        let content_only = vec![seen.clone()];
        let running = tokio::spawn(async move { run_with(&declared, &content_only, watch, tx).await });
        async fn next(rx: &mut mpsc::Receiver<Submit>) -> FileChanged {
            FileChanged::parse(&rx.recv().await.expect("a file.changed").kind.body).unwrap()
        }
        std::fs::write(&seen, "{}").unwrap();
        let first = next(&mut rx).await;
        assert_eq!((first.seq, first.unchanged), (0, vec![]));
        std::fs::write(&seen, "{}").unwrap();
        std::fs::write(&marker, "x").unwrap();
        let after = next(&mut rx).await;
        let (seen_path, marker_path) = (seen.to_string_lossy().into_owned(), marker.to_string_lossy().into_owned());
        assert!(after.paths.contains(&marker_path), "{after:?}");
        assert_eq!((after.seq, after.paths.contains(&seen_path) == after.unchanged.contains(&seen_path)), (1, true), "the identical rewrite made no event of its own and rides the marker's only as unchanged: {after:?}");
        std::fs::write(&seen, "{\"a\":1}").unwrap();
        let changed = next(&mut rx).await;
        assert_eq!((changed.seq, changed.unchanged), (2, vec![]), "other bytes are a change");
        running.abort();
    }

    #[test_id(tfs0002)]
    #[test]
    fn a_directory_whose_events_were_lost_is_an_overflow() {
        let got = batch(vec![(p("w/dir"), vec![])], &FileIndex::of([p("w/dir")]), 0, &mut Content::default(), &BTreeMap::new()).unwrap();
        assert!(got.overflow && got.paths.is_empty());
    }

    #[test_id(ta2xbzh)]
    #[test]
    fn a_batch_of_undeclared_names_among_many_declared_paths_costs_no_pairwise_comparison() {
        let declared = FileIndex::of((0..5_000).map(|i| p(&format!("w/decl/{i}"))));
        let names = (0..10_000).map(|i| format!("noise{i}").as_str().into()).collect();
        let before = runtime::event::declares_calls();
        assert_eq!(batch(vec![(p("w/run"), names)], &declared, 0, &mut Content::default(), &BTreeMap::new()), None);
        assert_eq!(runtime::event::declares_calls(), before);
    }

    #[test_id(t97o9g3)]
    #[test]
    fn a_batch_moves_the_table_only_for_a_directory_entry_on_a_declared_path_or_its_ancestor() {
        let declared = [p("w/a/b.json")];
        let reaches = reaches_of(&declared);
        let heard = |dir: &str, name: &str, is_dir: bool| vec![(p(dir), vec![Heard { name: name.into(), dir: is_dir, gone: false }])];
        assert!(!moves(&heard("w/a", "b.json", false), &reaches), "a declared file written is not a placement change");
        assert!(!moves(&heard("w", "elsewhere", true), &reaches));
        assert!(moves(&heard("w/a", "b.json", true), &reaches));
        assert!(moves(&heard("w", "a", true), &reaches));
        assert!(moves(&heard("w/a", "", false), &reaches));
        assert!(moves(&vec![(p("w/a"), vec![])], &reaches));
    }

    #[test_id(tic9gvw)]
    #[tokio::test]
    async fn a_file_written_into_a_watched_directory_yields_one_file_changed_naming_it() {
        let dir = testkit::TempDir::new("files-source");
        let watched = dir.path().join("watched");
        std::fs::create_dir_all(&watched).unwrap();
        let (tx, mut rx) = mpsc::channel(8);
        let mut watch = crate::sources::watch::platform().unwrap();
        watch.add(&watched).unwrap();
        let target = watched.join("x.json");
        std::fs::write(&target, "x").unwrap();
        let declared = vec![watched.clone()];
        let running = tokio::spawn(async move { run(&declared, watch, tx).await });
        let got = rx.recv().await.expect("one file.changed");
        let change = FileChanged::parse(&got.kind.body).unwrap();
        assert_eq!((got.stream.as_str(), change.paths.as_slice(), change.overflow), (FILE_STREAM, [target.to_string_lossy().into_owned()].as_slice(), false));
        let second = watched.join("y.json");
        std::fs::write(&second, "y").unwrap();
        let next = FileChanged::parse(&rx.recv().await.expect("the second write's change").kind.body).unwrap();
        assert_eq!(next.paths, [second.to_string_lossy().into_owned()], "the first write was one change, not two");
        running.abort();
    }

    #[test_id(tr3dho9)]
    #[tokio::test]
    async fn removing_a_declared_file_yields_one_file_changed_naming_it() {
        let dir = testkit::TempDir::new("files-source-rm");
        let target = dir.path().join("world.halted");
        std::fs::write(&target, "x").unwrap();
        let (tx, mut rx) = mpsc::channel(8);
        let mut watch = crate::sources::watch::platform().unwrap();
        watch.add_all(dir.path()).unwrap();
        std::fs::remove_file(&target).unwrap();
        let declared = vec![target.clone()];
        let running = tokio::spawn(async move { run(&declared, watch, tx).await });
        let change = FileChanged::parse(&rx.recv().await.expect("one file.changed").kind.body).unwrap();
        let named = vec![target.to_string_lossy().into_owned()];
        assert_eq!((change.paths, change.overflow, change.gone), (named.clone(), false, named));
        running.abort();
    }

    #[test_id(ta88ps8)]
    #[tokio::test]
    async fn making_a_declared_directory_that_did_not_exist_yields_one_file_changed_naming_it() {
        let dir = testkit::TempDir::new("files-source-mkdir");
        let made = dir.path().join("cr").join("001");
        std::fs::create_dir(dir.path().join("cr")).unwrap();
        let (tx, mut rx) = mpsc::channel(8);
        let declared = vec![made.clone()];
        let mut watch = crate::sources::watch::platform().unwrap();
        watch.add_all(&watched_dir(&made, &Real).unwrap()).unwrap();
        std::fs::create_dir(&made).unwrap();
        let running = tokio::spawn(async move { run(&declared, watch, tx).await });
        let change = FileChanged::parse(&rx.recv().await.expect("one file.changed").kind.body).unwrap();
        assert_eq!(change.paths, vec![made.to_string_lossy().into_owned()]);
        running.abort();
    }

    struct Counting(std::sync::atomic::AtomicUsize);

    impl Counting {
        fn calls(&self) -> usize {
            self.0.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl Disk for Counting {
        fn is_dir(&self, p: &Path) -> bool {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            p.is_dir()
        }
        fn exists(&self, p: &Path) -> bool {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            p.exists()
        }
    }

    /// Runs `run_on` over `declared` with `counting` as its disk, on a watch already placed on `dirs`.
    fn start(declared: Vec<PathBuf>, dirs: &[&Path], counting: Arc<Counting>) -> (mpsc::Receiver<Submit>, tokio::task::JoinHandle<()>) {
        let (tx, rx) = mpsc::channel(8);
        let mut watch = crate::sources::watch::platform().unwrap();
        for d in dirs {
            watch.add_all(d).unwrap();
        }
        let running = tokio::spawn(async move { run_on(&declared, &[], None, watch, tx, &*counting).await });
        (rx, running)
    }

    async fn next_paths(rx: &mut mpsc::Receiver<Submit>, waiting_for: &str) -> Vec<String> {
        let got = tokio::time::timeout(Duration::from_secs(10), rx.recv()).await;
        let got = got.unwrap_or_else(|_| panic!("no file.changed arrived for {waiting_for}")).expect("the source ended");
        FileChanged::parse(&got.kind.body).unwrap().paths
    }

    #[test_id(tha2idm)]
    #[tokio::test]
    async fn a_file_write_costs_no_filesystem_call() {
        let dir = testkit::TempDir::new("files-source-cost");
        let d = dir.path().join("d");
        std::fs::create_dir_all(&d).unwrap();
        let f = dir.path().join("f.json");
        std::fs::write(&f, "x").unwrap();
        let counting = Arc::new(Counting(Default::default()));
        let (mut rx, running) = start(vec![d.clone(), f.clone()], &[&d, dir.path()], counting.clone());
        std::fs::create_dir(d.join("probe")).unwrap();
        next_paths(&mut rx, "the probe").await;
        let base = counting.calls();
        let want = |p: &Path| vec![p.to_string_lossy().into_owned()];
        std::fs::write(&f, "y").unwrap();
        assert_eq!(next_paths(&mut rx, "the in-place write").await, want(&f));
        let tmp = dir.path().join("f.json.tmp");
        std::fs::write(&tmp, "z").unwrap();
        std::fs::rename(&tmp, &f).unwrap();
        assert_eq!(next_paths(&mut rx, "the rename").await, want(&f));
        let fresh = d.join("new.txt");
        std::fs::write(&fresh, "n").unwrap();
        assert_eq!(next_paths(&mut rx, "the new file").await, want(&fresh));
        assert_eq!(counting.calls(), base, "a file write must not touch the disk");
        running.abort();
    }

    #[test_id(t4xzvao)]
    #[tokio::test]
    async fn a_directory_change_still_rebuilds_the_table() {
        let dir = testkit::TempDir::new("files-source-rebuild");
        let cr = dir.path().join("cr");
        std::fs::create_dir(&cr).unwrap();
        let made = cr.join("001");
        let counting = Arc::new(Counting(Default::default()));
        let ready = cr.join("ready");
        let (mut rx, running) = start(vec![made.clone(), ready.clone()], &[&cr], counting.clone());
        let want = made.to_string_lossy().into_owned();
        std::fs::write(&ready, "x").unwrap();
        next_paths(&mut rx, "the ready file").await;
        let before = counting.calls();
        std::fs::create_dir(&made).unwrap();
        assert!(next_paths(&mut rx, "the made directory").await.contains(&want));
        let after_make = counting.calls();
        assert!(after_make > before);
        std::fs::remove_dir(&made).unwrap();
        assert!(next_paths(&mut rx, "the removed directory").await.contains(&want));
        assert!(counting.calls() > after_make);
        running.abort();
    }

    struct Layout {
        _dir: testkit::TempDir,
        root: PathBuf,
    }

    impl Layout {
        fn new() -> Layout {
            let dir = testkit::TempDir::new("files-source-restart");
            let root = dir.path().to_path_buf();
            std::fs::create_dir_all(root.join("watched")).unwrap();
            std::fs::create_dir_all(root.join("probe")).unwrap();
            for f in ["f.json", "gone.json", "seen.json", "watched/old.txt"] {
                std::fs::write(root.join(f), "one").unwrap();
            }
            Layout { _dir: dir, root }
        }
        fn at(&self, p: &str) -> PathBuf {
            self.root.join(p)
        }
        fn declared(&self) -> Vec<PathBuf> {
            ["f.json", "gone.json", "seen.json", "watched", "made", "probe"].iter().map(|p| self.at(p)).collect()
        }
        fn name(&self, p: &str) -> String {
            self.at(p).to_string_lossy().into_owned()
        }
        /// A source life: starts over the declared paths and the stamps, ends once the stamps are kept again, and returns what it delivered.
        async fn life(&self) -> Vec<FileChanged> {
            let (tx, mut rx) = mpsc::channel(16);
            let (declared, content_only, stamps) = (self.declared(), vec![self.at("seen.json")], self.at("stamps.json"));
            let watch = crate::sources::watch::platform().unwrap();
            let mut kept = crate::sources::watch::platform().unwrap();
            kept.add_all(&self.root).unwrap();
            let running = tokio::spawn(async move { run_stamped(&declared, &content_only, &stamps, watch, tx).await });
            'kept: loop {
                let heard = tokio::time::timeout(Duration::from_secs(10), kept.changed()).await.expect("the stamps were kept").unwrap();
                if heard.iter().flat_map(|(_, names)| names).any(|h| h.name == "stamps.json") {
                    break 'kept;
                }
            }
            running.abort();
            let _ = running.await;
            let mut delivered = vec![];
            while let Ok(got) = rx.try_recv() {
                delivered.push(FileChanged::parse(&got.kind.body).unwrap());
            }
            delivered
        }
        async fn restarted_after(&self, change: impl FnOnce(&Layout)) -> Vec<FileChanged> {
            self.life().await;
            change(self);
            self.life().await
        }
    }

    #[test_id(tfs0003)]
    #[tokio::test]
    async fn a_declared_file_rewritten_with_other_bytes_while_stopped_is_delivered_once_at_start() {
        let l = Layout::new();
        let got = l.restarted_after(|l| std::fs::write(l.at("f.json"), "different bytes").unwrap()).await;
        assert_eq!(got.iter().map(|c| c.paths.clone()).collect::<Vec<_>>(), vec![vec![l.name("f.json")]]);
    }

    #[test_id(tfs0004)]
    #[tokio::test]
    async fn a_declared_file_removed_while_stopped_is_delivered_once_at_start_as_gone() {
        let l = Layout::new();
        let got = l.restarted_after(|l| std::fs::remove_file(l.at("gone.json")).unwrap()).await;
        assert_eq!(got.iter().map(|c| (c.paths.clone(), c.gone.clone())).collect::<Vec<_>>(), vec![(vec![l.name("gone.json")], vec![l.name("gone.json")])]);
    }

    #[test_id(tfs0005)]
    #[tokio::test]
    async fn a_declared_directory_made_while_stopped_is_delivered_once_at_start() {
        let l = Layout::new();
        let got = l.restarted_after(|l| std::fs::create_dir(l.at("made")).unwrap()).await;
        assert_eq!(got.iter().map(|c| c.paths.clone()).collect::<Vec<_>>(), vec![vec![l.name("made")]]);
    }

    #[test_id(tfs0006)]
    #[tokio::test]
    async fn a_file_written_into_a_watched_directory_while_stopped_is_delivered_once_at_start() {
        let l = Layout::new();
        let got = l.restarted_after(|l| std::fs::write(l.at("watched/new.txt"), "n").unwrap()).await;
        assert_eq!(got.iter().map(|c| c.paths.clone()).collect::<Vec<_>>(), vec![vec![l.name("watched/new.txt")]]);
    }

    #[test_id(tfs0007)]
    #[tokio::test]
    async fn nothing_changed_while_stopped_delivers_nothing_at_start_and_a_same_bytes_content_only_rewrite_is_nothing() {
        let l = Layout::new();
        let got = l.restarted_after(|l| std::fs::write(l.at("seen.json"), "one").unwrap()).await;
        assert_eq!(got, vec![], "the matcher found a change where none was made");
        let got = l.restarted_after(|_| ()).await;
        assert_eq!(got, vec![]);
        let got = l.restarted_after(|l| std::fs::write(l.at("seen.json"), "two").unwrap()).await;
        assert_eq!(got.len(), 1, "other bytes in a content-only file are a change");
    }

    #[test_id(tfs0008)]
    #[tokio::test]
    async fn stamps_that_cannot_be_read_at_start_are_delivered_as_an_overflow() {
        let l = Layout::new();
        let got = l.restarted_after(|l| std::fs::write(l.at("stamps.json"), "{not json").unwrap()).await;
        assert_eq!(got.iter().map(|c| c.overflow).collect::<Vec<_>>(), vec![true]);
    }
}
