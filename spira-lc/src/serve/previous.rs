//! The previous version kept one file per request id under `lc-ledger/` in the run directory.
//! The first start of this version reads that directory once, keeps what is younger than the
//! record's TTL, and removes it.

use std::path::Path;
use std::time::SystemTime;

use super::record::{Kept, Record};
use crate::callers::Answer;

const KEPT_DIR: &str = "lc-ledger";

/// The id a file name stands for: alphanumerics as they are, anything else as `_` and two hex digits.
fn id_of(name: &str) -> Option<String> {
    let b = name.as_bytes();
    let mut id = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'_' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            id.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            id.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(id).ok()
}

fn answer_of(text: &str) -> Option<Answer> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    Some(Answer {
        code: v["code"].as_i64()? as i32,
        stdout: v["stdout"].as_str()?.to_string(),
        stderr: v["stderr"].as_str()?.to_string(),
        ..Default::default()
    })
}

pub(super) fn import(run: &Path, into: &Record) -> Result<(), String> {
    let dir = run.join(KEPT_DIR);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("cannot read {}: {e}", dir.display())),
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let at_ms = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_millis() as u64);
        let (kept, id) = match name.strip_suffix(".begun") {
            Some(stem) => (Some(Kept::Begun), id_of(stem)),
            None if name.ends_with(".tmp") => (None, None),
            None => (
                std::fs::read_to_string(entry.path())
                    .ok()
                    .and_then(|t| answer_of(&t))
                    .map(Kept::Answered),
                id_of(&name),
            ),
        };
        if let (Some(kept), Some(id)) = (kept, id) {
            into.take_entry(id, kept, at_ms);
        }
    }
    std::fs::remove_dir_all(&dir).map_err(|e| format!("cannot remove {}: {e}", dir.display()))
}
