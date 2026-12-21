//! `work review` in a box: the session's own tool reviews, in a second box whose work tree is
//! read-only, behind the same adapter and fences. No command of either box sees the sign-in.

use std::path::{Path, PathBuf};

use saga::{Body, Entry, Sort, Speaker};

use crate::boxed::BoxSpec;
use crate::session::{Launcher, RealLauncher, SessionSpec, Stop};

pub const REVIEWER_PROMPT: &str = include_str!("../../spira/runes/reviewer.md");
pub const DEFAULT_SECS: u64 = 600;

/// How the reviewer of a boxed session is started.
#[derive(Debug, Clone)]
pub struct Reviewer {
    /// The adapter's command line, the engine's to be appended.
    pub outer: Vec<String>,
    /// The tool in the box.
    pub prog: String,
    pub args: Vec<String>,
    /// The review box's own scratch directory.
    pub state: PathBuf,
    pub saga: PathBuf,
}

/// What `--timeout` asks of the review, else the default.
pub fn timeout_secs(args: &[String]) -> u64 {
    args.iter()
        .position(|a| a == "--timeout")
        .and_then(|i| args.get(i + 1)?.parse().ok())
        .unwrap_or(DEFAULT_SECS)
}

/// The reviewer's findings: what it said after its last call. `None` when it said nothing.
pub fn findings(saga: &[Entry]) -> Option<String> {
    let said: Vec<&str> = saga
        .iter()
        .rev()
        .take_while(|e| !matches!(e.body, Body::CallStarted { .. } | Body::CallEnded { .. }))
        .filter_map(|e| match &e.body {
            Body::Message {
                speaker: Speaker::Agent,
                sort: Sort::Said,
                text,
            } => Some(text.trim()),
            _ => None,
        })
        .filter(|t| !t.is_empty())
        .collect();
    (!said.is_empty()).then(|| said.into_iter().rev().collect::<Vec<_>>().join("\n"))
}

/// The reviewer's findings over `input`, the item and the branch's diff.
pub fn run(
    session: &SessionSpec,
    bx: &BoxSpec,
    input: &str,
    timeout_secs: u64,
) -> Result<String, String> {
    let reviewer = bx
        .reviewer
        .as_ref()
        .ok_or("this box names no reviewer: its tool has no adapter on this host")?;
    // Named after the saga, so neither is one of the session's own files.
    let task = reviewer.saga.with_extension("task.md");
    let log = reviewer.saga.with_extension("log");
    std::fs::write(&task, format!("{REVIEWER_PROMPT}{input}"))
        .map_err(|e| format!("cannot write {}: {e}", task.display()))?;
    for old in [&log, &reviewer.saga] {
        let _ = std::fs::remove_file(old);
    }
    let spec = SessionSpec {
        prog: reviewer.prog.clone(),
        args: reviewer.args.clone(),
        stdin_file: task,
        log: log.clone(),
        timeout: Some(timeout_secs),
        boxed: Some(BoxSpec {
            state: reviewer.state.clone(),
            outer: reviewer.outer.clone(),
            read_only: true,
            reviewer: None,
            ..bx.clone()
        }),
        ..session.clone()
    };
    let stop = Stop::default();
    let rc = RealLauncher.run(&spec, &stop);
    let failed = |why: String| format!("{why}; the reviewer's log is {}", log.display());
    if let Some(why) = stop.executor_failure() {
        return Err(failed(why));
    }
    if rc != 0 {
        return Err(failed(format!("the reviewer session ended rc={rc}")));
    }
    read(&reviewer.saga)
        .and_then(|saga| findings(&saga).ok_or("the reviewer returned no findings".to_string()))
        .map_err(failed)
}

fn read(path: &Path) -> Result<Vec<Entry>, String> {
    let text = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    saga::entries(&text, "").map_err(|e| format!("{}: {e:?}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tbr6h3s)]
    #[test]
    fn the_drills_stand_in_answers_a_review_behind_the_real_adapter() {
        let d = testkit::TempDir::new("stand-in-review");
        let script = testkit::manifest_dir()
            .join("../spira")
            .join(crate::drill::STAND_IN);
        let task = d.join("task");
        std::fs::write(&task, "review this").unwrap();
        let saga = d.join("saga");
        let ran = std::process::Command::new(testkit::bin_exe("saga-adapter"))
            .args(["acp", "--system-bytes", "0", "--saga"])
            .arg(&saga)
            .args(["--", system_paths::BIN_BASH])
            .arg(script)
            .stdin(std::fs::File::open(&task).unwrap())
            .current_dir(d.path())
            .output()
            .unwrap();
        assert!(ran.status.success(), "{ran:?}");
        assert_eq!(
            findings(&read(&saga).unwrap()).as_deref(),
            Some("No findings.")
        );
    }

    #[test_id(tbr1x4k)]
    #[test]
    fn findings_are_what_was_said_after_the_last_call_and_silence_is_none() {
        let said = saga::make::said;
        let call = r#"{"at":1,"entry":"call_started","id":"c","kind":"read","name":"read_file","input":{},"background":{"told":"not"},"speaker":"agent"}"#;
        let parse = |text: String| saga::entries(text.as_bytes(), "").unwrap();
        let saga = parse(format!(
            "{}{}{call}\n{}",
            saga::make::opened(),
            said("reading"),
            said("- a.rs:1 wrong")
        ));
        assert_eq!(findings(&saga).as_deref(), Some("- a.rs:1 wrong"));
        let silent = parse(format!(
            "{}{}{call}\n",
            saga::make::opened(),
            said("reading")
        ));
        assert_eq!(findings(&silent), None);
    }
}
