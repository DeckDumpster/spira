//! Compare-before-write for state and snapshot files.

use std::path::Path;
use std::time::SystemTime;

/// What happens to a file that already holds the content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unchanged {
    /// Nothing at all: no data, no metadata.
    Leave,
    /// Its mtime is refreshed (a metadata update, no data blocks), for readers that age it so.
    Touch,
}

thread_local! {
    static DATA_WRITES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Data writes this thread has issued through this module.
pub fn data_writes() -> usize {
    DATA_WRITES.with(std::cell::Cell::get)
}

/// Whether `path` can be left as it is; a refused touch answers no, so the file is rewritten.
fn kept(path: &Path, content: &[u8], unchanged: Unchanged) -> bool {
    std::fs::read(path).is_ok_and(|have| have == content)
        && (unchanged == Unchanged::Leave
            || std::fs::OpenOptions::new()
                .write(true)
                .open(path)
                .and_then(|f| f.set_modified(SystemTime::now()))
                .is_ok())
}

/// Writes `content` to `path` only when it differs from what is there. Answers whether data
/// was written.
pub fn write_if_changed(
    path: &Path,
    content: impl AsRef<[u8]>,
    unchanged: Unchanged,
) -> std::io::Result<bool> {
    let content = content.as_ref();
    if kept(path, content, unchanged) {
        return Ok(false);
    }
    DATA_WRITES.with(|c| c.set(c.get() + 1));
    std::fs::write(path, content).map(|()| true)
}

/// [`write_if_changed`] through a temp file and rename, so a reader never sees a partial file.
pub fn replace_if_changed(
    path: &Path,
    content: &str,
    unchanged: Unchanged,
) -> std::io::Result<bool> {
    if kept(path, content.as_bytes(), unchanged) {
        return Ok(false);
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    DATA_WRITES.with(|c| c.set(c.get() + 1));
    if let Err(e) = std::fs::write(&tmp, content) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::rename(&tmp, path).map(|()| true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    type Write = fn(&Path, &str, Unchanged) -> std::io::Result<bool>;
    const BOTH: [Write; 2] = [|p, c, u| write_if_changed(p, c, u), replace_if_changed];

    fn aged(path: &Path) -> SystemTime {
        let past = UNIX_EPOCH + Duration::from_secs(1_000_000);
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(past)
            .unwrap();
        past
    }

    fn mtime(path: &Path) -> SystemTime {
        std::fs::metadata(path).unwrap().modified().unwrap()
    }

    #[test_id(t7b5jpd)]
    #[test]
    fn unchanged_content_writes_no_data_and_the_mtime_moves_only_on_touch() {
        let d = testkit::TempDir::new("ports-state");
        for (i, write) in BOTH.iter().enumerate() {
            let p = d.join(format!("f{i}"));
            assert!(
                write(&p, "a", Unchanged::Leave).unwrap(),
                "a missing file is written"
            );
            let past = aged(&p);
            let before = data_writes();
            assert!(!write(&p, "a", Unchanged::Leave).unwrap());
            assert_eq!(mtime(&p), past);
            assert!(!write(&p, "a", Unchanged::Touch).unwrap());
            assert!(mtime(&p) > past);
            assert_eq!(data_writes(), before);
            assert!(write(&p, "b", Unchanged::Leave).unwrap());
            assert_eq!(
                (data_writes(), std::fs::read_to_string(&p).unwrap()),
                (before + 1, "b".to_string())
            );
        }
        assert_eq!(
            std::fs::read_dir(d.path()).unwrap().count(),
            2,
            "no temp file is left"
        );
    }

    #[test_id(txhzxl7)]
    #[test]
    fn a_write_that_cannot_land_is_an_error() {
        let d = testkit::TempDir::new("ports-state-err");
        for write in BOTH {
            assert!(write(&d.join("no/such/dir"), "a", Unchanged::Leave).is_err());
        }
    }
}
