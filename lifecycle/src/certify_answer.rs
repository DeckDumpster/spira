//! The typed answer `spira-lc certify` prints on stdout, beside its exit code, and what its
//! reader may take from the two together.

use serde::{Deserialize, Serialize};

/// What the store did with the verdict offered to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CertifyResult {
    /// The row took the verdict (exit 0).
    Applied,
    /// The row already held this verdict at this tip; nothing was written (exit 0).
    Already,
    /// The store answered and the row does not take it (exit 3, or exit 2 for a missing row or an unknown outcome).
    Refused,
    /// The store could not be read or written (exit 2).
    Unavailable,
}

/// Why a refusal or an unavailable answer was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CertifyCause {
    /// The row holds another tip.
    Stale,
    /// The row is in a state that takes no such verdict.
    NotSubmitted,
    /// The machine refused the event.
    Rejected,
    NoRow,
    /// The red was withdrawn at this tip and this run is no newer.
    Withdrawn,
    UnknownOutcome,
    /// The row could not be read.
    RowUnreadable,
    /// The row was read, its tip could not be.
    TipUnreadable,
    /// The write was answered with a store failure.
    WriteFailed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CertifyAnswer {
    pub result: CertifyResult,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<CertifyCause>,
    /// The tip the row holds, whenever it holds another than the one offered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<String>,
    /// The store's first error line, for a refusal or a cannot-tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

pub const EXIT_APPLIED: i32 = 0;
/// `spira-lc show`'s exit for a row that does not exist.
pub const EXIT_NO_ROW: i32 = 1;
pub const EXIT_CANNOT_TELL: i32 = 2;
pub const EXIT_REFUSED: i32 = 3;

impl CertifyAnswer {
    pub fn new(result: CertifyResult) -> Self {
        CertifyAnswer {
            result,
            cause: None,
            held: None,
            evidence: None,
        }
    }
    pub fn because(mut self, cause: CertifyCause, evidence: &str) -> Self {
        self.cause = Some(cause);
        self.evidence = Some(first_line(evidence));
        self
    }
    pub fn holding(mut self, held: &str) -> Self {
        self.held = Some(held.to_string());
        self
    }
    pub fn to_line(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// The answer an exit code and a stdout carry together; `None` when they do not agree or
    /// stdout is not this answer, which the reader treats as no answer received.
    pub fn read(code: i32, stdout: &str) -> Option<CertifyAnswer> {
        let a: CertifyAnswer = serde_json::from_str(stdout.trim()).ok()?;
        let agrees = matches!(
            (code, a.result),
            (
                EXIT_APPLIED,
                CertifyResult::Applied | CertifyResult::Already
            ) | (EXIT_REFUSED, CertifyResult::Refused)
                | (
                    EXIT_CANNOT_TELL,
                    CertifyResult::Refused | CertifyResult::Unavailable
                )
        );
        agrees.then_some(a)
    }
}

fn first_line(s: &str) -> String {
    s.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t44y7p5)]
    #[test]
    fn an_answer_is_read_only_where_its_exit_code_agrees() {
        let a = CertifyAnswer::new(CertifyResult::Refused)
            .because(CertifyCause::Stale, "held x\nmore")
            .holding("x");
        assert_eq!(a.evidence.as_deref(), Some("held x"));
        assert_eq!(CertifyAnswer::read(3, &a.to_line()), Some(a.clone()));
        assert_eq!(CertifyAnswer::read(0, &a.to_line()), None);
        assert_eq!(CertifyAnswer::read(3, ""), None);
        assert_eq!(CertifyAnswer::read(3, "{\"result\":"), None);
        let u = CertifyAnswer::new(CertifyResult::Unavailable);
        assert_eq!(CertifyAnswer::read(3, &u.to_line()), None);
        assert_eq!(CertifyAnswer::read(2, &u.to_line()), Some(u));
    }
}
