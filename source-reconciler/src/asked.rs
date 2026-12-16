//! Since when each main-health row has been owed an answer, in the run directory: it outlives this
//! program's process, and what another scheduler life wrote is not read.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::read::Host;

#[derive(Default, Serialize, Deserialize)]
struct Kept {
    life: String,
    rows: BTreeMap<String, u64>,
}

pub struct Asked {
    path: PathBuf,
    life: String,
}

impl Asked {
    pub fn of(host: &dyn Host) -> Option<Asked> {
        match host.run_dir() {
            Ok(run) => Some(Asked {
                path: reconciler_engine::paths::main_health_asked(&run),
                life: host.life(),
            }),
            Err(e) => {
                eprintln!("source-reconciler: first asks are not kept: {e}"); // loop-safe: no event loop here
                None
            }
        }
    }

    fn read(&self) -> Option<Kept> {
        let text = std::fs::read_to_string(&self.path).ok()?;
        serde_json::from_str::<Kept>(&text)
            .ok()
            .filter(|k| k.life == self.life)
    }

    fn kept(&self) -> Kept {
        self.read().unwrap_or_else(|| Kept {
            life: self.life.clone(),
            rows: BTreeMap::new(),
        })
    }

    /// Whether it was written. Renamed into place: a second instance may be reading.
    fn write(&self, kept: &Kept) -> bool {
        let next = self.path.with_extension(format!("{}", std::process::id()));
        let written = serde_json::to_vec(kept)
            .map_err(std::io::Error::from)
            .and_then(|bytes| std::fs::write(&next, bytes))
            .and_then(|()| std::fs::rename(&next, &self.path));
        if let Err(e) = &written {
            eprintln!("source-reconciler: {}: {e}", self.path.display()); // loop-safe: no event loop here
        }
        written.is_ok()
    }

    /// Whether this life had kept nothing until now.
    pub fn begin(&self) -> bool {
        self.read().is_none() && self.write(&self.kept())
    }

    /// Each of `rows` with the time it was first asked. None when that cannot be kept: a time that
    /// started again at every ask would hold a silent row quiet for good.
    pub fn ask(&self, rows: &[&str], now_secs: u64) -> BTreeMap<String, u64> {
        let mut kept = self.kept();
        for row in rows {
            kept.rows.entry(row.to_string()).or_insert(now_secs);
        }
        if self.write(&kept) {
            kept.rows
        } else {
            BTreeMap::new()
        }
    }

    /// `row` is owed nothing: its next ask is a first one.
    pub fn settle(&self, row: &str) {
        let mut kept = self.kept();
        if kept.rows.remove(row).is_some() {
            self.write(&kept);
        }
    }
}
