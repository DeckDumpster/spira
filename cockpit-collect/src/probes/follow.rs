//! Following an append-only file: what has been taken in, so a later read takes only the rest.

use std::fs::Metadata;
use std::io::{BufRead, Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

#[derive(Clone, Copy)]
pub struct FileState {
    pub dev: u64,
    pub ino: u64,
    pub offset: u64,
}

impl FileState {
    pub fn at(meta: &Metadata, offset: u64) -> Self {
        FileState {
            dev: meta.dev(),
            ino: meta.ino(),
            offset,
        }
    }

    /// Whether `meta` is a file other than the one followed, or the same one cut short.
    pub fn restarts(&self, meta: &Metadata) -> bool {
        (self.dev, self.ino) != (meta.dev(), meta.ino()) || meta.len() < self.offset
    }

    /// Hands `line` each whole line appended up to `meta`'s length; a replaced or shortened
    /// file is read again from its start. `bytes_read` counts what was read, torn tail included.
    /// `false` when a read failed, so lines may be waiting past the offset.
    pub fn read_appended(
        &mut self,
        path: &Path,
        meta: &Metadata,
        bytes_read: &mut u64,
        mut line: impl FnMut(&[u8]),
    ) -> bool {
        if self.restarts(meta) {
            *self = FileState::at(meta, 0);
        }
        if meta.len() == self.offset {
            return true;
        }
        let Ok(mut f) = std::fs::File::open(path) else {
            return false;
        };
        if f.seek(SeekFrom::Start(self.offset)).is_err() {
            return false;
        }
        let mut reader = std::io::BufReader::new(f.take(meta.len() - self.offset));
        let mut buf = Vec::new();
        loop {
            buf.clear();
            let n = match reader.read_until(b'\n', &mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(_) => return false,
            };
            *bytes_read += n as u64;
            if buf.last() != Some(&b'\n') {
                break;
            }
            self.offset += n as u64;
            line(&buf);
        }
        true
    }
}
