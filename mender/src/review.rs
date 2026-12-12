//! Whether a test passed the test code reviewer, read from the review notes an item carries.

use lifecycle::mending::TestReview;

const HEADER: &str = "Test review of ";
const CUT: &str = "cut at its cutoff";

struct Review<'a> {
    verdict: &'a str,
    cut: bool,
    tests: Vec<&'a str>,
    sent_back: Vec<&'a str>,
}

fn reviews(notes: &str) -> Vec<Review<'_>> {
    let mut out: Vec<Review> = Vec::new();
    for line in notes.lines() {
        if let Some(rest) = line.strip_prefix(HEADER) {
            let after_tip = rest.split_once(": ").map_or("", |(_, r)| r);
            out.push(Review {
                verdict: after_tip.split_whitespace().next().unwrap_or(""),
                cut: after_tip.contains(CUT),
                tests: Vec::new(),
                sent_back: Vec::new(),
            });
        } else if let Some(r) = out.last_mut() {
            let mut words = line.split_whitespace();
            match (words.next(), words.next()) {
                (Some("-"), Some("new" | "changed")) => r.tests.extend(words.next()),
                (Some("Send-back:"), Some(_)) => {
                    if let (Some("test"), Some(id)) = (words.next(), words.next()) {
                        r.sent_back.push(id);
                    }
                }
                _ => {}
            }
        }
    }
    out
}

/// What the newest review of `notes` naming `test` says of it, or `None` when none names it.
fn of_one(notes: &str, test: &str) -> Option<TestReview> {
    let all = reviews(notes);
    let r = all
        .iter()
        .rev()
        .find(|r| r.tests.contains(&test) || r.sent_back.contains(&test))?;
    Some(if r.sent_back.contains(&test) {
        TestReview::SentBack
    } else if r.cut || !matches!(r.verdict, "clean" | "send-back") {
        TestReview::Unreviewed
    } else {
        TestReview::Passed
    })
}

/// The review state of `test` over the notes of each round member: a send-back on any member
/// stands, then a clean pass, and with no review naming it the test is unreviewed.
pub fn of(notes: &[&str], test: &str) -> TestReview {
    let found: Vec<TestReview> = notes.iter().filter_map(|n| of_one(n, test)).collect();
    [TestReview::SentBack, TestReview::Passed]
        .into_iter()
        .find(|s| found.contains(s))
        .unwrap_or(TestReview::Unreviewed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLEAN: &str =
        "Test review of abc123: clean (40s)\n- new t1 (a/b.rs)\n- changed t2 (a/b.rs)\n";
    const BACK: &str = "Test review of def456: send-back (50s)\n- new t1 (a/b.rs)\n- new t3 (a/b.rs)\nSend-back: a/b.rs:9 test t3 question 2 — sleeps\n";
    const CUT_REVIEW: &str = "Test review of 789abc: none (900s, cut at its cutoff)\n- new t4 (a/b.rs)\nNoticed: no verdict: cut\n";

    #[test_id(t6w8yq0)]
    #[test]
    fn a_clean_review_passes_its_tests_and_a_send_back_names_only_its_own_test() {
        assert_eq!(of(&[CLEAN], "t1"), TestReview::Passed);
        assert_eq!(of(&[BACK], "t3"), TestReview::SentBack);
        assert_eq!(of(&[BACK], "t1"), TestReview::Passed);
    }

    #[test_id(tuyr1p3)]
    #[test]
    fn a_test_no_review_names_or_a_cut_or_verdictless_review_is_unreviewed() {
        assert_eq!(of(&[CLEAN], "t9"), TestReview::Unreviewed);
        assert_eq!(of(&[], "t1"), TestReview::Unreviewed);
        assert_eq!(of(&[CUT_REVIEW], "t4"), TestReview::Unreviewed);
        assert_eq!(
            of(&["Test review of x: none (3s)\n- new t5 (f.rs)\n"], "t5"),
            TestReview::Unreviewed
        );
    }

    #[test_id(thq7j47)]
    #[test]
    fn the_newest_review_naming_the_test_decides() {
        let clean_after_back = format!("{BACK}{CLEAN}");
        assert_eq!(
            of(&[&clean_after_back], "t3"),
            TestReview::SentBack,
            "CLEAN does not name t3"
        );
        let back_after_clean = format!("{CLEAN}{BACK}");
        assert_eq!(of(&[&back_after_clean], "t3"), TestReview::SentBack);
        let cut_after_clean = format!(
            "{CLEAN}Test review of 789abc: none (900s, cut at its cutoff)\n- new t1 (a/b.rs)\n"
        );
        assert_eq!(of(&[&cut_after_clean], "t1"), TestReview::Unreviewed);
        let clean_after_cut = format!(
            "Test review of 789abc: none (900s, cut at its cutoff)\n- new t1 (a/b.rs)\n{CLEAN}"
        );
        assert_eq!(of(&[&clean_after_cut], "t1"), TestReview::Passed);
    }
}
