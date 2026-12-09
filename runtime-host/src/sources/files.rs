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
    let named: Vec<String> = changes
        .iter()
        .flat_map(|(dir, heard)| heard.iter().map(move |h| dir.join(&h.name)))
        .filter(|p| content.only.contains(p))
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    if named.is_empty() {
        return BTreeMap::new();
    }
    on_pool(FILE_STREAM, Arc::new(move || read_digests(&named)))
        .await
        .unwrap_or_default()
}

fn read_digests(named: &[String]) -> BTreeMap<String, Option<u64>> {
    named
        .iter()
        .map(|p| (p.clone(), std::fs::read(p).ok().map(|b| digest(&b))))
        .collect()
}

/// How long the source backs off after its watch fails.
const BACKOFF: Duration = Duration::from_millis(500);

pub struct FileChanges {
    /// Every declared file or directory.
    pub declared: Vec<PathBuf>,
    /// Declared files whose change is their content: a rewrite with the content they held is no change.
    pub content_only: Vec<PathBuf>,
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
            self.serve(super::watch::platform(), tx).await
        })
    }
}

impl FileChanges {
    async fn serve(&self, watch: Result<Box<dyn Watch>, String>, tx: mpsc::Sender<Submit>) {
        match watch {
            Ok(watch) => run_on(&self.declared, &self.content_only, watch, tx, &Real, true).await,
            // The start's read is no watch's to give: a row with no other cause still makes it.
            Err(e) => {
                say(e).await;
                if !self.declared.is_empty() {
                    let _ = tx.send(at_start(&self.declared).submit()).await;
                }
            }
        }
    }
}

async fn say(what: String) {
    let _ = on_pool(
        FILE_STREAM,
        Arc::new(move || eprintln!("spira-runtime: source {FILE_STREAM}: {what}")),
    )
    .await;
}

/// The directory to watch for `declared`: itself when it is one, else its nearest existing ancestor,
/// so a path not made yet is heard when it is.
fn watched_dir(declared: &Path, disk: &dyn Disk) -> Option<PathBuf> {
    declared
        .ancestors()
        .find(|p| disk.is_dir(p))
        .map(Path::to_path_buf)
}

/// The change one drained batch is, or `None` when nothing in it was declared or every path
/// was a rewrite with the content it held. A directory answered with no names lost its events,
/// so the whole change is an overflow.
fn batch(
    changes: Changes,
    declared: &FileIndex,
    seq: u64,
    content: &mut Content,
    digests: &BTreeMap<String, Option<u64>>,
) -> Option<FileChanged> {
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
                Some(now) if content.seen.insert(path.clone(), now) == Some(now) => {
                    unchanged.push(path.clone())
                }
                Some(_) => {}
                None => {
                    content.seen.remove(path);
                }
            }
        }
    }
    let moved = heard.len() > unchanged.len();
    (overflow || moved).then(|| FileChanged {
        seq,
        paths: heard.into_keys().collect(),
        overflow,
        unchanged,
        gone,
    })
}

/// Every declared path and each of its ancestors: the paths whose creation, removal or rename
/// can move a placement.
fn reaches_of(declared: &[PathBuf]) -> BTreeSet<PathBuf> {
    declared
        .iter()
        .flat_map(|d| d.ancestors())
        .map(Path::to_path_buf)
        .collect()
}

/// Whether a batch can have moved a placement: an overflow, a nameless event (a watched
/// directory went away), or a directory entry made, removed or renamed at a path in `reaches`.
fn moves(changes: &Changes, reaches: &BTreeSet<PathBuf>) -> bool {
    changes.iter().any(|(dir, heard)| {
        heard.is_empty()
            || heard
                .iter()
                .any(|h| h.name.is_empty() || (h.dir && reaches.contains(&dir.join(&h.name))))
    })
}

type Shared = Arc<tokio::sync::Mutex<Box<dyn Watch>>>;

/// Watches `dir` for creations and deletions too; a directory that cannot be watched is said once on stderr.
async fn add(watch: &Shared, dir: PathBuf) {
    let (w, d) = (watch.clone(), dir.clone());
    let added = on_pool(FILE_STREAM, Arc::new(move || w.blocking_lock().add_all(&d)))
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);
    if let Err(e) = added {
        say(format!("{}: not watched: {e}", dir.display())).await;
    }
}

fn watching(declared: &[PathBuf], disk: &dyn Disk) -> BTreeMap<PathBuf, PathBuf> {
    declared
        .iter()
        .filter_map(|d| watched_dir(d, disk).map(|w| (d.clone(), w)))
        .collect()
}

/// Runs the source over `declared` on `watch` until `tx` closes. The placement table is rebuilt
/// only for a batch that [`moves`] it; any other batch costs the match in [`batch`]. A path whose directory cannot be
/// watched is said once on stderr and left out; the rest are still watched. A declared path not
/// made yet is watched through its nearest existing ancestor and moves down as the path is made.
pub async fn run(declared: &[PathBuf], watch: Box<dyn Watch>, tx: mpsc::Sender<Submit>) {
    run_with(declared, &[], watch, tx).await
}

/// [`run`] with `content_only` files: a write that leaves one holding the content it held wakes nobody.
pub async fn run_with(
    declared: &[PathBuf],
    content_only: &[PathBuf],
    watch: Box<dyn Watch>,
    tx: mpsc::Sender<Submit>,
) {
    run_on(declared, content_only, watch, tx, &Real, false).await
}

/// The delivery a start makes: every declared file once, whether or not it changed.
pub fn at_start(declared: &[PathBuf]) -> FileChanged {
    let paths: BTreeSet<String> = declared
        .iter()
        .map(|d| d.to_string_lossy().into_owned())
        .collect();
    FileChanged {
        paths: paths.into_iter().collect(),
        ..FileChanged::default()
    }
}

/// [`run`] on `disk`. Rebuilds the placement table for an overflow, a nameless event, or a
/// directory entry created, deleted or renamed at a declared path or one of its ancestors.
/// With `deliver_at_start`, every declared file is delivered once first.
async fn run_on(
    declared: &[PathBuf],
    content_only: &[PathBuf],
    watch: Box<dyn Watch>,
    tx: mpsc::Sender<Submit>,
    disk: &dyn Disk,
    deliver_at_start: bool,
) {
    let watch: Shared = Arc::new(tokio::sync::Mutex::new(watch));
    let mut placed = watching(declared, disk);
    for dir in placed.values().collect::<BTreeSet<_>>() {
        add(&watch, dir.clone()).await;
    }
    let reaches = reaches_of(declared);
    let index = FileIndex::of(declared.iter().cloned());
    let mut content = Content {
        only: content_only.iter().cloned().collect(),
        ..Content::default()
    };
    let mut seq = 0;
    // Said once the watches stand, so a write after the read this causes is still heard.
    if deliver_at_start && !declared.is_empty() {
        if tx.send(at_start(declared).submit()).await.is_err() {
            return;
        }
        seq += 1;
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
            let deeper: Vec<&PathBuf> = now
                .iter()
                .filter(|(d, w)| placed.get(*d) != Some(*w))
                .map(|(d, _)| d)
                .collect();
            for dir in deeper.iter().map(|d| &now[*d]).collect::<BTreeSet<_>>() {
                add(&watch, dir.clone()).await;
            }
            let arrived: Vec<String> = deeper
                .iter()
                .filter(|d| disk.exists(d))
                .map(|d| d.to_string_lossy().into_owned())
                .collect();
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
            None => (!arrived.is_empty()).then_some(FileChanged {
                seq,
                paths: arrived,
                overflow: false,
                ..Default::default()
            }),
        };
        placed = now;
        if let Some(change) = change {
            seq += 1;
            if tx.send(change.submit()).await.is_err() {
                return;
            }
        }
    }
}
