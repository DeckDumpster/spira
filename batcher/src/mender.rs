//! The end of a red pass: once every mender has an outcome, the next pass is decided once.
//! A pure function of the outcomes, the round's members and what the previous pass left
//! behind, so every case is a table row.

use std::collections::{BTreeMap, BTreeSet};

use crate::core::{Id, Member};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Mended,
    Environment,
    Flaky,
    Returned,
    Unsure,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub suite: String,
    pub outcome: Outcome,
    pub diagnosis: String,
    /// The members the outcome concerns: who leaves on a return, who is suspected when unsure.
    pub members: Vec<Id>,
}

/// What a pass leaves for the next one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Prior {
    /// The head of the previous pass when every one of its failures was environment or flaky.
    pub environment_head: Option<String>,
    /// Suites the previous pass judged unsure, with the diagnosis given.
    pub unsure: BTreeMap<String, String>,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    /// Run again at the round's head with `members` (mended tips in, `left` out). `retry` is
    /// the same head re-run unchanged.
    Pass {
        members: Vec<Member>,
        left: Vec<Left>,
        retry: bool,
    },
    /// A box fault the loop cannot fix by retrying: the round stops and the Concierge is paged.
    Stop { page: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub next: Next,
    pub prior: Prior,
    /// Returns that named no member: nobody left, and the batcher says so loudly.
    pub unattributed: Vec<String>,
}

pub use lifecycle::mending::{merge_member, merge_suite};

/// A merge row settles its member alone and means nothing as environment, flaky or unsure: any
/// outcome but a mend sends the member back, naming it whatever the row listed.
fn as_merge(f: &Failure) -> Failure {
    let Some(id) = merge_member(&f.suite) else {
        return f.clone();
    };
    match f.outcome {
        Outcome::Mended => Failure { members: vec![id.to_string()], ..f.clone() },
        _ => Failure { outcome: Outcome::Returned, members: vec![id.to_string()], ..f.clone() },
    }
}

fn is_environment(o: Outcome) -> bool {
    matches!(o, Outcome::Environment | Outcome::Flaky)
}

pub fn decide(
    head: &str,
    round: &[Member],
    mended: &BTreeMap<Id, String>,
    failures: &[Failure],
    prior: &Prior,
) -> Decision {
    let failures: Vec<Failure> = failures.iter().map(as_merge).collect();
    let failures = failures.as_slice();
    if !failures.is_empty() && failures.iter().all(|f| is_environment(f.outcome)) {
        let next_prior = Prior {
            environment_head: Some(head.to_string()),
            unsure: BTreeMap::new(),
        };
        if prior.environment_head.as_deref() == Some(head) {
            let suites: Vec<&str> = failures.iter().map(|f| f.suite.as_str()).collect();
            return Decision {
                next: Next::Stop {
                    page: format!(
                        "a second all-environment pass on head {head}: {}",
                        suites.join(", ")
                    ),
                },
                prior: next_prior,
                unattributed: vec![],
            };
        }
        return Decision {
            next: Next::Pass {
                members: round.to_vec(),
                left: vec![],
                retry: true,
            },
            prior: next_prior,
            unattributed: vec![],
        };
    }

    let mut leaving: BTreeMap<Id, Vec<String>> = BTreeMap::new();
    let mut unattributed = Vec::new();
    let mut unsure = BTreeMap::new();
    let mut repeated = Vec::new();
    for f in failures {
        match f.outcome {
            Outcome::Returned if f.members.is_empty() => unattributed.push(f.suite.clone()),
            Outcome::Returned => {
                for id in &f.members {
                    leaving
                        .entry(id.clone())
                        .or_default()
                        .push(f.diagnosis.clone());
                }
            }
            Outcome::Unsure => match prior.unsure.get(&f.suite) {
                Some(earlier) => repeated.push(format!(
                    "suite {}: unsure twice running.\nfirst pass: {earlier}\nthis pass: {}\nsuspected members: {}",
                    f.suite,
                    f.diagnosis,
                    if f.members.is_empty() {
                        "none named".to_string()
                    } else {
                        f.members.join(", ")
                    }
                )),
                None => {
                    unsure.insert(f.suite.clone(), f.diagnosis.clone());
                }
            },
            Outcome::Mended | Outcome::Environment | Outcome::Flaky => {}
        }
    }
    if !repeated.is_empty() {
        let mut page = format!(
            "the menders found no tie on two consecutive passes; nobody was ejected. suspect: the harness, the round or main\n{}",
            repeated.join("\n")
        );
        for (id, diagnoses) in &leaving {
            page.push_str(&format!(
                "\nreturned by a mender and not ejected: {id}: {}",
                diagnoses.join("\n---\n")
            ));
        }
        return Decision {
            next: Next::Stop { page },
            prior: Prior::default(),
            unattributed,
        };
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
        next: Next::Pass {
            members,
            left,
            retry: false,
        },
        prior: Prior {
            environment_head: None,
            unsure,
        },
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
        }
    }
    fn tips(next: &Next) -> Vec<(String, String)> {
        match next {
            Next::Pass { members, .. } => members
                .iter()
                .map(|m| (m.id.clone(), m.tip.clone()))
                .collect(),
            Next::Stop { .. } => panic!("stopped"),
        }
    }
    fn left(next: &Next) -> Vec<String> {
        match next {
            Next::Pass { left, .. } => left.iter().map(|l| l.id.clone()).collect(),
            Next::Stop { .. } => panic!("stopped"),
        }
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
            "h",
            &round(),
            &mended(&[("b", "b1")]),
            &[f("t1", Outcome::Mended, &["b"])],
            &Prior::default(),
        );
        assert_eq!(tips(&d.next), all(&[("a", "a0"), ("b", "b1"), ("c", "c0")]));
        assert!(left(&d.next).is_empty());
        assert!(matches!(d.next, Next::Pass { retry: false, .. }));
    }

    #[test_id(t821tci)]
    #[test]
    fn a_returned_member_leaves_with_its_diagnosis_and_a_mended_tip_of_another_stays_in() {
        let d = decide(
            "h",
            &round(),
            &mended(&[("a", "a1")]),
            &[
                f("t1", Outcome::Mended, &["a"]),
                f("t2", Outcome::Returned, &["c"]),
            ],
            &Prior::default(),
        );
        assert_eq!(tips(&d.next), all(&[("a", "a1"), ("b", "b0")]));
        let Next::Pass { left, .. } = &d.next else {
            panic!()
        };
        assert_eq!(
            left,
            &[Left {
                id: "c".into(),
                why: "t2 diagnosis".into()
            }]
        );
    }

    fn merge_failure(id: &str, outcome: Outcome) -> Failure {
        Failure { suite: merge_suite(id), outcome, diagnosis: format!("{id} diagnosis"), members: vec![] }
    }

    #[test_id(tsyjucm)]
    #[test]
    fn a_merge_row_that_is_mended_puts_the_resolution_tip_in_and_nobody_leaves() {
        let d = decide("h", &round(), &mended(&[("b", "b1")]), &[merge_failure("b", Outcome::Mended)], &Prior::default());
        assert_eq!(tips(&d.next), all(&[("a", "a0"), ("b", "b1"), ("c", "c0")]));
        assert!(left(&d.next).is_empty());
    }

    #[test_id(t9yzanc)]
    #[test]
    fn a_merge_row_returned_unsure_expired_or_environment_sends_its_member_back_with_the_diagnosis() {
        for outcome in [Outcome::Returned, Outcome::Unsure, Outcome::Environment, Outcome::Flaky] {
            let d = decide("h", &round(), &mended(&[]), &[merge_failure("b", outcome)], &Prior::default());
            assert_eq!(tips(&d.next), all(&[("a", "a0"), ("c", "c0")]), "{outcome:?}");
            let Next::Pass { left, retry, .. } = &d.next else { panic!("{outcome:?}") };
            assert_eq!(left, &[Left { id: "b".into(), why: "b diagnosis".into() }], "{outcome:?}");
            assert!(!retry, "{outcome:?}: a merge conflict is not retried as an environment fault");
            assert!(d.prior.unsure.is_empty(), "{outcome:?}: no second strike is kept for a merge row");
            assert!(d.unattributed.is_empty(), "{outcome:?}");
        }
    }

    #[test_id(txqteb7)]
    #[test]
    fn a_merge_row_the_deadline_expired_names_its_member_though_the_row_listed_none() {
        let expired = Failure { suite: merge_suite("c"), outcome: Outcome::Unsure, diagnosis: "no mender outcome by the last deadline (MENDING)".into(), members: vec![] };
        let d = decide("h", &round(), &mended(&[]), &[expired], &Prior::default());
        assert_eq!(left(&d.next), ["c"]);
        assert!(d.unattributed.is_empty());
    }

    #[test_id(t2pogtq)]
    #[test]
    fn a_member_stacked_on_one_whose_merge_row_returned_leaves_with_it_and_the_rest_run() {
        let mut r = round();
        r[2].stack.insert("b".into(), "b0".into());
        let d = decide("h", &r, &mended(&[("a", "a1")]), &[merge_failure("a", Outcome::Mended), merge_failure("b", Outcome::Returned)], &Prior::default());
        assert_eq!(tips(&d.next), all(&[("a", "a1")]));
        let Next::Pass { left, .. } = &d.next else { panic!() };
        assert_eq!(left.iter().map(|l| (l.id.as_str(), l.is_stacked_dependent(&r))).collect::<Vec<_>>(), [("b", false), ("c", true)]);
    }

    #[test_id(t3bs6g0)]
    #[test]
    fn a_returned_member_that_was_also_mended_leaves_with_no_tip_carried() {
        let d = decide(
            "h",
            &round(),
            &mended(&[("b", "b1")]),
            &[
                f("t1", Outcome::Mended, &["b"]),
                f("t2", Outcome::Returned, &["b"]),
            ],
            &Prior::default(),
        );
        assert_eq!(tips(&d.next), all(&[("a", "a0"), ("c", "c0")]));
        assert_eq!(left(&d.next), ["b"]);
    }

    #[test_id(tpzjgls)]
    #[test]
    fn two_returns_of_one_member_carry_both_diagnoses() {
        let d = decide(
            "h",
            &round(),
            &mended(&[]),
            &[
                f("t1", Outcome::Returned, &["b"]),
                f("t2", Outcome::Returned, &["b"]),
            ],
            &Prior::default(),
        );
        let Next::Pass { left, .. } = &d.next else {
            panic!()
        };
        assert_eq!(left[0].why, "t1 diagnosis\n---\nt2 diagnosis");
    }

    #[test_id(t97jmzy)]
    #[test]
    fn an_interaction_return_removes_every_member_it_names() {
        let d = decide(
            "h",
            &round(),
            &mended(&[]),
            &[f("t1", Outcome::Returned, &["a", "c"])],
            &Prior::default(),
        );
        assert_eq!(tips(&d.next), all(&[("b", "b0")]));
    }

    #[test_id(txk0jil)]
    #[test]
    fn a_member_stacked_on_a_returned_one_leaves_with_it() {
        let mut r = round();
        r[1].stack.insert("a".into(), "a0".into());
        let d = decide(
            "h",
            &r,
            &mended(&[]),
            &[f("t1", Outcome::Returned, &["a"])],
            &Prior::default(),
        );
        assert_eq!(left(&d.next), ["a", "b"]);
        assert_eq!(tips(&d.next), all(&[("c", "c0")]));
    }

    #[test_id(tqiinxa)]
    #[test]
    fn all_environment_or_flaky_reruns_the_same_head_unchanged() {
        for outcomes in [
            vec![Outcome::Environment],
            vec![Outcome::Flaky],
            vec![Outcome::Environment, Outcome::Flaky],
        ] {
            let fs: Vec<Failure> = outcomes
                .iter()
                .enumerate()
                .map(|(i, o)| f(&format!("t{i}"), *o, &[]))
                .collect();
            let d = decide("h", &round(), &mended(&[]), &fs, &Prior::default());
            assert_eq!(tips(&d.next), all(&[("a", "a0"), ("b", "b0"), ("c", "c0")]));
            assert!(matches!(d.next, Next::Pass { retry: true, .. }));
            assert_eq!(d.prior.environment_head.as_deref(), Some("h"));
        }
    }

    #[test_id(tgk56og)]
    #[test]
    fn a_second_all_environment_pass_on_the_same_head_stops_and_pages() {
        let first = decide(
            "h",
            &round(),
            &mended(&[]),
            &[f("t1", Outcome::Environment, &[])],
            &Prior::default(),
        );
        let second = decide(
            "h",
            &round(),
            &mended(&[]),
            &[f("t2", Outcome::Flaky, &[])],
            &first.prior,
        );
        let Next::Stop { page } = second.next else {
            panic!("must stop")
        };
        assert!(page.contains("t2") && page.contains("h"));
    }

    #[test_id(td1gui0)]
    #[test]
    fn an_all_environment_pass_on_another_head_is_a_first() {
        let first = decide(
            "h",
            &round(),
            &mended(&[]),
            &[f("t1", Outcome::Environment, &[])],
            &Prior::default(),
        );
        let d = decide(
            "h2",
            &round(),
            &mended(&[]),
            &[f("t1", Outcome::Environment, &[])],
            &first.prior,
        );
        assert!(matches!(d.next, Next::Pass { retry: true, .. }));
    }

    #[test_id(txd67ec)]
    #[test]
    fn a_pass_with_one_real_failure_among_environment_ones_is_not_all_environment() {
        let first = decide(
            "h",
            &round(),
            &mended(&[]),
            &[f("t1", Outcome::Environment, &[])],
            &Prior::default(),
        );
        let d = decide(
            "h",
            &round(),
            &mended(&[("a", "a1")]),
            &[
                f("t1", Outcome::Environment, &[]),
                f("t2", Outcome::Mended, &["a"]),
            ],
            &first.prior,
        );
        let Next::Pass { retry, .. } = d.next else {
            panic!("must not stop")
        };
        assert!(!retry);
        assert_eq!(d.prior.environment_head, None);
    }

    #[test_id(tcxrcog)]
    #[test]
    fn an_unsure_suite_rides_along_once() {
        let d = decide(
            "h",
            &round(),
            &mended(&[]),
            &[f("t1", Outcome::Unsure, &["b"])],
            &Prior::default(),
        );
        assert_eq!(tips(&d.next).len(), 3);
        assert_eq!(
            d.prior.unsure.get("t1").map(String::as_str),
            Some("t1 diagnosis")
        );
    }

    fn second_unsure(members: &[&str], extra: &[Failure]) -> Decision {
        let first = decide(
            "h",
            &round(),
            &mended(&[]),
            &[f("s", Outcome::Unsure, &["m1"])],
            &Prior::default(),
        );
        let mut again = f("s", Outcome::Unsure, members);
        again.diagnosis = "second".into();
        let mut all = vec![again];
        all.extend(extra.iter().cloned());
        decide("h2", &round(), &mended(&[]), &all, &first.prior)
    }

    fn page(d: &Decision) -> &str {
        match &d.next {
            Next::Stop { page } => page,
            Next::Pass { .. } => panic!("must stop"),
        }
    }

    #[test_id(tjpfp7p)]
    #[test]
    fn a_suite_unsure_on_two_consecutive_passes_stops_the_round_and_ejects_nobody() {
        let d = second_unsure(&["m1"], &[]);
        let page = page(&d);
        for want in ["suite s", "s diagnosis", "second", "m1", "the harness, the round or main"] {
            assert!(page.contains(want), "{want}: {page}");
        }
    }

    #[test_id(tx3kq8d)]
    #[test]
    fn a_second_unsure_naming_no_member_stops_and_says_no_suspect_was_named() {
        let d = second_unsure(&[], &[]);
        assert!(page(&d).contains("none named"), "{}", page(&d));
    }

    #[test_id(t9w2mhe)]
    #[test]
    fn a_second_unsure_beside_a_return_stops_and_the_page_names_the_returned_member() {
        let d = second_unsure(&["m1"], &[f("t", Outcome::Returned, &["m2"])]);
        let page = page(&d);
        assert!(page.contains("m2") && page.contains("t diagnosis"), "{page}");
    }

    #[test_id(tjlq0c4)]
    #[test]
    fn unsure_on_a_suite_the_next_pass_does_not_fail_is_forgotten() {
        let first = decide(
            "h",
            &round(),
            &mended(&[]),
            &[f("t1", Outcome::Unsure, &["b"])],
            &Prior::default(),
        );
        let d = decide(
            "h2",
            &round(),
            &mended(&[("a", "a1")]),
            &[f("t2", Outcome::Mended, &["a"])],
            &first.prior,
        );
        assert!(d.prior.unsure.is_empty());
        let third = decide(
            "h3",
            &round(),
            &mended(&[]),
            &[f("t1", Outcome::Unsure, &["b"])],
            &d.prior,
        );
        assert!(left(&third.next).is_empty(), "not consecutive");
    }

    #[test_id(tt0pt23)]
    #[test]
    fn a_return_naming_no_member_ejects_nobody_and_is_reported() {
        let d = decide(
            "h",
            &round(),
            &mended(&[]),
            &[f("t1", Outcome::Returned, &[])],
            &Prior::default(),
        );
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
            "h",
            &round,
            &BTreeMap::new(),
            &[f("t1", Outcome::Returned, &["a"])],
            &Prior::default(),
        );
        let Next::Pass { left, .. } = d.next else {
            panic!("stopped")
        };
        let dependents: Vec<(&str, bool)> = left
            .iter()
            .map(|l| (l.id.as_str(), l.is_stacked_dependent(&round)))
            .collect();
        assert_eq!(dependents, [("a", false), ("b", true)]);
    }
}
