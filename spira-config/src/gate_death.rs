//! A branch's certification gate that died twice running, handed to a mender to judge: the case the
//! landing pass writes, the evidence ledgers it keeps, and the answer the mender leaves. The pass
//! and the mender's verbs share these files and nothing else.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::branch_key::branch_key;

/// One dead gate run, as the pass saw it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Death {
    pub at: u64,
    pub tip: String,
    pub reason: String,
    /// The gate's `ran=` word: what the trial judged by, or the wall it died at (`300s`).
    pub ran: String,
    pub phases: String,
    /// The host's pressure readings when the pass saw this death.
    pub pressure: String,
    pub tail: String,
}

impl Death {
    /// The seconds the run lasted, when `ran=` says so (`298s`).
    pub fn wall_secs(&self) -> Option<u64> {
        self.ran.strip_suffix('s')?.parse().ok()
    }

    /// The run's window: from its start (the wall before `at`) to `at`.
    pub fn window(&self) -> (u64, u64) {
        (
            self.at.saturating_sub(self.wall_secs().unwrap_or(0)),
            self.at,
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Case {
    pub kind: String,
    pub repo: String,
    pub branch: String,
    pub bead: String,
    pub tip: String,
    pub started: u64,
    pub deadline: u64,
    pub deaths: Vec<Death>,
    /// The ledger files the evidence tools read.
    pub gate_runs: String,
    pub sccache: String,
}

pub const CASE_KIND: &str = "gate-death";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Branch,
    Host,
    Unsure,
}

impl Kind {
    pub fn parse(word: &str) -> Option<Kind> {
        match word {
            "branch" => Some(Kind::Branch),
            "host" => Some(Kind::Host),
            "unsure" => Some(Kind::Unsure),
            _ => None,
        }
    }
    pub fn word(self) -> &'static str {
        match self {
            Kind::Branch => "branch",
            Kind::Host => "host",
            Kind::Unsure => "unsure",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub kind: Kind,
    pub diagnosis: String,
    pub evidence: String,
}

pub fn dir(run: &Path) -> PathBuf {
    run.join("gate-death")
}

pub fn case_path(run: &Path, branch: &str, tip: &str) -> PathBuf {
    dir(run).join(format!("{}-{tip}.case.json", branch_key(branch)))
}

fn answer_path(case: &Path) -> PathBuf {
    let name = case
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    case.with_file_name(name.replace(".case.json", ".answer.json"))
}

pub fn ledger_gate_runs(run: &Path) -> PathBuf {
    run.join("gate-runs.ledger")
}

pub fn ledger_sccache(run: &Path) -> PathBuf {
    run.join("sccache-wedge.ledger")
}

const LEDGER_KEEP: usize = 400;

/// Appends one line to a ledger, keeping the newest `LEDGER_KEEP`.
pub fn append_ledger(path: &Path, line: &str) -> std::io::Result<()> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut lines: Vec<&str> = text.lines().collect();
    lines.push(line);
    let from = lines.len().saturating_sub(LEDGER_KEEP);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, format!("{}\n", lines[from..].join("\n")))
}

/// `<at>\t<branch>\t<tip>\t<outcome>\t<reason>\t<wall>`.
pub fn gate_run_line(
    at: u64,
    branch: &str,
    tip: &str,
    outcome: &str,
    reason: &str,
    ran: &str,
) -> String {
    format!("{at}\t{branch}\t{tip}\t{outcome}\t{reason}\t{ran}")
}

/// `<at>\twedged|healthy\t<detail>`.
pub fn sccache_line(at: u64, wedged: bool, detail: &str) -> String {
    format!(
        "{at}\t{}\t{}",
        if wedged { "wedged" } else { "healthy" },
        detail.replace('\n', " ")
    )
}

/// Notes one wedge-check answer: when it differs from the last one, or the last is `SAMPLE_EVERY` old.
pub fn note_sccache(path: &Path, now: u64, wedged: bool, detail: &str) {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let last = text
        .lines()
        .next_back()
        .map(|l| l.split('\t').collect::<Vec<_>>());
    let fresh = last.as_ref().is_some_and(|f| {
        f.get(1) == Some(&if wedged { "wedged" } else { "healthy" })
            && f.first()
                .and_then(|a| a.parse::<u64>().ok())
                .is_some_and(|at| now < at + SAMPLE_EVERY)
    });
    if !fresh {
        let _ = append_ledger(path, &sccache_line(now, wedged, detail));
    }
}

const SAMPLE_EVERY: u64 = 300;

pub fn write_case(path: &Path, case: &Case) -> Result<(), String> {
    let text = serde_json::to_string_pretty(case).map_err(|e| e.to_string())?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| format!("{}: {e}", path.display()))
}

pub fn read_case(path: &Path) -> Result<Case, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&text)
        .map_err(|e| format!("{}: not a gate-death case: {e}", path.display()))
}

/// Records the mender's answer to the case at `case`. A `branch` or `host` answer names the
/// evidence it rests on, and one past the case's deadline is refused.
pub fn write_answer(
    case: &Path,
    now: u64,
    kind: Kind,
    diagnosis: &str,
    evidence: &str,
) -> Result<(), String> {
    let c = read_case(case)?;
    if diagnosis.trim().is_empty() {
        return Err("an answer carries its diagnosis".into());
    }
    if kind != Kind::Unsure && evidence.trim().is_empty() {
        return Err(format!(
            "a {} answer names the evidence it rests on (--evidence)",
            kind.word()
        ));
    }
    if now > c.deadline {
        return Err(format!(
            "the deadline passed {}s ago: the gate's tip is judged without an answer",
            now - c.deadline
        ));
    }
    let answer = Answer {
        kind,
        diagnosis: diagnosis.trim().to_string(),
        evidence: evidence.trim().to_string(),
    };
    let text = serde_json::to_string_pretty(&answer).map_err(|e| e.to_string())?;
    let to = answer_path(case);
    let tmp = to.with_extension("tmp");
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, &to))
        .map_err(|e| format!("{}: {e}", to.display()))
}

pub fn read_answer(case: &Path) -> Option<Answer> {
    serde_json::from_str(&std::fs::read_to_string(answer_path(case)).ok()?).ok()
}

pub fn remove(case: &Path) {
    let _ = std::fs::remove_file(case);
    let _ = std::fs::remove_file(answer_path(case));
}

/// The `phases=` word of a gate's output, or its leading `name:from-to,…` line.
pub fn phases_of(out: &str) -> String {
    for line in out.lines() {
        if let Some(i) = line.find("phases=") {
            return line[i + 7..]
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_string();
        }
    }
    let phase = |l: &str| {
        !l.is_empty()
            && l.split(',').all(|p| {
                p.split_once(':').is_some_and(|(n, r)| {
                    !n.is_empty()
                        && n.chars().all(|c| c.is_ascii_lowercase() || c == '-')
                        && r.chars().all(|c| c.is_ascii_digit() || c == '-')
                })
            })
    };
    out.lines()
        .map(str::trim)
        .find(|l| phase(l))
        .unwrap_or("")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case(deadline: u64) -> Case {
        Case {
            kind: CASE_KIND.into(),
            repo: "r".into(),
            branch: "spira/sp-a".into(),
            bead: "sp-a".into(),
            tip: "t1".into(),
            started: 10,
            deadline,
            deaths: vec![],
            gate_runs: String::new(),
            sccache: String::new(),
        }
    }

    #[test_id(t43thnd)]
    #[test]
    fn phases_come_from_the_phases_word_or_the_leading_phase_line() {
        assert_eq!(
            phases_of("gate-worker: died: ran=298s phases=build:203\n"),
            "build:203"
        );
        assert_eq!(
            phases_of("build:68-129,test:77-215\ngate: VERDICT=NO_VERDICT reason=died\n"),
            "build:68-129,test:77-215"
        );
        assert_eq!(phases_of("nothing here\n"), "");
    }

    #[test_id(tk0qgex)]
    #[test]
    fn an_answer_without_evidence_or_after_the_deadline_is_refused_and_unsure_needs_none() {
        let t = testkit::TempDir::new("gate-death");
        let path = case_path(t.path(), "spira/sp-a", "t1");
        write_case(&path, &case(100)).unwrap();
        assert!(write_answer(&path, 50, Kind::Branch, "the test hangs", " ")
            .unwrap_err()
            .contains("evidence"));
        assert!(write_answer(&path, 50, Kind::Host, "wedged", "").is_err());
        assert!(
            write_answer(&path, 101, Kind::Host, "wedged", "sccache wedged")
                .unwrap_err()
                .contains("deadline")
        );
        assert!(read_answer(&path).is_none());
        write_answer(&path, 50, Kind::Unsure, "cannot tell", "").unwrap();
        assert_eq!(read_answer(&path).map(|a| a.kind), Some(Kind::Unsure));
    }

    #[test_id(t1y2mui)]
    #[test]
    fn a_sccache_answer_is_noted_on_a_change_or_when_the_last_is_old() {
        let t = testkit::TempDir::new("gate-death-sccache");
        let p = ledger_sccache(t.path());
        note_sccache(&p, 1000, false, "");
        note_sccache(&p, 1100, false, "");
        note_sccache(&p, 1200, true, "unit (12m flat)");
        note_sccache(&p, 1300, true, "unit (13m flat)");
        note_sccache(&p, 1700, true, "unit (17m flat)");
        let lines: Vec<String> = std::fs::read_to_string(&p)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert_eq!(
            lines,
            vec![
                "1000\thealthy\t",
                "1200\twedged\tunit (12m flat)",
                "1700\twedged\tunit (17m flat)"
            ]
        );
    }

    #[test_id(th2z95k)]
    #[test]
    fn a_ledger_keeps_only_its_newest_lines() {
        let t = testkit::TempDir::new("gate-death-ledger");
        let p = ledger_gate_runs(t.path());
        for i in 0..(LEDGER_KEEP + 5) {
            append_ledger(&p, &format!("{i}")).unwrap();
        }
        let text = std::fs::read_to_string(&p).unwrap();
        assert_eq!(text.lines().count(), LEDGER_KEEP);
        assert_eq!(text.lines().next(), Some("5"));
    }
}
