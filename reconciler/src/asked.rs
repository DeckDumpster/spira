//! Since when a source program has been asked for something it still owes, one file for each name
//! under a directory of the run directory. It outlives the program's process, and what another
//! scheduler life wrote is not read.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Kept {
    life: String,
    since: Option<u64>,
}

pub struct Asked {
    dir: PathBuf,
    life: String,
}

impl Asked {
    /// None for a run directory that names nothing: nothing is kept then.
    pub fn under(run: PathBuf, of: &str, life: String) -> Option<Asked> {
        (!run.as_os_str().is_empty()).then(|| Asked {
            dir: run.join(format!("{of}-asked")),
            life,
        })
    }

    fn read(&self, name: &str) -> Option<Kept> {
        serde_json::from_str(&std::fs::read_to_string(self.dir.join(name)).ok()?).ok()
    }

    /// Whether it was written. Renamed into place: another instance may be reading.
    fn write(&self, name: &str, since: Option<u64>) -> bool {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let next = self.dir.join(format!(
            ".{name}.{}.{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let kept = Kept {
            life: self.life.clone(),
            since,
        };
        let written = std::fs::create_dir_all(&self.dir)
            .and_then(|()| Ok(serde_json::to_vec(&kept)?))
            .and_then(|bytes| std::fs::write(&next, bytes))
            .and_then(|()| std::fs::rename(&next, self.dir.join(name)));
        if let Err(e) = &written {
            eprintln!("asked: {}: {e}", self.dir.join(name).display()); // loop-safe: no event loop here
        }
        written.is_ok()
    }

    /// When `name` was first asked for and owed. None when that cannot be kept: a time that
    /// started again at every ask would hold a silent name quiet for good.
    pub fn ask(&self, name: &str, now_secs: u64) -> Option<u64> {
        let held = self
            .read(name)
            .filter(|k| k.life == self.life)
            .and_then(|k| k.since);
        held.or_else(|| self.write(name, Some(now_secs)).then_some(now_secs))
    }

    /// `name` is owed nothing: its next ask is a first one.
    pub fn settle(&self, name: &str) {
        self.write(name, None);
    }

    /// Whether this is where this life first meets `name`, which it has then not asked for. A name
    /// no life has kept counts when `unkept` says so.
    pub fn begin(&self, name: &str, unkept: bool) -> bool {
        let new = self.read(name).map_or(unkept, |k| k.life != self.life);
        new && self.write(name, None)
    }
}
