//! How `work test` tells the session it runs in that a compile is running: one marker per
//! compiling process, in the directory the session launcher names in [`DIR_ENV`]. A marker
//! counts only while the process that wrote it is running.

use std::path::{Path, PathBuf};

pub const DIR_ENV: &str = crate::env_names::COMPILE_MARKS;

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
    let start = process_start(pid)
        .ok_or_else(|| std::io::Error::other("this process has no readable start time"))?;
    mark(dir, pid, start)
}

pub fn mark(dir: &Path, pid: u32, start: u64) -> std::io::Result<Compiling> {
    let file = dir.join(pid.to_string());
    std::fs::write(&file, start.to_string())?;
    Ok(Compiling(file))
}

/// The start time of process `pid` in clock ticks since boot (field 22 of `/proc/<pid>/stat`);
/// `None` when it does not exist.
pub fn process_start(pid: u32) -> Option<u64> {
    // stat_fields()[0] is field 3 (state); starttime is field 22, so [19].
    process_stat_fields(pid)?.get(19)?.parse().ok()
}

/// The fields of `/proc/<pid>/stat` after the command name, from field 3 (the state); `None`
/// when the process does not exist.
pub fn process_stat_fields(pid: u32) -> Option<Vec<String>> {
    let s = std::fs::read_to_string(format!("{}/{pid}/stat", crate::paths::PROC)).ok()?;
    // comm may contain spaces and parens: the fields after it start past the LAST ')'.
    let rest = &s[s.rfind(')')? + 1..];
    Some(rest.split_whitespace().map(str::to_string).collect())
}

/// Whether a marked compile in `dir` still runs: any marker whose process is running now.
pub fn compiling(dir: &Path) -> bool {
    any_running(dir, &process_start)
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

    #[test_id(t5l19oy)]
    #[test]
    fn a_process_that_marks_itself_is_compiling_until_the_mark_is_dropped() {
        let d = testkit::TempDir::new("compile-marks-self");
        assert!(!compiling(&d));
        let held = begin(&d).unwrap();
        assert!(compiling(&d));
        drop(held);
        assert!(!compiling(&d));
    }
}
