//! What the test code reviewer's measure keeps under `<run>/test-review/`: the refutation a builder
//! put to a send-back, and the ledger of the reviewer's send-backs and the wrong ones among them.
//! The ledger is append-only so the gate (which records send-backs) and the landing pass (which
//! records wrong ones) never write over each other.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// The reviewer is judged over its first this many send-backs.
pub const WINDOW: usize = 50;
/// More wrong send-backs than this in the window cross the line (more than one in five).
pub const WRONG_LINE: usize = WINDOW / 5;

/// A builder's refutation of one send-back, named by the test and the question it was sent back on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refutation {
    pub bead: String,
    pub test_id: String,
    pub question: u8,
    pub text: String,
    pub tip: String,
    pub at: u64,
}

/// One send-back as the reviewer made it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentBack {
    pub bead: String,
    pub tip: String,
    pub file: String,
    pub line: u32,
    pub test_id: String,
    pub question: u8,
}

/// A send-back the gate judge agreed was wrong, with what the ask to retire the reviewer carries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wrong {
    pub bead: String,
    pub file: String,
    pub line: u32,
    pub test_id: String,
    pub question: u8,
    pub refutation: String,
    pub evidence: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Event {
    SendBack(SentBack),
    Wrong(Wrong),
    Asked { subject: String },
    Answered { retire: bool },
}

/// What the ledger says once folded.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Standing {
    pub send_backs: usize,
    /// The wrong send-backs among the first [`WINDOW`], in the order they were found wrong.
    pub wrong_in_window: Vec<Wrong>,
    pub asked: Option<String>,
    pub answered: Option<bool>,
}

fn dir(run: &Path) -> PathBuf {
    run.join("test-review")
}

pub fn refutation_path(run: &Path, bead: &str) -> PathBuf {
    dir(run).join(format!("{bead}.refutation.json"))
}

fn ledger_path(run: &Path) -> PathBuf {
    dir(run).join("ledger.jsonl")
}

pub fn put_refutation(run: &Path, r: &Refutation) -> Result<(), String> {
    let path = refutation_path(run, &r.bead);
    fs::create_dir_all(dir(run)).map_err(|e| format!("{}: {e}", dir(run).display()))?;
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&tmp, serde_json::to_string(r).map_err(|e| e.to_string())?)
        .and_then(|()| fs::rename(&tmp, &path))
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// The refutation `bead` carries now, if any.
pub fn refutation(run: &Path, bead: &str) -> Option<Refutation> {
    serde_json::from_str(&fs::read_to_string(refutation_path(run, bead)).ok()?).ok()
}

/// Drops the refutation once a ruling (or its absence) has been applied to it.
pub fn spend_refutation(run: &Path, bead: &str) {
    let _ = fs::remove_file(refutation_path(run, bead));
}

fn append(run: &Path, event: &Event) -> Result<(), String> {
    fs::create_dir_all(dir(run)).map_err(|e| format!("{}: {e}", dir(run).display()))?;
    let mut line = serde_json::to_string(event).map_err(|e| e.to_string())?;
    line.push('\n');
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(ledger_path(run))
        .and_then(|mut f| f.write_all(line.as_bytes()))
        .map_err(|e| format!("{}: {e}", ledger_path(run).display()))
}

fn events(run: &Path) -> Vec<Event> {
    fs::read_to_string(ledger_path(run))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

pub fn note_send_backs(run: &Path, items: &[SentBack]) -> Result<(), String> {
    items
        .iter()
        .try_for_each(|b| append(run, &Event::SendBack(b.clone())))
}

pub fn standing(run: &Path) -> Standing {
    fold(&events(run))
}

/// A wrong send-back counts toward the line when it is the earliest send-back on its test and
/// question of that item not already found wrong, and that send-back is among the first [`WINDOW`].
fn fold(events: &[Event]) -> Standing {
    let mut st = Standing::default();
    let mut sent: Vec<(&SentBack, bool)> = Vec::new();
    for e in events {
        match e {
            Event::SendBack(b) => sent.push((b, false)),
            Event::Wrong(w) => {
                let hit = sent.iter().position(|(b, wrong)| {
                    !wrong && b.bead == w.bead && b.test_id == w.test_id && b.question == w.question
                });
                if let Some(i) = hit {
                    sent[i].1 = true;
                    if i < WINDOW {
                        st.wrong_in_window.push(w.clone());
                    }
                }
            }
            Event::Asked { subject } => st.asked = Some(subject.clone()),
            Event::Answered { retire } => st.answered = Some(*retire),
        }
    }
    st.send_backs = sent.len();
    st
}

/// Records one send-back found wrong. `Some` carries every wrong send-back of the window when this
/// one crossed the line and no ask has been raised for it; the ask itself is [`asked`].
pub fn note_wrong(run: &Path, w: &Wrong) -> Result<Option<Vec<Wrong>>, String> {
    append(run, &Event::Wrong(w.clone()))?;
    let st = standing(run);
    Ok((st.asked.is_none() && st.wrong_in_window.len() > WRONG_LINE).then_some(st.wrong_in_window))
}

/// Keeps that the ask about retiring the reviewer was raised under `subject`.
pub fn asked(run: &Path, subject: &str) -> Result<(), String> {
    append(
        run,
        &Event::Asked {
            subject: subject.into(),
        },
    )
}

/// Keeps his answer; the first one stands.
pub fn answered(run: &Path, retire: bool) -> Result<(), String> {
    if standing(run).answered.is_some() {
        return Ok(());
    }
    append(run, &Event::Answered { retire })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn back(bead: &str, n: u32) -> SentBack {
        SentBack {
            bead: bead.into(),
            tip: "t1".into(),
            file: "k/tests/it.rs".into(),
            line: n,
            test_id: format!("t{n}"),
            question: 3,
        }
    }

    fn wrong(bead: &str, n: u32) -> Wrong {
        Wrong {
            bead: bead.into(),
            file: "k/tests/it.rs".into(),
            line: n,
            test_id: format!("t{n}"),
            question: 3,
            refutation: "it is a port".into(),
            evidence: "the judge agrees".into(),
        }
    }

    #[test_id(t2cw18m)]
    #[test]
    fn the_eleventh_wrong_send_back_among_the_first_fifty_crosses_the_line_once() {
        let run = testkit::TempDir::new("test-review-ledger");
        let all: Vec<SentBack> = (1..=50).map(|n| back("sp-a", n)).collect();
        note_send_backs(run.path(), &all).unwrap();
        for n in 1..=10 {
            assert_eq!(note_wrong(run.path(), &wrong("sp-a", n)).unwrap(), None);
        }
        let crossed = note_wrong(run.path(), &wrong("sp-a", 11)).unwrap().unwrap();
        assert_eq!(crossed.len(), 11);
        asked(run.path(), "retire the test code reviewer").unwrap();
        assert_eq!(note_wrong(run.path(), &wrong("sp-a", 12)).unwrap(), None);
    }

    #[test_id(t562ntu)]
    #[test]
    fn a_wrong_send_back_past_the_fiftieth_does_not_count_toward_the_line() {
        let run = testkit::TempDir::new("test-review-ledger-window");
        let all: Vec<SentBack> = (1..=60).map(|n| back("sp-a", n)).collect();
        note_send_backs(run.path(), &all).unwrap();
        for n in 41..=60 {
            assert_eq!(note_wrong(run.path(), &wrong("sp-a", n)).unwrap(), None);
        }
        assert_eq!(standing(run.path()).wrong_in_window.len(), 10);
    }

    #[test_id(tlyora2)]
    #[test]
    fn a_finding_wrong_with_no_send_back_on_that_test_and_question_counts_for_nothing() {
        let run = testkit::TempDir::new("test-review-ledger-unmatched");
        note_send_backs(run.path(), &[back("sp-a", 1)]).unwrap();
        note_wrong(run.path(), &wrong("sp-b", 1)).unwrap();
        assert!(standing(run.path()).wrong_in_window.is_empty());
        assert_eq!(standing(run.path()).send_backs, 1);
    }

    #[test_id(tcwegfb)]
    #[test]
    fn his_first_answer_stands_and_a_refutation_is_kept_until_spent() {
        let run = testkit::TempDir::new("test-review-ledger-answer");
        answered(run.path(), false).unwrap();
        answered(run.path(), true).unwrap();
        assert_eq!(standing(run.path()).answered, Some(false));
        let r = Refutation {
            bead: "sp-a".into(),
            test_id: "t1".into(),
            question: 3,
            text: "x".into(),
            tip: "t".into(),
            at: 1,
        };
        put_refutation(run.path(), &r).unwrap();
        assert_eq!(refutation(run.path(), "sp-a"), Some(r));
        spend_refutation(run.path(), "sp-a");
        assert_eq!(refutation(run.path(), "sp-a"), None);
    }
}
