//! Whether a gate's verdict was recorded in the lifecycle, apart from the verdict itself.
//! The outcome is read from `spira-lc certify`'s exit code and typed answer, never from its
//! words; a call that returned no typed answer is settled by reading the bead's row once.

use lifecycle::certify_answer::{CertifyAnswer, CertifyCause, CertifyResult};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    Applied,
    AlreadyApplied,
    Refused,
    Unavailable,
    NotAttempted,
}

impl Outcome {
    pub fn word(self) -> &'static str {
        match self {
            Outcome::Applied => "applied",
            Outcome::AlreadyApplied => "already-applied",
            Outcome::Refused => "refused",
            Outcome::Unavailable => "unavailable",
            Outcome::NotAttempted => "not-attempted",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recording {
    pub outcome: Outcome,
    pub tip: String,
    /// The tip the row holds, when it holds another.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<String>,
    /// The store's own first error line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    /// Why nothing was attempted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<CertifyCause>,
}

impl Recording {
    fn of(outcome: Outcome, tip: &str) -> Recording {
        Recording {
            outcome,
            tip: tip.to_string(),
            held: None,
            evidence: None,
            why: None,
            cause: None,
        }
    }
    pub fn not_attempted(tip: &str, why: &str) -> Recording {
        Recording {
            why: Some(why.to_string()),
            ..Recording::of(Outcome::NotAttempted, tip)
        }
    }
    pub fn unavailable(tip: &str, evidence: &str) -> Recording {
        Recording {
            evidence: Some(evidence.to_string()),
            ..Recording::of(Outcome::Unavailable, tip)
        }
    }
    fn refused(tip: &str, cause: CertifyCause, held: Option<&str>, evidence: &str) -> Recording {
        Recording {
            held: held.map(str::to_string),
            evidence: Some(evidence.to_string()),
            cause: Some(cause),
            ..Recording::of(Outcome::Refused, tip)
        }
    }
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
    pub fn from_json(v: &serde_json::Value) -> Option<Recording> {
        serde_json::from_value(v.clone()).ok()
    }
    /// The `gate.log` words after the tip: outcome and whatever it carries.
    pub fn log_fields(&self) -> String {
        let mut s = format!("recording={}", self.outcome.word());
        if let Some(h) = &self.held {
            s.push_str(&format!(" held={h}"));
        }
        if let Some(w) = &self.why {
            s.push_str(&format!(" why=({w})"));
        }
        if let Some(e) = &self.evidence {
            s.push_str(&format!(" evidence=({})", e.replace('\n', " ")));
        }
        s
    }
}

/// The recording of a run that has no bead or no usable tip, which writes nothing to the lifecycle.
pub fn not_attempted(bead: &str, tip: &str) -> Option<Recording> {
    if bead.is_empty() {
        Some(Recording::not_attempted(tip, "no bead"))
    } else if tip.is_empty() || tip == "-" {
        Some(Recording::not_attempted(tip, "no tip"))
    } else {
        None
    }
}

/// What a call to `spira-lc` came to: the exit code and stdout of a process that ran to an
/// exit, or why it did not (spawn failure, signal, deadline).
pub type Called = Result<(i32, String), String>;

/// A `spira-lc` call's answer: the exit code and stdout of a process that exited by itself, or
/// why there is none. A deadline (`timeout`'s 124), a signal and a spawn failure are lost calls.
pub fn called(out: std::io::Result<std::process::Output>) -> Called {
    use std::os::unix::process::ExitStatusExt;
    let o = out.map_err(|e| format!("spira-lc did not run: {e}"))?;
    match o.status.code() {
        None => Err(format!(
            "spira-lc was killed by signal {}",
            o.status.signal().unwrap_or(0)
        )),
        Some(spira_config::bounded::EXIT_DEADLINE) => {
            Err("spira-lc was cut at its deadline".to_string())
        }
        Some(c) if c > 124 => Err(format!("spira-lc did not run to an answer (exit {c})")),
        Some(c) => Ok((c, String::from_utf8_lossy(&o.stdout).to_string())),
    }
}

/// What the gate offers the lifecycle.
pub struct Offer<'a> {
    pub bead: &'a str,
    pub tip: &'a str,
    pub outcome: &'a str,
}

/// The bead's row as `spira-lc show` answers it.
#[derive(Debug, PartialEq, Eq)]
pub enum Row {
    At { state: String, tip: String },
    Absent,
    Unreadable(String),
}

pub fn decode_row(called: Called) -> Row {
    let (code, out) = match called {
        Ok(r) => r,
        Err(why) => return Row::Unreadable(why),
    };
    match code {
        0 => {
            let v: serde_json::Value = match serde_json::from_str(out.trim()) {
                Ok(v) => v,
                Err(e) => return Row::Unreadable(format!("spira-lc show: not JSON: {e}")),
            };
            let field = |k: &str| v["bead"][k].as_str().unwrap_or_default().to_string();
            let (state, tip) = (field("state"), field("tip"));
            if state.is_empty() {
                return Row::Unreadable("spira-lc show: the row has no state".into());
            }
            Row::At { state, tip }
        }
        lifecycle::certify_answer::EXIT_NO_ROW => Row::Absent,
        n => Row::Unreadable(format!("spira-lc show exited {n}")),
    }
}

enum Reply {
    Typed(CertifyAnswer),
    Lost(String),
}

fn decode(called: Called) -> Reply {
    match called {
        Err(why) => Reply::Lost(why),
        Ok((code, out)) => match CertifyAnswer::read(code, &out) {
            Some(a) => Reply::Typed(a),
            None => Reply::Lost(format!(
                "spira-lc certify exited {code} with no typed answer ({} bytes)",
                out.len()
            )),
        },
    }
}

fn from_answer(a: CertifyAnswer, tip: &str) -> Recording {
    let evidence = a.evidence.clone().unwrap_or_default();
    match a.result {
        CertifyResult::Applied => Recording::of(Outcome::Applied, tip),
        CertifyResult::Already => Recording::of(Outcome::AlreadyApplied, tip),
        CertifyResult::Refused => Recording::refused(
            tip,
            a.cause.unwrap_or(CertifyCause::Rejected),
            a.held.as_deref(),
            &evidence,
        ),
        CertifyResult::Unavailable => Recording {
            cause: a.cause,
            ..Recording::unavailable(tip, &evidence)
        },
    }
}

fn holds_verdict(outcome: &str, state: &str) -> bool {
    matches!((outcome, state), ("pass", "CERTIFIED") | ("red", "REWORK"))
}

/// Offers the verdict through `certify` and says what the lifecycle came to hold. A typed
/// answer is final: no write follows one. A call with no typed answer reads the row through
/// `row` first, and writes once more only when the row is at the tested tip in a state that takes the verdict.
pub fn record(offer: &Offer, certify: &dyn Fn() -> Called, row: &dyn Fn() -> Called) -> Recording {
    let tip = offer.tip;
    let lost = match decode(certify()) {
        Reply::Typed(a) => return from_answer(a, tip),
        Reply::Lost(why) => why,
    };
    let (state, held) = match decode_row(row()) {
        Row::Unreadable(why) => {
            return Recording::unavailable(
                tip,
                &format!("{lost}; the row could not be read: {why}"),
            )
        }
        Row::Absent => {
            return Recording::refused(tip, CertifyCause::NoRow, None, "no lifecycle row yet")
        }
        Row::At { state, tip: held } => (state, held),
    };
    if held != tip {
        return Recording::refused(
            tip,
            CertifyCause::Stale,
            Some(&held),
            &format!("the row holds {held}, gated {tip}"),
        );
    }
    if holds_verdict(offer.outcome, &state) {
        return Recording::of(Outcome::AlreadyApplied, tip);
    }
    let writable = state == "SUBMITTED" || (state == "IN_DELIVERY" && offer.outcome == "red");
    if !writable {
        return Recording::refused(
            tip,
            CertifyCause::NotSubmitted,
            None,
            &format!(
                "the row is {state} at the tested tip and does not hold this {}",
                offer.outcome
            ),
        );
    }
    match decode(certify()) {
        Reply::Typed(a) => from_answer(a, tip),
        Reply::Lost(again) => Recording::unavailable(tip, &format!("{lost}; again: {again}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lifecycle::certify_answer::CertifyAnswer;
    use std::cell::RefCell;
    use std::os::unix::process::ExitStatusExt;
    use std::process::{ExitStatus, Output};

    fn out(raw: i32, stdout: &str) -> std::io::Result<Output> {
        Ok(Output {
            status: ExitStatus::from_raw(raw),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        })
    }

    #[test_id(twgmzow)]
    #[test]
    fn a_call_with_no_exit_by_itself_is_lost_and_one_that_exited_is_its_code_and_stdout() {
        assert_eq!(called(out(0, "x")), Ok((0, "x".into())));
        assert_eq!(called(out(3 << 8, "y")), Ok((3, "y".into())));
        assert!(called(out(9, "")).unwrap_err().contains("signal 9"));
        assert!(called(out(124 << 8, "")).unwrap_err().contains("deadline"));
        assert!(called(out(127 << 8, "")).is_err());
        assert!(called(Err(std::io::Error::other("no such program"))).is_err());
    }

    fn run(outcome: &str, certifies: Vec<Called>, rows: Vec<Called>) -> (Recording, usize, usize) {
        let (c, r) = (RefCell::new(certifies), RefCell::new(rows));
        let (nc, nr) = (RefCell::new(0), RefCell::new(0));
        let rec = record(
            &Offer {
                bead: "sp-a",
                tip: "t1",
                outcome,
            },
            &|| {
                *nc.borrow_mut() += 1;
                c.borrow_mut().remove(0)
            },
            &|| {
                *nr.borrow_mut() += 1;
                r.borrow_mut().remove(0)
            },
        );
        let counts = (*nc.borrow(), *nr.borrow());
        (rec, counts.0, counts.1)
    }

    fn typed(code: i32, a: CertifyAnswer) -> Called {
        Ok((code, a.to_line()))
    }

    fn row(state: &str, tip: &str) -> Called {
        Ok((
            0,
            serde_json::json!({"bead": {"state": state, "tip": tip}}).to_string(),
        ))
    }

    #[test_id(tsf2s5k)]
    #[test]
    fn an_empty_or_malformed_or_disagreeing_answer_is_no_answer_and_never_applied() {
        for bad in [
            Ok((0, String::new())),
            Ok((0, "{\"result\":".into())),
            Ok((0, CertifyAnswer::new(CertifyResult::Refused).to_line())),
            Ok((2, "applied".into())),
        ] {
            let (rec, calls, reads) = run(
                "pass",
                vec![bad, Err("down".into())],
                vec![row("SUBMITTED", "t1")],
            );
            assert_eq!(rec.outcome, Outcome::Unavailable, "{rec:?}");
            assert_eq!((calls, reads), (2, 1));
        }
    }

    #[test_id(t88owz1)]
    #[test]
    fn an_exit_two_answer_is_final_and_a_failed_write_is_unavailable_with_the_stores_line() {
        let a = CertifyAnswer::new(CertifyResult::Unavailable)
            .because(CertifyCause::WriteFailed, "store down");
        let (rec, calls, reads) = run("pass", vec![typed(2, a)], vec![]);
        assert_eq!(
            (rec.outcome, rec.evidence.as_deref(), calls, reads),
            (Outcome::Unavailable, Some("store down"), 1, 0)
        );
        let a = CertifyAnswer::new(CertifyResult::Refused)
            .because(CertifyCause::UnknownOutcome, "unknown outcome x");
        let (rec, calls, _) = run("pass", vec![typed(2, a)], vec![]);
        assert_eq!(
            (rec.outcome, rec.cause, calls),
            (Outcome::Refused, Some(CertifyCause::UnknownOutcome), 1)
        );
    }

    #[test_id(t3b17se)]
    #[test]
    fn a_lost_red_the_row_already_holds_is_already_applied_and_a_state_taking_no_verdict_is_not_written(
    ) {
        let (rec, calls, _) = run("red", vec![Err("cut".into())], vec![row("REWORK", "t1")]);
        assert_eq!((rec.outcome, calls), (Outcome::AlreadyApplied, 1));
        let (rec, calls, _) = run("pass", vec![Err("cut".into())], vec![row("WORKING", "t1")]);
        assert_eq!(
            (rec.outcome, rec.cause, calls),
            (Outcome::Refused, Some(CertifyCause::NotSubmitted), 1)
        );
        let applied = typed(0, CertifyAnswer::new(CertifyResult::Applied));
        let (rec, calls, _) = run(
            "red",
            vec![Err("cut".into()), applied],
            vec![row("IN_DELIVERY", "t1")],
        );
        assert_eq!((rec.outcome, calls), (Outcome::Applied, 2));
    }

    #[test_id(t4w6scc)]
    #[test]
    fn a_second_lost_reply_is_unavailable_and_no_third_call_is_made() {
        let (rec, calls, reads) = run(
            "pass",
            vec![Err("cut".into()), Err("cut again".into())],
            vec![row("SUBMITTED", "t1")],
        );
        assert_eq!((rec.outcome, calls, reads), (Outcome::Unavailable, 2, 1));
    }

    #[test_id(tg9on6l)]
    #[test]
    fn a_run_with_no_bead_or_an_empty_or_dash_tip_attempts_nothing() {
        assert_eq!(
            not_attempted("", "t").unwrap().why.as_deref(),
            Some("no bead")
        );
        for tip in ["", "-"] {
            assert_eq!(
                not_attempted("sp-a", tip).unwrap().why.as_deref(),
                Some("no tip")
            );
        }
        assert_eq!(not_attempted("sp-a", "t"), None);
    }
}
