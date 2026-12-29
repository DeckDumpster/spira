//! One review of a submitted tip, kept as a file under the run directory: the join in certification
//! reads it, the session and the join write it, and the item's spira-lc note and the OTLP record are
//! made when it ends.

use super::pack::Reviewed;
use super::verdict::Verdict;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    Running,
    Ended,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EndedBy {
    Session,
    Cut,
    Pass,
    /// The session was gone or failed; not an ask, so the review begins again.
    Died,
}

/// How long past its step's cutoff a running record may be before it is taken for dead.
pub const GRACE_SECS: u64 = 60;
/// Review sessions one tip may have, the first included, before its death returns the item.
pub const MAX_SESSIONS: u32 = 3;

/// The longest a live review process runs: a preparation, two asks, and the grace.
pub fn process_bound_secs(cutoff_secs: u64) -> u64 {
    3 * cutoff_secs + 2 * GRACE_SECS
}

fn first_session() -> u32 {
    1
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Back {
    pub file: String,
    pub line: u32,
    pub test_id: String,
    pub question: u8,
    pub evidence: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub bead: String,
    pub tip: String,
    pub started: u64,
    pub cutoff_secs: u64,
    #[serde(default = "first_session")]
    pub sessions: u32,
    /// When each ask of this session started; empty while it is being prepared.
    #[serde(default)]
    pub asks: Vec<u64>,
    /// How long each session so far was in preparation.
    #[serde(default)]
    pub preparations: Vec<u64>,
    pub tests: Vec<Reviewed>,
    pub state: State,
    /// `clean`, `send-back` or `none`; empty while running.
    pub verdict: String,
    pub send_backs: Vec<Back>,
    pub notes: Vec<String>,
    pub ended_by: Option<EndedBy>,
    pub duration_secs: u64,
    /// The gate passed this tip while its send-backs stood: the PASS a refutation at this tip rests on.
    #[serde(default)]
    pub gate_passed: bool,
    /// What the gate judge ruled on the builder's refutation of these send-backs, when one was put.
    #[serde(default)]
    pub refutation_ruling: String,
}

impl Record {
    pub fn running(
        bead: &str,
        tip: &str,
        started: u64,
        cutoff_secs: u64,
        tests: Vec<Reviewed>,
    ) -> Record {
        Record {
            bead: bead.into(),
            tip: tip.into(),
            started,
            cutoff_secs,
            sessions: 1,
            asks: Vec::new(),
            preparations: Vec::new(),
            tests,
            state: State::Running,
            verdict: String::new(),
            send_backs: Vec::new(),
            notes: Vec::new(),
            ended_by: None,
            duration_secs: 0,
            gate_passed: false,
            refutation_ruling: String::new(),
        }
    }

    pub fn preparing(&self) -> bool {
        self.asks.is_empty()
    }

    /// Notes that an ask starts at `now`; the first one ends the preparation.
    pub fn begin_ask(&mut self, now: u64) {
        if self.preparing() {
            self.preparations.push(now.saturating_sub(self.started));
        }
        self.asks.push(now);
    }

    /// The cutoff of the step it is in: the preparation, or the latest ask.
    pub fn deadline(&self) -> u64 {
        self.asks.last().copied().unwrap_or(self.started) + self.cutoff_secs
    }

    /// When a reader stops waiting for it: an ask at its cutoff, a preparation only once it is dead.
    pub fn wait_until(&self) -> u64 {
        if self.preparing() {
            self.deadline() + GRACE_SECS + 1
        } else {
            self.deadline()
        }
    }

    /// Running past its deadline and the grace: whatever ran it is gone.
    pub fn is_stale(&self, now: u64) -> bool {
        self.state == State::Running && now > self.deadline() + GRACE_SECS
    }

    pub fn died(&self) -> bool {
        self.state == State::Ended && self.ended_by == Some(EndedBy::Died)
    }

    /// Died with sessions left: it is begun again, and returns nothing.
    pub fn begins_again(&self) -> bool {
        self.died() && self.sessions < MAX_SESSIONS
    }

    /// The review that follows this one, or None when the tip has had its sessions.
    pub fn next_session(&self, now: u64) -> Option<Record> {
        self.begins_again().then(|| {
            let mut r = Record::running(
                &self.bead,
                &self.tip,
                now,
                self.cutoff_secs,
                self.tests.clone(),
            );
            r.sessions = self.sessions + 1;
            r.preparations = self.preparations.clone();
            r
        })
    }

    /// Ends the review with `verdict`; `test_of` names the test holding a file and line.
    pub fn end(
        &mut self,
        verdict: &Verdict,
        by: EndedBy,
        now: u64,
        test_of: &dyn Fn(&str, usize) -> Option<String>,
    ) {
        self.state = State::Ended;
        self.ended_by = Some(by);
        self.duration_secs = self.asks.first().map_or(0, |a| now.saturating_sub(*a));
        if self.preparing() {
            self.preparations.push(now.saturating_sub(self.started));
        }
        match verdict {
            Verdict::Clean { notes } => {
                self.verdict = "clean".into();
                self.notes = notes.clone();
            }
            Verdict::SendBack { items, notes } => {
                self.verdict = "send-back".into();
                self.notes = notes.clone();
                self.send_backs = items
                    .iter()
                    .map(|i| Back {
                        file: i.file.clone(),
                        line: i.line,
                        test_id: test_of(&i.file, i.line as usize).unwrap_or_else(|| "-".into()),
                        question: i.question,
                        evidence: i.evidence.clone(),
                    })
                    .collect();
            }
            Verdict::None(why) => {
                self.verdict = "none".into();
                self.notes = vec![format!("no verdict: {why}")];
            }
        }
        if self.preparing() && self.died() && !self.begins_again() {
            let took: Vec<String> = self.preparations.iter().map(|s| format!("{s}s")).collect();
            self.notes.push(format!(
                "preparing was slow; each preparation took: {}",
                took.join(", ")
            ));
        }
    }

    /// Each send-back as the ledger keeps it.
    pub fn sent_back(&self) -> Vec<spira_config::test_review_ledger::SentBack> {
        self.send_backs
            .iter()
            .map(|b| spira_config::test_review_ledger::SentBack {
                bead: self.bead.clone(),
                tip: self.tip.clone(),
                file: b.file.clone(),
                line: b.line,
                test_id: b.test_id.clone(),
                question: b.question,
            })
            .collect()
    }

    pub fn sends_back(&self) -> bool {
        self.state == State::Ended && !self.send_backs.is_empty()
    }

    /// The note the item carries for this review.
    pub fn note(&self) -> String {
        let mut s = format!(
            "Test review of {}: {} ({}s{})\n",
            self.tip,
            self.verdict,
            self.duration_secs,
            match self.ended_by {
                Some(EndedBy::Cut) => ", cut at its cutoff",
                Some(EndedBy::Pass) => ", ended by the gate's PASS",
                Some(EndedBy::Died) => ", died",
                _ => "",
            }
        );
        for t in &self.tests {
            s.push_str(&format!(
                "- {} {} ({})\n",
                if t.new { "new" } else { "changed" },
                t.id,
                t.file
            ));
        }
        s.push_str(&self.send_backs_text());
        for n in &self.notes {
            s.push_str(&format!("Noticed: {n}\n"));
        }
        s
    }

    /// One line per send-back: file, line, test id, question and the evidence.
    pub fn send_backs_text(&self) -> String {
        let lines: String = self
            .send_backs
            .iter()
            .map(|b| {
                format!(
                    "Send-back: {}:{} test {} question {} — {}\n",
                    b.file, b.line, b.test_id, b.question, b.evidence
                )
            })
            .collect();
        if self.refutation_ruling.is_empty() {
            lines
        } else {
            format!("{lines}Refutation: {}\n", self.refutation_ruling)
        }
    }
}

pub fn path(run: &Path, bead: &str, tip: &str) -> PathBuf {
    run.join("test-review")
        .join(format!("{bead}-{}.state.json", &tip[..tip.len().min(12)]))
}

pub fn read(run: &Path, bead: &str, tip: &str) -> Option<Record> {
    let text = std::fs::read_to_string(path(run, bead, tip)).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_tmp(run: &Path, rec: &Record) -> std::io::Result<PathBuf> {
    let dir = run.join("test-review");
    std::fs::create_dir_all(&dir)?;
    let tmp = dir.join(format!(
        ".{}-{}.{}.tmp",
        rec.bead,
        &rec.tip[..rec.tip.len().min(12)],
        std::process::id()
    ));
    std::fs::write(
        &tmp,
        serde_json::to_string(rec).map_err(std::io::Error::other)?,
    )?;
    Ok(tmp)
}

pub fn write(run: &Path, rec: &Record) -> std::io::Result<()> {
    let tmp = write_tmp(run, rec)?;
    std::fs::rename(tmp, path(run, &rec.bead, &rec.tip))
}

/// Keeps that the gate passed `tip` while the review's send-backs stood; false when the tip has no review.
pub fn mark_gate_passed(run: &Path, bead: &str, tip: &str) -> bool {
    let Some(mut rec) = read(run, bead, tip) else {
        return false;
    };
    rec.gate_passed = true;
    write(run, &rec).is_ok()
}

/// Keeps `rec` as the review of its tip unless the tip already has one; true when it was kept.
pub fn begin(run: &Path, rec: &Record) -> std::io::Result<bool> {
    let tmp = write_tmp(run, rec)?;
    let linked = std::fs::hard_link(&tmp, path(run, &rec.bead, &rec.tip));
    let _ = std::fs::remove_file(&tmp);
    match linked {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e),
    }
}

/// Puts `next` in the place of the died review `old`; false when another reader already did.
pub fn restart(run: &Path, old: &Record, next: &Record) -> std::io::Result<bool> {
    let claim = run.join("test-review").join(format!(
        "{}-{}.session{}",
        old.bead,
        &old.tip[..old.tip.len().min(12)],
        next.sessions
    ));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(claim)
    {
        Ok(_) => write(run, next).map(|()| true),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e),
    }
}

/// What a finished review leaves outside its file.
pub trait Effects {
    fn note(&self, bead: &str, text: &str) -> Result<(), String>;
    fn emit(&self, rec: &Record);
    /// Tells the Concierge that `rec`'s tip died of its last session.
    fn tell(&self, _rec: &Record) {}
}

/// How a review ends: its verdict, who ended it and when.
pub struct Ending<'a> {
    pub verdict: &'a Verdict,
    pub by: EndedBy,
    pub now: u64,
}

/// Ends the running review of `bead` at `tip`; false when it is not running (it ended already).
pub fn finish(
    run: &Path,
    fx: &dyn Effects,
    bead: &str,
    tip: &str,
    ending: &Ending,
    test_of: &dyn Fn(&str, usize) -> Option<String>,
) -> bool {
    let Some(mut rec) = read(run, bead, tip).filter(|r| r.state == State::Running) else {
        return false;
    };
    rec.end(ending.verdict, ending.by, ending.now, test_of);
    if write(run, &rec).is_err() {
        return false;
    }
    let _ = spira_config::test_review_ledger::note_send_backs(run, &rec.sent_back());
    let _ = fx.note(bead, &rec.note());
    fx.emit(&rec);
    if rec.died() && rec.sessions >= MAX_SESSIONS {
        fx.tell(&rec);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_review::verdict::SendBack;

    fn ended(verdict: &Verdict, by: EndedBy) -> Record {
        let tests = vec![
            Reviewed {
                id: "t-clean".into(),
                file: "a.rs".into(),
                new: true,
            },
            Reviewed {
                id: "t-back".into(),
                file: "a.rs".into(),
                new: false,
            },
        ];
        let mut rec = Record::running("sp-a", "abc", 0, 60, tests);
        rec.begin_ask(0);
        rec.end(verdict, by, 4, &|_, _| Some("t-back".into()));
        rec
    }

    /// The mender reads these lines back to decide whether a failing test passed the review.
    #[test_id(t4i83pr)]
    #[test]
    fn the_item_note_keeps_the_shape_the_mender_reads_its_reviews_by() {
        let clean = ended(&Verdict::Clean { notes: vec![] }, EndedBy::Session).note();
        assert_eq!(
            clean,
            "Test review of abc: clean (4s)\n- new t-clean (a.rs)\n- changed t-back (a.rs)\n"
        );
        let back = Verdict::SendBack {
            items: vec![SendBack {
                file: "a.rs".into(),
                line: 9,
                question: 2,
                evidence: "sleeps".into(),
            }],
            notes: vec![],
        };
        assert!(ended(&back, EndedBy::Session)
            .note()
            .contains("Send-back: a.rs:9 test t-back question 2 — sleeps\n"));
        let cut = ended(&Verdict::None("cut".into()), EndedBy::Cut).note();
        assert!(cut.starts_with("Test review of abc: none (4s, cut at its cutoff)\n"));
    }
}
