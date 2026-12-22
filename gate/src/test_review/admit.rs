//! Whether an item whose tip changes a test may enter a round: only once that tip's review is clean.

use super::git::Git;
use super::pack;
use super::record::{self, Effects, EndedBy, Record, State};
use super::verdict::Verdict;
use std::path::Path;

pub const NO_VERDICT: &str = "the test review gave no verdict";

#[derive(Debug, PartialEq, Eq)]
pub enum Admission {
    Admit,
    Wait(String),
    /// No review has begun for a changed test: the caller starts it, and the item waits.
    Begin,
    Return(String),
}

pub struct Ask<'a> {
    pub run: &'a Path,
    pub git: &'a Git,
    pub landing: &'a str,
    pub bead: &'a str,
    pub tip: &'a str,
    pub armed: bool,
    /// The builder's refutation of this tip's send-backs awaits the gate judge's ruling.
    pub refuting: bool,
    pub now: u64,
    pub fx: &'a dyn Effects,
}

pub fn admission(c: &Ask) -> Admission {
    if !c.armed {
        return Admission::Admit;
    }
    let read = || record::read(c.run, c.bead, c.tip);
    let stale = read().is_some_and(|r| r.is_stale(c.now));
    if stale {
        let gone = Verdict::None("its review session is gone".into());
        record::finish(
            c.run,
            c.fx,
            c.bead,
            c.tip,
            &record::Ending {
                verdict: &gone,
                by: EndedBy::Died,
                now: c.now,
            },
            &|_, _| None,
        );
    }
    match read() {
        Some(rec) => of_record(&rec, c.refuting),
        None => match c
            .git
            .merge_base(c.landing, c.tip)
            .and_then(|base| pack::changed_tests(c.git, &base, c.tip))
        {
            Ok(t) if t.is_empty() => Admission::Admit,
            Ok(_) => Admission::Begin,
            Err(e) => Admission::Wait(format!(
                "whether {} changes a test could not be read: {e}",
                c.tip
            )),
        },
    }
}

pub fn of_record(rec: &Record, refuting: bool) -> Admission {
    if rec.state == State::Running {
        return Admission::Wait("its test review is running".into());
    }
    if rec.sends_back() {
        return if refuting {
            Admission::Wait(
                "its builder's refutation of the send-back awaits the gate judge".into(),
            )
        } else {
            Admission::Return(rec.return_text())
        };
    }
    if rec.died() && rec.sessions < record::MAX_SESSIONS {
        return Admission::Begin;
    }
    if rec.verdict == "none" {
        return Admission::Return(rec.return_text());
    }
    Admission::Admit
}

impl Record {
    /// What the item is returned with: the send-backs, or that the review gave no verdict.
    pub fn return_text(&self) -> String {
        if self.sends_back() {
            return self.send_backs_text();
        }
        let why = match self.ended_by {
            Some(EndedBy::Cut) => " (cut at its cutoff)",
            Some(EndedBy::Died) => " (its session died each time)",
            _ => "",
        };
        format!("{NO_VERDICT}{why}: {}\n", self.notes.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_review::verdict::{SendBack, Verdict};

    struct Silent;
    impl Effects for Silent {
        fn note(&self, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn emit(&self, _: &Record) {}
    }

    fn ended(v: Verdict, by: EndedBy) -> Record {
        let mut r = Record::running("sp-a", "abc", 0, 90, vec![]);
        r.end(&v, by, 30, &|_, _| Some("t1".into()));
        r
    }

    fn back() -> Verdict {
        Verdict::SendBack {
            items: vec![SendBack {
                file: "a.rs".into(),
                line: 3,
                question: 2,
                evidence: "reads the clock".into(),
            }],
            notes: vec![],
        }
    }

    #[test_id(tadm1tr)]
    #[test]
    fn a_review_that_is_running_holds_the_item_and_a_clean_one_admits_it() {
        let running = Record::running("sp-a", "abc", 0, 90, vec![]);
        assert!(matches!(of_record(&running, false), Admission::Wait(_)));
        let clean = ended(Verdict::Clean { notes: vec![] }, EndedBy::Session);
        assert_eq!(of_record(&clean, false), Admission::Admit);
    }

    #[test_id(tadm2sb)]
    #[test]
    fn a_standing_send_back_returns_the_item_unless_a_refutation_awaits_the_judge() {
        let r = ended(back(), EndedBy::Session);
        let Admission::Return(text) = of_record(&r, false) else {
            panic!("a send-back is returned")
        };
        assert!(text.contains("a.rs:3"), "{text}");
        assert!(matches!(of_record(&r, true), Admission::Wait(_)));
    }

    #[test_id(tadm3up)]
    #[test]
    fn a_send_back_the_judge_upheld_the_refutation_of_no_longer_stands() {
        let mut r = ended(back(), EndedBy::Session);
        r.send_backs.clear();
        assert_eq!(of_record(&r, false), Admission::Admit);
    }

    #[test_id(tadm4nv)]
    #[test]
    fn no_verdict_returns_the_item_saying_so_whoever_ended_the_review() {
        for by in [EndedBy::Session, EndedBy::Cut, EndedBy::Pass] {
            let r = ended(Verdict::None("outside the form".into()), by);
            let Admission::Return(text) = of_record(&r, false) else {
                panic!("no verdict is returned")
            };
            assert!(text.starts_with(NO_VERDICT), "{text}");
        }
    }

    #[test_id(tadm6dd)]
    #[test]
    fn a_review_that_died_begins_again_until_its_third_session_and_then_returns_the_item() {
        for (sessions, begins) in [(1, true), (2, true), (3, false)] {
            let mut r = ended(Verdict::None("gone".into()), EndedBy::Died);
            r.sessions = sessions;
            let a = of_record(&r, false);
            assert_eq!(a == Admission::Begin, begins, "{sessions}: {a:?}");
            if !begins {
                assert!(matches!(a, Admission::Return(t) if t.starts_with(NO_VERDICT)));
            }
        }
    }

    #[test_id(tadm5fc)]
    #[test]
    fn a_tip_whose_changed_tests_cannot_be_read_waits_and_a_disarmed_reviewer_admits() {
        let git = Git::new(Path::new("no-such-review-root"));
        let run = Path::new("no-such-review-run");
        let ask = |armed| Ask {
            run,
            git: &git,
            landing: "main",
            bead: "sp-a",
            tip: "abc",
            armed,
            refuting: false,
            now: 0,
            fx: &Silent,
        };
        assert!(matches!(admission(&ask(true)), Admission::Wait(_)));
        assert_eq!(admission(&ask(false)), Admission::Admit);
    }
}
