//! The exit of a dwarf unit's main process, kept past the unit: the manager collects a transient
//! unit when it ends, and a collected unit reports no exit. One file per attempt id, written by
//! the unit's `ExecStopPost` and removed with the attempt.

use std::path::{Path, PathBuf};

use runtime::units::Exit;

/// The `worker-host` verb a unit's `ExecStopPost` runs.
pub const VERB: &str = "record-exit";

const DIR: &str = "attempt-exits";
const PART: &str = ".part";

fn path(run: &Path, attempt: &str) -> PathBuf {
    run.join(DIR).join(attempt)
}

/// The `ExecStopPost` argv that records `attempt`'s exit under `run`.
pub fn argv(recorder: &str, run: &Path, attempt: &str) -> Vec<String> {
    vec![
        recorder.into(),
        VERB.into(),
        path(run, attempt).display().to_string(),
    ]
}

/// Writes what the manager told `ExecStopPost` (`$EXIT_CODE`, `$EXIT_STATUS`) to `to`; nothing
/// is written when it told nothing.
pub fn record(to: &Path, code: Option<String>, status: Option<String>) -> Result<(), String> {
    let (Some(code), Some(status)) = (code, status) else {
        return Ok(());
    };
    let mut part = to.as_os_str().to_owned();
    part.push(PART);
    let write = || {
        if let Some(dir) = to.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&part, format!("{code} {status}\n"))?;
        std::fs::rename(&part, to)
    };
    write().map_err(|e| format!("{}: {e}", to.display()))
}

/// How a main process was seen to end.
#[derive(Debug, PartialEq, Eq)]
pub enum Witnessed {
    Code(i32),
    /// The signal, by name or number as the witness gave it.
    Signal(String),
}

impl Witnessed {
    pub fn of(exit: Exit) -> Option<Witnessed> {
        match exit {
            Exit::Code(c) => Some(Witnessed::Code(c)),
            Exit::Signal(s) => Some(Witnessed::Signal(s.to_string())),
            Exit::Unknown => None,
        }
    }

    fn parse(line: &str) -> Option<Witnessed> {
        let (code, status) = line.trim().split_once(' ')?;
        match code {
            "exited" => status.parse().ok().map(Witnessed::Code),
            "killed" | "dumped" => Some(Witnessed::Signal(status.into())),
            _ => None,
        }
    }

    pub fn clean(&self) -> bool {
        *self == Witnessed::Code(0)
    }

    /// The words an attempt's outcome carries.
    pub fn say(seen: Option<&Witnessed>) -> String {
        match seen {
            Some(Witnessed::Code(c)) => format!("exit code {c}"),
            Some(Witnessed::Signal(s)) => format!("killed by signal {s}"),
            None => "no exit was witnessed".into(),
        }
    }
}

/// The exit recorded for `attempt`, if one was.
pub fn read(run: &Path, attempt: &str) -> Option<Witnessed> {
    Witnessed::parse(&std::fs::read_to_string(path(run, attempt)).ok()?)
}

pub fn forget(run: &Path, attempt: &str) {
    let _ = std::fs::remove_file(path(run, attempt));
}

/// The record files under `run`, finished or not.
pub fn listed(run: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(run.join(DIR))
        .map(|d| d.flatten().map(|e| e.path()).collect())
        .unwrap_or_default()
}

/// Removes each of `records` whose attempt is no longer open.
pub fn sweep(records: Vec<PathBuf>, open: impl Fn(&str) -> bool) {
    for record in records {
        let name = record.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !open(name.strip_suffix(PART).unwrap_or(name)) {
            let _ = std::fs::remove_file(&record);
        }
    }
}
