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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::watch::Heard;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    fn gone(name: &str) -> Heard {
        Heard {
            name: name.into(),
            dir: false,
            gone: true,
        }
    }

    fn made_dir(name: &str) -> Heard {
        Heard {
            name: name.into(),
            dir: true,
            gone: false,
        }
    }

    fn index(declared: &[&str]) -> FileIndex {
        FileIndex::of(declared.iter().map(|d| p(d)))
    }

    fn heard(dir: &str, names: Vec<Heard>) -> Changes {
        vec![(p(dir), names)]
    }

    fn content(only: &[&str]) -> Content {
        Content {
            only: only.iter().map(|o| p(o)).collect(),
            seen: BTreeMap::new(),
        }
    }

    fn no_digests() -> BTreeMap<String, Option<u64>> {
        BTreeMap::new()
    }

    struct Fake(&'static [&'static str]);

    impl Disk for Fake {
        fn is_dir(&self, p: &Path) -> bool {
            self.0.iter().any(|d| Path::new(d) == p)
        }
        fn exists(&self, p: &Path) -> bool {
            self.is_dir(p)
        }
    }

    #[test_id(tetqwbt)]
    #[test]
    fn a_declared_file_heard_is_a_change_numbered_by_the_source() {
        let c = batch(
            heard("d", vec!["f".into()]),
            &index(&["d/f"]),
            3,
            &mut content(&[]),
            &no_digests(),
        )
        .unwrap();
        assert_eq!(
            (c.seq, c.paths, c.overflow),
            (3, vec!["d/f".to_string()], false)
        );
    }

    #[test_id(tugssaq)]
    #[test]
    fn a_file_nobody_declared_is_no_change() {
        assert!(batch(
            heard("d", vec!["other".into()]),
            &index(&["d/f"]),
            0,
            &mut content(&[]),
            &no_digests()
        )
        .is_none());
    }

    #[test_id(tmvbp03)]
    #[test]
    fn a_directory_answered_with_no_names_is_an_overflow_even_if_nothing_is_declared_in_it() {
        let c = batch(
            heard("d", vec![]),
            &index(&["e/f"]),
            0,
            &mut content(&[]),
            &no_digests(),
        )
        .unwrap();
        assert!(c.overflow);
    }

    #[test_id(t0nlakt)]
    #[test]
    fn a_file_only_taken_away_is_listed_gone() {
        let c = batch(
            heard("d", vec![gone("f")]),
            &index(&["d/f"]),
            0,
            &mut content(&[]),
            &no_digests(),
        )
        .unwrap();
        assert_eq!(c.gone, ["d/f"]);
    }

    #[test_id(tayr0dv)]
    #[test]
    fn a_file_taken_away_and_written_again_in_one_batch_is_not_gone() {
        let c = batch(
            heard("d", vec![gone("f"), "f".into()]),
            &index(&["d/f"]),
            0,
            &mut content(&[]),
            &no_digests(),
        )
        .unwrap();
        assert!(c.gone.is_empty());
    }

    #[test_id(tvgr4n1)]
    #[test]
    fn a_content_only_file_rewritten_with_what_it_held_is_unchanged_and_wakes_nobody() {
        let mut seen = content(&["d/f"]);
        seen.seen.insert("d/f".into(), 5);
        let digests = BTreeMap::from([("d/f".to_string(), Some(5))]);
        assert!(batch(
            heard("d", vec!["f".into()]),
            &index(&["d/f"]),
            0,
            &mut seen,
            &digests
        )
        .is_none());
    }

    #[test_id(tn2udhg)]
    #[test]
    fn a_content_only_file_rewritten_with_other_content_is_a_change_and_is_remembered() {
        let mut seen = content(&["d/f"]);
        seen.seen.insert("d/f".into(), 5);
        let digests = BTreeMap::from([("d/f".to_string(), Some(6))]);
        let c = batch(
            heard("d", vec!["f".into()]),
            &index(&["d/f"]),
            0,
            &mut seen,
            &digests,
        )
        .unwrap();
        assert!(c.unchanged.is_empty());
        assert_eq!(seen.seen["d/f"], 6);
    }

    #[test_id(tu5uj4p)]
    #[test]
    fn a_content_only_file_heard_for_the_first_time_is_a_change() {
        let mut seen = content(&["d/f"]);
        let digests = BTreeMap::from([("d/f".to_string(), Some(5))]);
        assert!(batch(
            heard("d", vec!["f".into()]),
            &index(&["d/f"]),
            0,
            &mut seen,
            &digests
        )
        .is_some());
    }

    #[test_id(t9zzn4p)]
    #[test]
    fn a_content_only_file_that_cannot_be_read_is_a_change_and_forgotten() {
        let mut seen = content(&["d/f"]);
        seen.seen.insert("d/f".into(), 5);
        let digests = BTreeMap::from([("d/f".to_string(), None)]);
        assert!(batch(
            heard("d", vec!["f".into()]),
            &index(&["d/f"]),
            0,
            &mut seen,
            &digests
        )
        .is_some());
        assert!(seen.seen.is_empty());
    }

    #[test_id(tevzef4)]
    #[test]
    fn a_batch_with_one_unchanged_and_one_changed_file_still_moves_and_lists_the_unchanged() {
        let mut seen = content(&["d/a"]);
        seen.seen.insert("d/a".into(), 1);
        let digests = BTreeMap::from([("d/a".to_string(), Some(1))]);
        let c = batch(
            heard("d", vec!["a".into(), "b".into()]),
            &index(&["d/a", "d/b"]),
            0,
            &mut seen,
            &digests,
        )
        .unwrap();
        assert_eq!(c.unchanged, ["d/a"]);
    }

    #[test_id(tpbah57)]
    #[test]
    fn the_start_delivers_every_declared_path_once_in_order() {
        let c = at_start(&[p("b"), p("a"), p("b")]);
        assert_eq!(c.paths, ["a", "b"]);
        assert_eq!(c.seq, 0);
    }

    #[test_id(teercoh)]
    #[test]
    fn a_change_is_submitted_on_the_file_stream_under_its_number() {
        let s = FileChanged {
            seq: 4,
            ..FileChanged::default()
        }
        .submit();
        assert_eq!(
            (s.id.as_str(), s.stream.as_str()),
            ("file.changed/4", FILE_STREAM)
        );
    }

    #[test_id(tc968hi)]
    #[test]
    fn a_declared_directory_is_watched_itself() {
        assert_eq!(
            watched_dir(Path::new("a/b"), &Fake(&["a", "a/b"])),
            Some(p("a/b"))
        );
    }

    #[test_id(t58rd4g)]
    #[test]
    fn a_path_not_made_yet_is_watched_through_its_nearest_existing_ancestor() {
        assert_eq!(
            watched_dir(Path::new("a/b/c/f"), &Fake(&["", "a"])),
            Some(p("a"))
        );
    }

    #[test_id(twyqgie)]
    #[test]
    fn a_path_with_no_existing_ancestor_is_not_watched() {
        assert_eq!(watched_dir(Path::new("a/f"), &Fake(&[])), None);
    }

    #[test_id(t93070h)]
    #[test]
    fn the_placement_table_maps_each_declared_path_to_its_watched_directory() {
        let table = watching(&[p("a/f"), p("x/y/z"), p("gone/f")], &Fake(&["a", "x"]));
        assert_eq!(
            table,
            BTreeMap::from([(p("a/f"), p("a")), (p("x/y/z"), p("x"))])
        );
    }

    #[test_id(t9fu6fu)]
    #[test]
    fn every_ancestor_of_a_declared_path_can_move_its_placement() {
        let r = reaches_of(&[p("a/b/f")]);
        assert_eq!(r, BTreeSet::from([p("a/b/f"), p("a/b"), p("a"), p("")]));
    }

    #[test_id(tz6mkfn)]
    #[test]
    fn a_directory_made_on_a_declared_ancestor_moves_the_placement() {
        let reaches = reaches_of(&[p("a/b/f")]);
        assert!(moves(&heard("a", vec![made_dir("b")]), &reaches));
    }

    #[test_id(t3v4uhg)]
    #[test]
    fn a_directory_made_beside_the_declared_path_does_not() {
        let reaches = reaches_of(&[p("a/b/f")]);
        assert!(!moves(&heard("a", vec![made_dir("other")]), &reaches));
    }

    #[test_id(tuxddfy)]
    #[test]
    fn a_plain_file_write_does_not_move_the_placement() {
        let reaches = reaches_of(&[p("a/f")]);
        assert!(!moves(&heard("a", vec!["f".into()]), &reaches));
    }

    #[test_id(thxmz80)]
    #[test]
    fn a_nameless_event_or_an_overflow_moves_the_placement() {
        let reaches = reaches_of(&[p("a/f")]);
        assert!(moves(&heard("a", vec!["".into()]), &reaches));
        assert!(moves(&heard("a", vec![]), &reaches));
    }
}
