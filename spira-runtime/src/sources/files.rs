//! The real `file.changed` source: one watch over the union of the files and directories every
//! task row declares, one `file.changed` per drained batch. The source knows nothing of who
//! consumes it; the engine's subscriptions match the paths to the tasks that declared them.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use runtime::event::{declares, FileChanged, FILE_STREAM};
use runtime::host::Submit;
use runtime::sources::{on_pool, Running, Source};
use tokio::sync::mpsc;

use super::watch::{Changes, Watch};

/// How long the source backs off after its watch fails.
const BACKOFF: Duration = Duration::from_millis(500);

pub struct FileChanges {
    /// Every declared file or directory.
    pub declared: Vec<PathBuf>,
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
                Ok(watch) => run(&self.declared, watch, tx).await,
                Err(e) => say(e).await,
            }
        })
    }
}

async fn say(what: String) {
    let _ = on_pool(FILE_STREAM, Arc::new(move || eprintln!("spira-runtime: source {FILE_STREAM}: {what}"))).await;
}

/// The directory to watch for `declared`: itself when it is one, else the directory holding it.
fn watched_dir(declared: &Path) -> Option<PathBuf> {
    if declared.is_dir() {
        return Some(declared.to_path_buf());
    }
    declared.parent().filter(|p| p.is_dir()).map(Path::to_path_buf)
}

/// The change one drained batch is, or `None` when nothing in it was declared. A directory
/// answered with no names lost its events, so the whole change is an overflow.
fn batch(changes: Changes, declared: &[PathBuf], seq: u64) -> Option<FileChanged> {
    let overflow = changes.iter().any(|(_, names)| names.is_empty());
    let mut paths = BTreeSet::new();
    for (dir, names) in changes {
        for name in names {
            let path = dir.join(name).to_string_lossy().into_owned();
            if declared.iter().any(|d| declares(d, &path)) {
                paths.insert(path);
            }
        }
    }
    (overflow || !paths.is_empty()).then(|| FileChanged { seq, paths: paths.into_iter().collect(), overflow })
}

/// Runs the source over `declared` on `watch` until `tx` closes. A path whose directory cannot be
/// watched is said once on stderr and left out; the rest are still watched.
pub async fn run(declared: &[PathBuf], watch: Box<dyn Watch>, tx: mpsc::Sender<Submit>) {
    let watch = Arc::new(tokio::sync::Mutex::new(watch));
    let dirs: BTreeSet<PathBuf> = declared.iter().filter_map(|d| watched_dir(d)).collect();
    for dir in dirs {
        let (w, d) = (watch.clone(), dir.clone());
        let added = on_pool(FILE_STREAM, Arc::new(move || w.blocking_lock().add(&d))).await.map_err(|e| e.to_string()).and_then(|r| r);
        if let Err(e) = added {
            say(format!("{}: not watched: {e}", dir.display())).await;
        }
    }
    let mut watch = watch.lock().await;
    let mut seq = 0;
    loop {
        let changed = tokio::select! {
            _ = tx.closed() => return,
            c = watch.changed() => c,
        };
        let changed = match changed {
            Ok(c) => c,
            Err(e) => {
                say(e).await;
                tokio::time::sleep(BACKOFF).await; // clock-safe: backs off a failing watch on the source's own task
                continue;
            }
        };
        if let Some(change) = batch(changed, declared, seq) {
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

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test_id(tfs0001)]
    #[test]
    fn a_batch_names_only_declared_paths_and_an_empty_one_is_nothing() {
        let declared = [p("w/dir"), p("w/other/one.json")];
        let changes = vec![(p("w/dir"), vec!["a".into(), "b".into()]), (p("w/other"), vec!["one.json".into(), "noise".into()])];
        let got = batch(changes, &declared, 4).unwrap();
        assert_eq!(got, FileChanged { seq: 4, paths: vec!["w/dir/a".into(), "w/dir/b".into(), "w/other/one.json".into()], overflow: false });
        assert_eq!(batch(vec![(p("w/other"), vec!["noise".into()])], &declared, 5), None, "the matcher must be silent for an undeclared path");
    }

    #[test_id(tfs0002)]
    #[test]
    fn a_directory_whose_events_were_lost_is_an_overflow() {
        let got = batch(vec![(p("w/dir"), vec![])], &[p("w/dir")], 0).unwrap();
        assert!(got.overflow && got.paths.is_empty());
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
}
