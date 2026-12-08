//! The in-flight marker: the handler call in progress, written before the call and cleared
//! after it. A marker found at start is a call that never returned.

use std::fs::File;
use std::io::{Read, Seek};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

use crate::event::{EventId, StreamKey};
use crate::{Result, RuntimeError};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mark {
    pub event: EventId,
    pub handler: String,
    pub stream: StreamKey,
    /// Earlier restarts that happened inside this same call.
    pub stalls: u32,
}

pub trait Marker: Send + Sync {
    fn set(&self, m: &Mark) -> Result<()>;
    fn clear(&self) -> Result<()>;
    /// The marker left by a previous run, removed.
    fn take(&self) -> Result<Option<Mark>>;
}

pub struct NullMarker;

impl Marker for NullMarker {
    fn set(&self, _: &Mark) -> Result<()> {
        Ok(())
    }
    fn clear(&self) -> Result<()> {
        Ok(())
    }
    fn take(&self) -> Result<Option<Mark>> {
        Ok(None)
    }
}

#[derive(Default)]
pub struct MemMarker(Mutex<Option<Mark>>);

impl Marker for MemMarker {
    fn set(&self, m: &Mark) -> Result<()> {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(m.clone());
        Ok(())
    }
    fn clear(&self) -> Result<()> {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
        Ok(())
    }
    fn take(&self) -> Result<Option<Mark>> {
        Ok(self.0.lock().unwrap_or_else(|e| e.into_inner()).take())
    }
}

/// The marker's one name, in the user runtime directory (tmpfs): a call costs the turn no disk I/O.
pub fn path_in(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("spira-runtime-inflight.json")
}

/// One file, written in place through the handle `open` took: it outlives the process, which is
/// the point, and empty means no call is in flight.
pub struct FileMarker {
    path: PathBuf,
    file: Mutex<File>,
}

impl FileMarker {
    /// Keeps what a previous run left, for [`Marker::take`].
    pub fn open(path: PathBuf) -> Result<FileMarker> {
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path);
        let file =
            file.map_err(|e| RuntimeError::new(format!("marker: open {}: {e}", path.display())))?;
        Ok(FileMarker {
            path,
            file: Mutex::new(file),
        })
    }

    fn file(&self) -> MutexGuard<'_, File> {
        self.file.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn io(&self, e: std::io::Error) -> RuntimeError {
        RuntimeError::new(format!("marker: {}: {e}", self.path.display()))
    }
}

impl Marker for FileMarker {
    /// The file is empty here: `clear` and `take` leave it so.
    fn set(&self, m: &Mark) -> Result<()> {
        let bytes = serde_json::to_vec(m).map_err(|e| RuntimeError::new(e.to_string()))?;
        self.file().write_all_at(&bytes, 0).map_err(|e| self.io(e))
    }

    fn clear(&self) -> Result<()> {
        self.file().set_len(0).map_err(|e| self.io(e))
    }

    fn take(&self) -> Result<Option<Mark>> {
        let mut bytes = Vec::new();
        {
            let mut file = self.file();
            file.rewind()
                .and_then(|()| file.read_to_end(&mut bytes))
                .map_err(|e| self.io(e))?;
        }
        self.clear()?;
        Ok(serde_json::from_slice(&bytes).ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    fn mark(handler: &str) -> Mark {
        Mark {
            event: EventId("e-1".into()),
            handler: handler.into(),
            stream: StreamKey("s".into()),
            stalls: 2,
        }
    }

    fn scratch() -> (testkit::TempDir, PathBuf) {
        let tmp = testkit::TempDir::new("marker");
        let path = path_in(tmp.path());
        (tmp, path)
    }

    #[test_id(te29u8w)]
    #[test]
    fn calls_are_written_into_one_file_that_is_never_replaced() {
        let (_tmp, path) = scratch();
        let marker = FileMarker::open(path.clone()).unwrap();
        let ino = std::fs::metadata(&path).unwrap().ino();
        for _ in 0..100 {
            marker.set(&mark("h")).unwrap();
            assert_eq!(std::fs::metadata(&path).unwrap().ino(), ino);
            assert!(!path.with_extension("tmp").exists());
            marker.clear().unwrap();
            assert_eq!(std::fs::metadata(&path).unwrap().ino(), ino);
            assert!(!path.with_extension("tmp").exists());
        }
    }

    #[test_id(trkp8xs)]
    #[test]
    fn a_call_that_never_returned_is_taken_once_by_the_next_run() {
        let (_tmp, path) = scratch();
        let first = FileMarker::open(path.clone()).unwrap();
        first.set(&mark("stuck")).unwrap();
        drop(first);
        let next = FileMarker::open(path).unwrap();
        assert_eq!(next.take().unwrap(), Some(mark("stuck")));
        assert_eq!(next.take().unwrap(), None);
    }

    #[test_id(t4c7a3t)]
    #[test]
    fn a_call_that_returned_leaves_no_mark() {
        let (_tmp, path) = scratch();
        let marker = FileMarker::open(path.clone()).unwrap();
        marker.set(&mark("h")).unwrap();
        marker.clear().unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
        assert_eq!(FileMarker::open(path).unwrap().take().unwrap(), None);
    }

    #[test_id(tkz5d12)]
    #[test]
    fn a_shorter_mark_after_a_longer_one_is_read_whole_and_alone() {
        let (_tmp, path) = scratch();
        let marker = FileMarker::open(path.clone()).unwrap();
        marker.set(&mark(&"long".repeat(50))).unwrap();
        marker.clear().unwrap();
        marker.set(&mark("s")).unwrap();
        assert_eq!(
            FileMarker::open(path).unwrap().take().unwrap(),
            Some(mark("s"))
        );
    }

    #[test_id(t7k6bya)]
    #[test]
    fn unparsable_bytes_are_no_mark_and_are_cleared() {
        let (_tmp, path) = scratch();
        std::fs::write(&path, b"{torn").unwrap();
        let marker = FileMarker::open(path.clone()).unwrap();
        assert_eq!(marker.take().unwrap(), None);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
    }

    #[test_id(tt425gm)]
    #[test]
    fn a_marker_that_cannot_be_opened_names_its_path() {
        let (tmp, _) = scratch();
        let path = path_in(&tmp.path().join("absent"));
        let refused = FileMarker::open(path.clone()).err().unwrap();
        assert!(
            refused.0.contains(&path.display().to_string()),
            "{}",
            refused.0
        );
    }

    #[test_id(ts4of5q)]
    #[test]
    fn calls_after_open_never_go_back_to_the_path() {
        let (tmp, path) = scratch();
        let marker = FileMarker::open(path.clone()).unwrap();
        let moved = tmp.path().join("moved");
        std::fs::rename(&path, &moved).unwrap();
        marker.set(&mark("h")).unwrap();
        assert_eq!(
            std::fs::read(&moved).unwrap(),
            serde_json::to_vec(&mark("h")).unwrap()
        );
        marker.clear().unwrap();
        assert_eq!(std::fs::metadata(&moved).unwrap().len(), 0);
        marker.set(&mark("h")).unwrap();
        assert_eq!(marker.take().unwrap(), Some(mark("h")));
        assert!(!path.exists() && !path.with_extension("tmp").exists());
    }
}
