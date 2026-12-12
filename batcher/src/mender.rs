//! The merge menders' answers, applied once to the round's members: mended tips in, returned
//! members and those stacked on them out. A pure function, so every case is a table row.

use std::collections::{BTreeMap, BTreeSet};

use crate::core::{Id, Member};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Mended,
    Environment,
    Flaky,
    Returned,
    Unsure,
    Unreached,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub suite: String,
    pub outcome: Outcome,
    pub diagnosis: String,
    /// The members the outcome concerns.
    pub members: Vec<Id>,
    /// Set when the row is RETURNED but no mender said so.
    pub lapse: Option<Lapse>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lapse {
    Expired {
        deadline: String,
    },
    /// The deadline passed and the failure settled at the mender's provisional `kind`.
    Settled {
        kind: String,
    },
    Refused,
    BatchClosed,
    /// No mender took the row up by the pickup deadline; the diagnosis says why.
    Unpicked,
}

impl Failure {
    /// A lapsed row's account of itself; its diagnosis is never worded as a verdict.
    pub fn lapsed(&self) -> Option<String> {
        let said = self.diagnosis.trim();
        let partial = |what: String, text: &str| match text.trim() {
            "" => what,
            text => format!("{what}; partial diagnosis: {text}"),
        };
        Some(match self.lapse.as_ref()? {
            Lapse::Unpicked => self.diagnosis.clone(),
            Lapse::Expired { deadline } => partial(format!("mender expired at {deadline}"), said),
            Lapse::Settled { kind } => match said {
                "" => settled_at_deadline(kind),
                said => format!("{}: {said}", settled_at_deadline(kind)),
            },
            Lapse::BatchClosed => partial(
                "the batch closed before its mender answered".into(),
                said.strip_suffix(BATCH_CLOSED).unwrap_or(said),
            ),
            // A refusal may follow earlier diagnoses, with nothing to tell where it starts.
            Lapse::Refused if said.contains('\n') => {
                format!("mend refused (partial diagnosis and reason): {said}")
            }
            Lapse::Refused => format!("mend refused: {said}"),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Left {
    pub id: Id,
    pub why: String,
}

const STACKED_WHY: &str = "stacked on ";

impl Left {
    /// Left only because a member it is stacked on was returned, not named by a mender.
    pub fn is_stacked_dependent(&self, round: &[Member]) -> bool {
        self.why.starts_with(STACKED_WHY)
            && round.iter().any(|m| m.id == self.id && !m.stack.is_empty())
    }
}

/// Who runs the next pass, and who leaves it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Next {
    pub members: Vec<Member>,
    pub left: Vec<Left>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub next: Next,
    /// Returns that named no member: nobody left, and the batcher says so loudly.
    pub unattributed: Vec<String>,
}

pub use lifecycle::mending::{merge_member, merge_suite};
use lifecycle::mending::{settled_at_deadline, BATCH_CLOSED};

/// A merge row settles its member alone and means nothing as environment, flaky or unsure: any
/// outcome but a mend sends the member back, naming it whatever the row listed. A lapsed row's
/// account of itself becomes the diagnosis, so the member is never sent back unexplained.
pub fn as_merge(f: &Failure) -> Failure {
    let Some(id) = merge_member(&f.suite) else {
        return f.clone();
    };
    match f.outcome {
        Outcome::Mended => Failure {
            members: vec![id.to_string()],
            ..f.clone()
        },
        _ => Failure {
            outcome: Outcome::Returned,
            members: vec![id.to_string()],
            diagnosis: f.lapsed().unwrap_or_else(|| f.diagnosis.clone()),
            lapse: None,
            ..f.clone()
        },
    }
}

pub fn decide(round: &[Member], mended: &BTreeMap<Id, String>, failures: &[Failure]) -> Decision {
    let mut leaving: BTreeMap<Id, Vec<String>> = BTreeMap::new();
    let mut unattributed = Vec::new();
    for f in failures.iter().map(as_merge) {
        if f.outcome != Outcome::Returned {
            continue;
        }
        if f.members.is_empty() {
            unattributed.push(f.suite);
            continue;
        }
        for id in f.members {
            leaving.entry(id).or_default().push(f.diagnosis.clone());
        }
    }
    // A member stacked on one that leaves leaves with it.
    loop {
        let before = leaving.len();
        for m in round {
            if let Some(p) = m.stack.keys().find(|p| leaving.contains_key(*p)) {
                let why = format!("{STACKED_WHY}{p}, which was returned from the round");
                leaving.entry(m.id.clone()).or_insert_with(|| vec![why]);
            }
        }
        if leaving.len() == before {
            break;
        }
    }
    let members = round
        .iter()
        .filter(|m| !leaving.contains_key(&m.id))
        .map(|m| Member {
            tip: mended.get(&m.id).cloned().unwrap_or_else(|| m.tip.clone()),
            ..m.clone()
        })
        .collect();
    let left = round
        .iter()
        .filter_map(|m| {
            leaving.get(&m.id).map(|d| Left {
                id: m.id.clone(),
                why: d.join("\n---\n"),
            })
        })
        .collect();
    Decision {
        next: Next { members, left },
        unattributed,
    }
}

/// The suites of a pass whose outcome is not yet known, for the pane and the wait.
pub fn unsettled(expected: &BTreeSet<String>, settled: &[Failure]) -> Vec<String> {
    expected
        .iter()
        .filter(|s| !settled.iter().any(|f| &f.suite == *s))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(id: &str, tip: &str) -> Member {
        Member {
            id: id.into(),
            tip: tip.into(),
            title: String::new(),
            priority: None,
            express: false,
            base_fix: false,
            certified_at: 0,
            stack: BTreeMap::new(),
            blocked_by: vec![],
            provisional: false,
            entangled: vec![],
        }
    }
    fn round() -> Vec<Member> {
        vec![member("a", "a0"), member("b", "b0"), member("c", "c0")]
    }
    fn f(suite: &str, outcome: Outcome, members: &[&str]) -> Failure {
        Failure {
            suite: suite.into(),
            outcome,
            diagnosis: format!("{suite} diagnosis"),
            members: members.iter().map(|m| m.to_string()).collect(),
            lapse: None,
        }
    }
    fn tips(next: &Next) -> Vec<(String, String)> {
        next.members
            .iter()
            .map(|m| (m.id.clone(), m.tip.clone()))
            .collect()
    }
    fn left(next: &Next) -> Vec<String> {
        next.left.iter().map(|l| l.id.clone()).collect()
    }
    fn mended(pairs: &[(&str, &str)]) -> BTreeMap<Id, String> {
        pairs
            .iter()
            .map(|(b, t)| (b.to_string(), t.to_string()))
            .collect()
    }
    fn all(p: &[(&str, &str)]) -> Vec<(String, String)> {
        p.iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    #[test_id(triz59i)]
    #[test]
    fn mended_tips_go_in_and_nobody_leaves() {
        let d = decide(
            &round(),
            &mended(&[("b", "b1")]),
            &[f("t1", Outcome::Mended, &["b"])],
        );
        assert_eq!(tips(&d.next), all(&[("a", "a0"), ("b", "b1"), ("c", "c0")]));
        assert!(left(&d.next).is_empty());
    }

    #[test_id(t821tci)]
    #[test]
    fn a_returned_member_leaves_with_its_diagnosis_and_a_mended_tip_of_another_stays_in() {
        let d = decide(
            &round(),
            &mended(&[("a", "a1")]),
            &[
                f("t1", Outcome::Mended, &["a"]),
                f("t2", Outcome::Returned, &["c"]),
            ],
        );
        assert_eq!(tips(&d.next), all(&[("a", "a1"), ("b", "b0")]));
        let left = &d.next.left;
        assert_eq!(
            left,
            &[Left {
                id: "c".into(),
                why: "t2 diagnosis".into()
            }]
        );
    }

    fn merge_failure(id: &str, outcome: Outcome) -> Failure {
        Failure {
            suite: merge_suite(id),
            outcome,
            diagnosis: format!("{id} diagnosis"),
            members: vec![],
            lapse: None,
        }
    }

    #[test_id(tsyjucm)]
    #[test]
    fn a_merge_row_that_is_mended_puts_the_resolution_tip_in_and_nobody_leaves() {
        let d = decide(
            &round(),
            &mended(&[("b", "b1")]),
            &[merge_failure("b", Outcome::Mended)],
        );
        assert_eq!(tips(&d.next), all(&[("a", "a0"), ("b", "b1"), ("c", "c0")]));
        assert!(left(&d.next).is_empty());
    }

    #[test_id(t9yzanc)]
    #[test]
    fn a_merge_row_returned_unsure_expired_or_environment_sends_its_member_back_with_the_diagnosis()
    {
        for outcome in [
            Outcome::Returned,
            Outcome::Unsure,
            Outcome::Environment,
            Outcome::Flaky,
            Outcome::Unreached,
        ] {
            let d = decide(&round(), &mended(&[]), &[merge_failure("b", outcome)]);
            assert_eq!(
                tips(&d.next),
                all(&[("a", "a0"), ("c", "c0")]),
                "{outcome:?}"
            );
            let left = &d.next.left;
            assert_eq!(
                left,
                &[Left {
                    id: "b".into(),
                    why: "b diagnosis".into()
                }],
                "{outcome:?}"
            );
            assert!(d.unattributed.is_empty(), "{outcome:?}");
        }
    }

    #[test_id(txqteb7)]
    #[test]
    fn a_merge_row_the_deadline_expired_names_its_member_though_the_row_listed_none() {
        let expired = Failure {
            suite: merge_suite("c"),
            outcome: Outcome::Unsure,
            diagnosis: "no mender outcome by the last deadline (MENDING)".into(),
            members: vec![],
            lapse: None,
        };
        let d = decide(&round(), &mended(&[]), &[expired]);
        assert_eq!(left(&d.next), ["c"]);
        assert!(d.unattributed.is_empty());
    }

    #[test_id(t2pogtq)]
    #[test]
    fn a_member_stacked_on_one_whose_merge_row_returned_leaves_with_it_and_the_rest_run() {
        let mut r = round();
        r[2].stack.insert("b".into(), "b0".into());
        let d = decide(
            &r,
            &mended(&[("a", "a1")]),
            &[
                merge_failure("a", Outcome::Mended),
                merge_failure("b", Outcome::Returned),
            ],
        );
        assert_eq!(tips(&d.next), all(&[("a", "a1")]));
        let left = &d.next.left;
        assert_eq!(
            left.iter()
                .map(|l| (l.id.as_str(), l.is_stacked_dependent(&r)))
                .collect::<Vec<_>>(),
            [("b", false), ("c", true)]
        );
    }

    #[test_id(t3bs6g0)]
    #[test]
    fn a_returned_member_that_was_also_mended_leaves_with_no_tip_carried() {
        let d = decide(
            &round(),
            &mended(&[("b", "b1")]),
            &[
                f("t1", Outcome::Mended, &["b"]),
                f("t2", Outcome::Returned, &["b"]),
            ],
        );
        assert_eq!(tips(&d.next), all(&[("a", "a0"), ("c", "c0")]));
        assert_eq!(left(&d.next), ["b"]);
    }

    #[test_id(tpzjgls)]
    #[test]
    fn two_returns_of_one_member_carry_both_diagnoses() {
        let d = decide(
            &round(),
            &mended(&[]),
            &[
                f("t1", Outcome::Returned, &["b"]),
                f("t2", Outcome::Returned, &["b"]),
            ],
        );
        let left = &d.next.left;
        assert_eq!(left[0].why, "t1 diagnosis\n---\nt2 diagnosis");
    }

    #[test_id(t97jmzy)]
    #[test]
    fn an_interaction_return_removes_every_member_it_names() {
        let d = decide(
            &round(),
            &mended(&[]),
            &[f("t1", Outcome::Returned, &["a", "c"])],
        );
        assert_eq!(tips(&d.next), all(&[("b", "b0")]));
    }

    #[test_id(txk0jil)]
    #[test]
    fn a_member_stacked_on_a_returned_one_leaves_with_it() {
        let mut r = round();
        r[1].stack.insert("a".into(), "a0".into());
        let d = decide(&r, &mended(&[]), &[f("t1", Outcome::Returned, &["a"])]);
        assert_eq!(left(&d.next), ["a", "b"]);
        assert_eq!(tips(&d.next), all(&[("c", "c0")]));
    }

    #[test_id(tt0pt23)]
    #[test]
    fn a_return_naming_no_member_ejects_nobody_and_is_reported() {
        let d = decide(&round(), &mended(&[]), &[f("t1", Outcome::Returned, &[])]);
        assert_eq!(tips(&d.next).len(), 3);
        assert_eq!(d.unattributed, ["t1"]);
    }

    #[test_id(tumfy1e)]
    #[test]
    fn unsettled_names_the_suites_without_an_outcome() {
        let expected: BTreeSet<String> = ["t1", "t2"].iter().map(|s| s.to_string()).collect();
        assert_eq!(
            unsettled(&expected, &[f("t1", Outcome::Flaky, &[])]),
            ["t2"]
        );
    }

    #[test_id(tonfmqx)]
    #[test]
    fn a_member_left_only_for_its_stack_is_a_stacked_dependent_and_a_named_one_is_not() {
        let mut b = member("b", "b0");
        b.stack.insert("a".into(), "a0".into());
        let round = vec![member("a", "a0"), b];
        let d = decide(
            &round,
            &BTreeMap::new(),
            &[f("t1", Outcome::Returned, &["a"])],
        );
        let left = d.next.left;
        let dependents: Vec<(&str, bool)> = left
            .iter()
            .map(|l| (l.id.as_str(), l.is_stacked_dependent(&round)))
            .collect();
        assert_eq!(dependents, [("a", false), ("b", true)]);
    }
}
