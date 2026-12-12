//! A builder's refutation of the test code reviewer's send-backs: the gate judge's ruling joined to the
//! review, the count of wrong send-backs, and the one ask to retire the reviewer when they cross the line.

use crate::model::GateOutcome;
use crate::pass::{Flow, Pass, Walk};
use gate::ports::{RefuteAsk, RefuteCall};
use gate::test_review::record::{Back, Record};
use spira_config::test_review_ledger::{self as ledger, Refutation, Wrong};
use std::path::Path;

pub const SUBJECT: &str = "Retire the test code reviewer?";
const TEST_MAX: usize = 20_000;

/// The ask to retire the reviewer, as `(default, body)`: each wrong send-back, what each answer does.
pub fn retire_ask(wrong: &[Wrong]) -> (String, String) {
    let mut body = format!(
        "## Question\nMore than one send-back in five of the test code reviewer's first {} was wrong ({} of them, below). Retire the test code reviewer?\n\n## Default\nretire\n\n## Class basis\nA design decision: the approved design \"Test review at submit\" retires the reviewer past this line, and its Decisions say retirement goes through you.\n\n## What was read\nThe design \"Test review at submit\" (Intent, Its measure, Open question 1) and your ruling that retirement decisions go through you. No statute or ruling lets this pass retire it.\n\n## What each answer does\n- retire: `test_review_armed` is set off at once and the reviewer's removal is filed as its own item, citing your answer.\n- keep: nothing changes, and this is not asked again for the same first {}.\n\n## The wrong send-backs\n",
        ledger::WINDOW,
        wrong.len(),
        ledger::WINDOW,
    );
    for w in wrong {
        body.push_str(&format!(
            "- {} {}:{} test {} question {}\n  refutation: {}\n  the judge's evidence: {}\n",
            w.bead, w.file, w.line, w.test_id, w.question, w.refutation, w.evidence
        ));
    }
    ("retire".into(), body)
}

/// The removal item's title and body: the reviewer's removal, citing his answer to the ask `subject`.
pub fn removal_item(subject: &str) -> (String, String) {
    (
        "Remove the test code reviewer".into(),
        format!(
            "## Outcome\nThe test code reviewer is removed: its session, its join in certification, its ledger and counters, and `test_review_armed` with them. The key is already off.\n\n## Context\nThe operator answered \"{subject}\" with retire, after more than one send-back in five of its first {} was wrong (the approved design \"Test review at submit\", Open question 1).\n\n## Build\nDelete the reviewer where it lives (`gate/src/test_review/`, its rune, its join in `landing-pass`) and retire its config keys with `spira-config retire`.\n\n## Acceptance\nNothing starts a review session, and the repository's checks pass.\n",
            ledger::WINDOW
        ),
    )
}

fn same_back(b: &Back, r: &Refutation) -> bool {
    b.test_id == r.test_id && b.question == r.question
}

fn clip(s: &str) -> String {
    if s.len() <= TEST_MAX {
        return s.to_string();
    }
    format!("{}…", &s[..s.floor_char_boundary(TEST_MAX)])
}

impl Pass<'_> {
    /// `rec` with the builder's refutation put to the gate judge: send-backs the judge agrees were
    /// wrong become notes; on `disagree` or no ruling they stand, with the ruling in the record.
    /// The refutation is spent once the review it answers has been judged.
    pub(crate) fn join_refutation(
        &self,
        repo: &Path,
        id: &str,
        tip: &str,
        outcome: GateOutcome,
        rec: Option<Record>,
    ) -> Option<Record> {
        let Some(r) = ledger::refutation(&self.s.run, id) else {
            return rec;
        };
        if !matches!(outcome, GateOutcome::Pass | GateOutcome::Fail) {
            return rec;
        }
        ledger::spend_refutation(&self.s.run, id);
        let mut rec = rec?;
        let (refuted, standing): (Vec<Back>, Vec<Back>) = std::mem::take(&mut rec.send_backs)
            .into_iter()
            .partition(|b| same_back(b, &r));
        if refuted.is_empty() {
            rec.send_backs = standing;
            return Some(rec);
        }
        let send_back = refuted
            .iter()
            .map(|b| {
                format!(
                    "{}:{} test {} question {} — {}",
                    b.file, b.line, b.test_id, b.question, b.evidence
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let source = self
            .git
            .read_at(repo, tip, &refuted[0].file)
            .ok()
            .flatten()
            .unwrap_or_default();
        let ruled = self.tools.judge_refutation(&RefuteAsk {
            bead: id,
            tip,
            repo,
            send_back: &send_back,
            refutation: &r.text,
            test: &clip(&source),
            deadline_secs: self.s.gate_judge_deadline_secs,
        });
        match ruled {
            Ok(j) if j.call == RefuteCall::Agree => {
                for b in &refuted {
                    self.wrong_send_back(id, &r, b, &j.evidence);
                }
                self.lib.note(
                    id,
                    &format!(
                        "The gate judge agreed the send-back of {} question {} was wrong; it is a note, not a return.\nRefutation: {}\nJudge: {}",
                        r.test_id, r.question, r.text, j.evidence
                    ),
                );
                rec.notes.extend(refuted.iter().map(|b| {
                    format!(
                        "send-back refuted and ruled wrong: {}:{} test {} question {}",
                        b.file, b.line, b.test_id, b.question
                    )
                }));
                rec.send_backs = standing;
            }
            Ok(j) => {
                rec.refutation_ruling = format!("the gate judge disagreed — {}", j.evidence);
                rec.send_backs = [refuted, standing].concat();
            }
            Err(why) => {
                self.log(&format!(
                    "CHECK6 {id}: no ruling on the refutation of {} question {}: {why}",
                    r.test_id, r.question
                ));
                rec.refutation_ruling = "no ruling".into();
                rec.send_backs = [refuted, standing].concat();
            }
        }
        self.tools.review_keep(&rec);
        Some(rec)
    }

    fn wrong_send_back(&self, id: &str, r: &Refutation, b: &Back, evidence: &str) {
        self.tools.wrong_send_back_counted();
        let wrong = Wrong {
            bead: id.into(),
            file: b.file.clone(),
            line: b.line,
            test_id: b.test_id.clone(),
            question: b.question,
            refutation: r.text.clone(),
            evidence: evidence.into(),
        };
        match ledger::note_wrong(&self.s.run, &wrong) {
            Ok(Some(all)) => self.ask_to_retire(&all),
            Ok(None) => {}
            Err(e) => self.log(&format!(
                "CHECK6 {id}: the wrong send-back is not kept: {e}"
            )),
        }
    }

    fn ask_to_retire(&self, wrong: &[Wrong]) {
        let (default, body) = retire_ask(wrong);
        match self.lib.ask_retire_reviewer("", SUBJECT, &default, &body) {
            Ok(()) => {
                if let Err(e) = ledger::asked(&self.s.run, SUBJECT) {
                    self.log(&format!(
                        "CHECK6: the ask to retire the reviewer is raised but not kept: {e}"
                    ));
                }
            }
            Err(e) => self.log(&format!(
                "CHECK6: the ask to retire the reviewer was not raised: {e}"
            )),
        }
    }

    /// His answer to the ask, once he gives it: retire sets `test_review_armed` off and files the removal; keep changes nothing.
    pub(crate) fn deliver_retirement_answer(&self) {
        let st = ledger::standing(&self.s.run);
        let (Some(subject), None) = (st.asked, st.answered) else {
            return;
        };
        let Some(retire) = self.lc.answer_to(&subject) else {
            return;
        };
        if retire {
            if let Err(e) = self.lib.disarm_reviewer() {
                self.log(&format!("CHECK6: retiring the reviewer did not set its key off, asking again next pass: {e}"));
                return;
            }
            match self.lib.file_reviewer_removal(&subject) {
                Ok(id) => self.log(&format!(
                    "CHECK6: the test code reviewer is retired by his answer; its removal is {id}"
                )),
                Err(e) => self.log(&format!(
                    "CHECK6: the reviewer's removal was not filed: {e}"
                )),
            }
        }
        if let Err(e) = ledger::answered(&self.s.run, retire) {
            self.log(&format!("CHECK6: his answer is not kept: {e}"));
        }
    }

    /// A tip the item was returned at after a gate PASS, resubmitted with a refutation: the recorded
    /// PASS stands, the gate does not run it again and no second review starts.
    pub(crate) fn certify_refuted_at_tip(
        &self,
        w: &Walk,
        br: &str,
        id: &str,
        tip: &str,
    ) -> Option<Flow> {
        if !self.s.test_review_armed {
            return None;
        }
        let r = ledger::refutation(&self.s.run, id).filter(|r| r.tip == tip)?;
        let rec = self
            .tools
            .review_look(id, tip)
            .filter(|rec| rec.sends_back() && rec.gate_passed)?;
        drop(r);
        let rec = self.join_refutation(&w.repo.path, id, tip, GateOutcome::Pass, Some(rec))?;
        if rec.sends_back() {
            return Some(self.reopen_review(br, id, &rec));
        }
        Some(self.certify_on_pass(w, br, id, tip))
    }
}
