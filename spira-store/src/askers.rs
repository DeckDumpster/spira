//! What an asker keeps of the store calls it made: one line each in `<run>/<asker>.asks`, which
//! `edda` reads. Nothing here decides anything, and a line that cannot be written is lost.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

pub const EXTENSION: &str = "asks";
/// The asker that is the scheduler: its effects' answers, kept by the effect's request id.
pub const SCHEDULER: &str = "scheduler";

pub fn path(run: &Path, asker: &str) -> PathBuf {
    run.join(format!("{asker}.{EXTENSION}"))
}

pub fn append(file: &Path, line: &Value) {
    let text = format!("{line}\n");
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
        .and_then(|mut f| f.write_all(text.as_bytes()));
}

/// What an effect of the scheduler was answered by the store.
pub fn effect_answered(of: &str, at_ms: u64, revs: &[u64], seen: u64) -> Value {
    json!({"of": of, "at": at_ms, "revs": revs, "seen": seen})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tr2k8ma)]
    #[test]
    fn lines_are_appended_one_each_and_a_missing_directory_loses_the_line_quietly() {
        let dir = testkit::TempDir::new("askers");
        let file = path(dir.path(), SCHEDULER);
        append(&file, &effect_answered("k1", 5, &[3, 4], 4));
        append(&file, &effect_answered("k2", 6, &[], 4));
        append(&dir.path().join("absent/x.asks"), &json!({}));
        let text = std::fs::read_to_string(file).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines[0]["revs"], json!([3, 4]));
        assert_eq!(lines[1]["of"], "k2");
        assert_eq!(lines.len(), 2);
    }
}
