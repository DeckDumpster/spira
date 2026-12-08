//! An item the hold sweep tripped or found poisoned, handed to an agent to diagnose: the case the
//! sweep writes and the answer the agent leaves. The sweep and the agent's verbs share these files
//! and nothing else.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const CASE_KIND: &str = "hold-diagnosis";

/// One claim the breaker counted, or one attempt the poison counted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub ended_at: u64,
    pub note: String,
    /// The dwarf that held the claim; its segment of the item's session log carries this name.
    pub holder: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Case {
    pub kind: String,
    pub bead: String,
    pub repo: String,
    /// `breaker` or `poison`.
    pub trigger: String,
    /// What names this trip or poison among the item's others: the last exit's end, or the hold's start.
    pub id: String,
    pub started: u64,
    pub deadline: u64,
    pub reason: String,
    /// The item's session log, every claim's segment in it; it may not exist.
    pub transcript: String,
    pub claims: Vec<Claim>,
    /// The item's lifecycle events, one line each, oldest first.
    pub history: String,
    /// The bead that calls the diagnosing session; empty until it is filed.
    #[serde(default)]
    pub session: String,
    /// The steps of the verdict's act already taken, so a retried act repeats none.
    #[serde(default)]
    pub done: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Split,
    MissingInput,
    Harness,
    Rewrite,
}

impl Kind {
    pub fn parse(word: &str) -> Option<Kind> {
        [
            Kind::Split,
            Kind::MissingInput,
            Kind::Harness,
            Kind::Rewrite,
        ]
        .into_iter()
        .find(|k| k.word() == word)
    }

    pub fn word(self) -> &'static str {
        match self {
            Kind::Split => "split",
            Kind::MissingInput => "missing-input",
            Kind::Harness => "harness",
            Kind::Rewrite => "rewrite",
        }
    }
}

/// `detail` is the split proposed, the question asked, the defect found, or what the item gets wrong.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub kind: Kind,
    pub detail: String,
    /// What happens if nobody answers a `missing-input` question; empty for the others.
    pub default: String,
    pub diagnosis: String,
    pub evidence: String,
}

pub fn dir(run: &Path) -> PathBuf {
    run.join("hold-diagnosis")
}

pub fn case_path(run: &Path, bead: &str, trigger: &str, id: &str) -> PathBuf {
    dir(run).join(format!("{bead}-{trigger}-{id}.case.json"))
}

fn answer_path(case: &Path) -> PathBuf {
    let name = case
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    case.with_file_name(name.replace(".case.json", ".answer.json"))
}

fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| format!("{}: {e}", path.display()))
}

pub fn write_case(path: &Path, case: &Case) -> Result<(), String> {
    write_atomic(
        path,
        &serde_json::to_string_pretty(case).map_err(|e| e.to_string())?,
    )
}

pub fn read_case(path: &Path) -> Result<Case, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&text)
        .map_err(|e| format!("{}: not a hold-diagnosis case: {e}", path.display()))
}

/// Records the agent's answer to the case at `case`. Every answer names its diagnosis and the
/// evidence it rests on; a `missing-input` answer names the default; one past the deadline is refused.
pub fn write_answer(
    case: &Path,
    now: u64,
    kind: Kind,
    detail: &str,
    default: &str,
    diagnosis: &str,
    evidence: &str,
) -> Result<(), String> {
    let c = read_case(case)?;
    let blank = |s: &str| s.trim().is_empty();
    if blank(diagnosis) {
        return Err("an answer carries its diagnosis (on stdin)".into());
    }
    if blank(detail) {
        return Err(format!(
            "a {} answer carries its {} (--detail)",
            kind.word(),
            detail_name(kind)
        ));
    }
    if blank(evidence) {
        return Err(format!(
            "a {} answer names the evidence it rests on (--evidence)",
            kind.word()
        ));
    }
    if kind == Kind::MissingInput && blank(default) {
        return Err(
            "a missing-input answer names the default if nobody answers (--default)".into(),
        );
    }
    if now > c.deadline {
        return Err(format!(
            "the deadline passed {}s ago: the item is handled without an answer",
            now - c.deadline
        ));
    }
    let default = if kind == Kind::MissingInput {
        default.trim().to_string()
    } else {
        String::new()
    };
    let answer = Answer {
        kind,
        detail: detail.trim().to_string(),
        default,
        diagnosis: diagnosis.trim().to_string(),
        evidence: evidence.trim().to_string(),
    };
    write_atomic(
        &answer_path(case),
        &serde_json::to_string_pretty(&answer).map_err(|e| e.to_string())?,
    )
}

pub fn detail_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Split => "proposed split",
        Kind::MissingInput => "question",
        Kind::Harness => "defect",
        Kind::Rewrite => "account of what the item gets wrong",
    }
}

/// Whether a case needs a look the pass of `last_pass` did not give it: its answer arrived, or its
/// deadline fell, after that pass and by `now`.
pub fn due_since(run: &Path, last_pass: u64, now: u64) -> bool {
    let Ok(entries) = std::fs::read_dir(dir(run)) else {
        return false;
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.to_string_lossy().ends_with(".case.json"))
        .any(|case| {
            let answered = std::fs::metadata(answer_path(&case))
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .is_some_and(|t| t.as_secs() >= last_pass);
            let lapsed =
                read_case(&case).is_ok_and(|c| c.deadline >= last_pass && c.deadline < now);
            answered || lapsed
        })
}

/// Runs `step` unless the case at `path` already records it as taken, and records it once it has run.
pub fn once(
    path: &Path,
    name: &str,
    step: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let mut case = read_case(path)?;
    if case.done.iter().any(|d| d == name) {
        return Ok(());
    }
    step()?;
    case.done.push(name.to_string());
    write_case(path, &case)
}

/// Removes the case and its answer once the sweep has acted on them.
pub fn remove(case: &Path) {
    let _ = std::fs::remove_file(case);
    let _ = std::fs::remove_file(answer_path(case));
}

/// The first second after `now` at which a diagnosis a stranded row waits on has lapsed, so the
/// check that reads its verdict runs without an answer arriving.
pub fn next_lapse(run: &Path, now: u64, trigger: &str) -> Option<u64> {
    let entries = std::fs::read_dir(dir(run)).ok()?;
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.to_string_lossy().ends_with(".case.json"))
        .filter_map(|p| read_case(&p).ok())
        .filter(|c| c.trigger == trigger)
        .map(|c| c.deadline + 1)
        .filter(|at| *at > now)
        .min()
}

/// `Ok(None)` while no answer exists; `Err` for one that exists and cannot be read.
pub fn read_answer(case: &Path) -> Result<Option<Answer>, String> {
    let path = answer_path(case);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|e| format!("{}: not an answer: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case(deadline: u64) -> Case {
        Case {
            kind: CASE_KIND.into(),
            bead: "sp-a".into(),
            repo: "r".into(),
            trigger: "breaker".into(),
            id: "9".into(),
            started: 10,
            deadline,
            reason: String::new(),
            transcript: String::new(),
            done: vec![],
            claims: vec![],
            history: String::new(),
            session: String::new(),
        }
    }

    #[test_id(t86lqfy)]
    #[test]
    fn an_answer_is_refused_without_its_parts_and_after_the_deadline_and_read_back_when_whole() {
        let t = testkit::TempDir::new("hold-diagnosis");
        let path = case_path(t.path(), "sp-a", "breaker", "9");
        write_case(&path, &case(100)).unwrap();
        assert_eq!(read_answer(&path), Ok(None));
        assert!(
            write_answer(&path, 50, Kind::Split, "two items", "", " ", "e")
                .unwrap_err()
                .contains("diagnosis")
        );
        assert!(write_answer(&path, 50, Kind::Split, " ", "", "d", "e")
            .unwrap_err()
            .contains("proposed split"));
        assert!(write_answer(&path, 50, Kind::Harness, "bug", "", "d", "")
            .unwrap_err()
            .contains("evidence"));
        assert!(
            write_answer(&path, 50, Kind::MissingInput, "which?", "", "d", "e")
                .unwrap_err()
                .contains("default")
        );
        assert!(write_answer(&path, 101, Kind::Rewrite, "x", "", "d", "e")
            .unwrap_err()
            .contains("deadline"));
        assert_eq!(read_answer(&path), Ok(None));
        write_answer(
            &path,
            50,
            Kind::MissingInput,
            "which input?",
            "drop it",
            "d",
            "the notes",
        )
        .unwrap();
        let a = read_answer(&path).unwrap().unwrap();
        assert_eq!(
            (a.kind, a.detail.as_str(), a.default.as_str()),
            (Kind::MissingInput, "which input?", "drop it")
        );
    }

    #[test_id(tkb8e3p)]
    #[test]
    fn the_next_lapse_is_the_earliest_unlapsed_deadline_of_the_named_trigger() {
        let t = testkit::TempDir::new("hold-diagnosis-lapse");
        assert_eq!(next_lapse(t.path(), 0, "strand"), None, "no case directory");
        for (bead, trigger, deadline) in [
            ("sp-a", "strand", 500),
            ("sp-b", "strand", 300),
            ("sp-c", "strand", 50),
            ("sp-d", "breaker", 200),
        ] {
            write_case(
                &case_path(t.path(), bead, trigger, "1"),
                &Case {
                    bead: bead.into(),
                    trigger: trigger.into(),
                    ..case(deadline)
                },
            )
            .unwrap();
        }
        assert_eq!(
            next_lapse(t.path(), 100, "strand"),
            Some(301),
            "the lapsed one and another trigger's are not counted"
        );
        assert_eq!(next_lapse(t.path(), 600, "strand"), None);
    }

    #[test_id(tuftxkh)]
    #[test]
    fn an_answer_file_that_is_not_an_answer_is_unreadable_not_absent() {
        let t = testkit::TempDir::new("hold-diagnosis-bad");
        let path = case_path(t.path(), "sp-a", "poison", "1");
        write_case(&path, &case(100)).unwrap();
        std::fs::write(answer_path(&path), "{").unwrap();
        assert!(read_answer(&path).is_err());
    }

    #[test_id(ta3yjbw)]
    #[test]
    fn a_case_is_due_when_its_answer_arrived_or_its_deadline_fell_since_the_last_pass() {
        let t = testkit::TempDir::new("hold-diagnosis-due");
        assert!(!due_since(t.path(), 0, 1000), "no case directory");
        let path = case_path(t.path(), "sp-a", "breaker", "9");
        write_case(&path, &case(500)).unwrap();
        assert!(!due_since(t.path(), 100, 400), "neither yet");
        assert!(
            due_since(t.path(), 100, 600),
            "the deadline fell after the last pass"
        );
        assert!(
            !due_since(t.path(), 501, 600),
            "the deadline fell before the last pass, which saw it"
        );
        write_answer(&path, 50, Kind::Split, "two", "", "d", "e").unwrap();
        assert!(
            due_since(t.path(), 0, 10),
            "an answer written since the last pass"
        );
        remove(&path);
        assert!(!due_since(t.path(), 0, 1000));
    }

    #[test_id(t8sdynn)]
    #[test]
    fn each_verdict_word_parses_back_to_its_kind() {
        for k in [
            Kind::Split,
            Kind::MissingInput,
            Kind::Harness,
            Kind::Rewrite,
        ] {
            assert_eq!(Kind::parse(k.word()), Some(k));
        }
        assert_eq!(Kind::parse("drop"), None);
    }
}
