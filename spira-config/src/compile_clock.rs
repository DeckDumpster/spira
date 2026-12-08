//! How `work test` tells the session it runs in that a compile is running: one marker per
//! compiling process, in the directory the session launcher names in [`DIR_ENV`]. A marker
//! counts only while the process that wrote it is running.

use std::path::{Path, PathBuf};

use crate::admission::{Procs, RealProcs};

pub const DIR_ENV: &str = "WORK_COMPILE_MARKS";

/// In the same directory: the whole seconds the session's clock has stood still, written by
/// the launcher for a session reading how long it has left.
pub const COMPILED_SECS_FILE: &str = "compiled_secs";

/// The marker of this process's compile, removed on drop.
#[must_use]
pub struct Compiling(PathBuf);

impl Drop for Compiling {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Marks this process as compiling in `dir`.
pub fn begin(dir: &Path) -> std::io::Result<Compiling> {
    let pid = std::process::id();
    let start = RealProcs
        .start_of(pid)
        .ok_or_else(|| std::io::Error::other("this process has no readable start time"))?;
    mark(dir, pid, start)
}

pub fn mark(dir: &Path, pid: u32, start: u64) -> std::io::Result<Compiling> {
    let file = dir.join(pid.to_string());
    std::fs::write(&file, start.to_string())?;
    Ok(Compiling(file))
}

/// Whether any marker in `dir` belongs to a process `start_of` still reports running.
pub fn any_running(dir: &Path, start_of: &dyn Fn(u32) -> Option<u64>) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|e| {
        let pid = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok());
        let start = std::fs::read_to_string(e.path())
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok());
        matches!((pid, start), (Some(p), Some(s)) if start_of(p) == Some(s))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tlyc4mw)]
    #[test]
    fn a_marker_counts_only_while_the_very_process_that_wrote_it_runs() {
        let d = testkit::TempDir::new("compile-clock");
        let at = |start: Option<u64>| any_running(&d, &|pid| start.filter(|_| pid == 41));
        assert!(!at(Some(7)), "no marker");
        let held = mark(&d, 41, 7).unwrap();
        assert!(at(Some(7)));
        assert!(!at(None), "the process died");
        assert!(!at(Some(8)), "its pid was reused");
        drop(held);
        assert!(!at(Some(7)), "the compile ended");
    }
}
