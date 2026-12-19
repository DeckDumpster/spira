//! What an asker keeps of the store calls it made: one line each in `<run>/<asker>.asks`, which
//! `edda` reads. Nothing here decides anything, and a line that cannot be written is lost.

use std::io::Write;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::{Arc, Mutex};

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

/// The id a program's first entry has, and what its later store calls name as their `because`.
pub const RUN: &str = "run:";
/// A GitHub delivery's entry id, `gh:<delivery>`.
pub const DELIVERY: &str = "gh:";

pub use ports::asker::STARTED_BY;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// What handed this process the id that started it, when something did.
fn handed() -> Option<String> {
    std::env::var(STARTED_BY).ok().filter(|v| !v.is_empty())
}

/// The first entry of a program's start: its program, commit and configuration, and what started
/// it when something said so.
pub fn started_line(id: &str, program: &str, because: Option<&str>, at_ms: u64) -> Value {
    let release = std::env::var(spira_config::RELEASE_ENV).unwrap_or_default();
    let commit = spira_config::resolve::read_manifest_field(Path::new(&release), "commit");
    let toml = spira_config::process::spec().unwrap_or_default();
    let digest = std::fs::read(&toml).ok().map(|b| {
        use sha2::{Digest, Sha256};
        let sum = Sha256::digest(b);
        sum.iter()
            .take(6)
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    });
    json!({
        "id": id, "kind": "started", "program": program, "at": at_ms,
        "commit": commit, "config": {"spec": toml, "digest": digest}, "because": because,
    })
}

/// A program's own run: its store calls name it as their `because` until it is dropped.
pub struct Run {
    id: String,
    _entered: Option<ports::asker::Entered>,
}

impl Run {
    pub fn id(&self) -> &str {
        &self.id
    }
}

/// Starts the run of `program`. A program handed the id of what started it keeps its first
/// entry now and hands the same id's descendants on; one started by hand or a timer keeps it
/// only with the first call that is kept (a read is not), naming no cause, and keeps nothing when
/// it makes none. `always` keeps it now either way.
/// Nothing here can stop the program: with the key off, or no run directory, it runs as before.
pub fn begin(program: &str, always: bool) -> Option<Run> {
    if !spira_config::process::starts_named() {
        return None;
    }
    let program_name = program.to_string();
    begin_with(program, always, handed(), move |line| {
        if let Ok(run) = spira_config::process::run_dir() {
            append(&path(&run, &program_name), line);
        }
    })
}

fn begin_with(
    program: &str,
    always: bool,
    because: Option<String>,
    write: impl Fn(&Value) + Send + Sync + 'static,
) -> Option<Run> {
    let id = format!("{RUN}{program}:{}-{}", std::process::id(), now_ms());
    let at = now_ms();
    let keep = {
        let (id, program, because) = (id.clone(), program.to_string(), because.clone());
        move || write(&started_line(&id, &program, because.as_deref(), at))
    };
    let ask = if because.is_some() || always {
        keep();
        std::env::set_var(STARTED_BY, &id);
        ports::asker::Ask::new(&id)
    } else {
        ports::asker::Ask::on_first_use(&id, keep)
    };
    Some(Run {
        id,
        _entered: Some(ports::asker::enter(Some(ask))),
    })
}

/// This thread's store calls under the id that started the process, with no entry of its own:
/// for a helper whose caller already kept the start.
pub fn under_handed() -> Option<ports::asker::Entered> {
    if !spira_config::process::starts_named() {
        return None;
    }
    handed().map(|id| ports::asker::enter(Some(ports::asker::Ask::new(&id))))
}

/// The id of the session or program run that started this process, when it is one of ours.
pub fn started_by_run() -> Option<String> {
    spira_config::process::starts_named()
        .then(handed)
        .flatten()
        .filter(|id| id.starts_with(RUN))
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

    #[test_id(tq7n4xc)]
    #[test]
    fn a_run_with_no_cause_keeps_its_start_with_the_first_kept_call_and_not_for_a_read() {
        let call = |argv: &[&str]| {
            let argv: Vec<String> = argv.iter().map(|a| a.to_string()).collect();
            crate::lc_call::encode_request(&argv, None, None, None).unwrap();
        };
        let lines = || Arc::new(Mutex::new(Vec::<Value>::new()));
        let (read, write) = (lines(), lines());
        let sink = |into: &Arc<Mutex<Vec<Value>>>| {
            let into = into.clone();
            move |v: &Value| into.lock().unwrap().push(v.clone())
        };
        {
            let _run = begin_with("t", false, None, sink(&read)).unwrap();
            call(&["rc", "get", "--json", "{}"]);
            call(&["rc", "list", "--json", "{}"]);
            call(&["show", "x"]);
        }
        assert!(read.lock().unwrap().is_empty());
        {
            let _run = begin_with("t", false, None, sink(&write)).unwrap();
            call(&["rc", "get", "--json", "{}"]);
            assert!(write.lock().unwrap().is_empty());
            call(&["rc", "txn", "--json", "{}"]);
            call(&["rc", "txn", "--json", "{}"]);
        }
        let kept = write.lock().unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0]["kind"], "started");
        assert!(kept[0]["because"].is_null());
    }
}
