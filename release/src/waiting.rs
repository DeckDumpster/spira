//! Whether an activation is running and which units it waits on.
//!
//! The running activation holds an exclusive `flock` on its record, so a crashed or killed one
//! releases it with the process and answers "none" with no staleness rule.

use std::fs::{self, File, OpenOptions};
use std::io::{Seek, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The record's file name under the release state directory; its holder closes it when it ends.
pub const RECORD: &str = "activating";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    pub sha: String,
    pub units: Vec<String>,
}

/// Held for the life of an activation's wait; dropping it empties the record and unlocks it.
pub struct Held(File);

fn lock(file: &File, op: libc::c_int) -> std::io::Result<()> {
    match unsafe { libc::flock(file.as_raw_fd(), op | libc::LOCK_NB) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// The record's file, for a reader that wakes when it is closed.
pub fn record_path(state: &Path) -> PathBuf {
    state.join(RECORD)
}

/// How long a reader's momentary share lock, or a record still being written, is waited out.
const SETTLE_TRIES: u32 = 20;
const SETTLE_PAUSE: std::time::Duration = std::time::Duration::from_millis(10);

/// Records that `sha`'s activation waits on `units`. `Err` when another activation holds the
/// record or it cannot be written.
pub fn begin(state: &Path, sha: &str, units: &[String]) -> Result<Held, String> {
    let path = record_path(state);
    let said = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let mut file = OpenOptions::new().create(true).truncate(false).read(true).write(true).open(&path).map_err(|e| said(&e))?;
    let mut tries = 0;
    while let Err(e) = lock(&file, libc::LOCK_EX) {
        tries += 1;
        if tries >= SETTLE_TRIES {
            return Err(said(&format!("another activation holds the record ({e})")));
        }
        std::thread::sleep(SETTLE_PAUSE); // clock-safe: a reader's share lock lasts microseconds
    }
    let body = serde_json::to_string(&Waiting { sha: sha.to_string(), units: units.to_vec() }).map_err(|e| said(&e))?;
    file.set_len(0).and_then(|()| file.rewind()).and_then(|()| file.write_all(body.as_bytes())).and_then(|()| file.sync_data()).map_err(|e| said(&e))?;
    Ok(Held(file))
}

impl Held {
    #[cfg(test)]
    pub(crate) fn file(&self) -> &File {
        &self.0
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.0.set_len(0);
        // The kernel reports a close before it drops the lock, and a reader woken by it asks at once.
        let _ = lock(&self.0, libc::LOCK_UN);
    }
}

/// The activation running now and the units it waits on; `None` when none runs. `Err` when
/// one holds the record and it cannot be read: that is not "none".
pub fn query(state: &Path) -> Result<Option<Waiting>, String> {
    let path = record_path(state);
    let file = match File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    match lock(&file, libc::LOCK_SH) {
        Ok(()) => Ok(None),
        Err(e) if e.raw_os_error() == Some(libc::EWOULDBLOCK) => held_record(&file, &path),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// An empty record is one still being written, or one whose holder is closing it: the close is
/// heard before the lock is gone.
fn held_record(file: &File, path: &Path) -> Result<Option<Waiting>, String> {
    let mut text = String::new();
    for _ in 0..SETTLE_TRIES {
        text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if !text.is_empty() {
            break;
        }
        if lock(file, libc::LOCK_SH).is_ok() {
            return Ok(None);
        }
        std::thread::sleep(SETTLE_PAUSE); // clock-safe: the holder writes its record right after locking
    }
    serde_json::from_str(&text).map(Some).map_err(|e| format!("{}: an activation holds it but its record is unreadable: {e}", path.display()))
}

#[cfg(test)]
mod writer_closing_tests {
    #[test_id(tlrqsfy)]
    #[test]
    fn an_empty_record_whose_holder_has_gone_is_none() {
        let state = testkit::TempDir::new("waiting-closing");
        let path = crate::waiting::record_path(state.path());
        let file = std::fs::File::create(&path).unwrap();
        assert_eq!(crate::waiting::held_record(&file, &path), Ok(None));
    }
}
