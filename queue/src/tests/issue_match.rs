//! Every land mode takes a tip of an item naming its issue's images only with a `none` recorded for
//! that very tip. A row with no verdict and one whose pass said `cannot-check` record the same
//! thing: no tip passed. `differences` moves the row to REWORK.

use super::rebase::waiting_world;
use super::round::{round_world, staged_behind_green};
use super::*;

/// `id` is an item held for a match, its last `none` given for `passed`.
fn matched(t: &T, id: &str, passed: Option<&str>) {
    let mut rows = t.lc.rows.borrow_mut();
    for row in rows
        .as_mut()
        .unwrap()
        .iter_mut()
        .filter(|r| r.bead_id == id)
    {
        row.issue_match = Some(lifecycle::bead::IssueMatch {
            passed: passed.map(str::to_string),
        });
    }
}

/// No verdict (or `cannot-check`), and a `none` given for an earlier tip.
const UNMATCHED: [Option<&str>; 2] = [None, Some("an-earlier-tip")];

fn said(t: &T) -> String {
    format!("{}{}", t.out(), t.err())
}

#[test_id(tw5738t)]
#[test]
fn a_round_opens_and_stages_only_a_matched_tip() {
    for passed in UNMATCHED {
        let t = round_world();
        matched(&t, "sp-a", passed);
        assert_eq!(t.run(&["round", "open", "--members", "sp-a:ta"]), 1);
        assert!(
            said(&t).contains("held for its issue's images"),
            "{}",
            said(&t)
        );
        assert!(!t.lc.has("cut"));
        assert_eq!(
            t.run(&["round", "open", "--members", "sp-b:tb"]),
            0,
            "{}",
            t.err()
        );
        assert_eq!(t.run(&["round", "stage", "--members", "sp-a:ta"]), 1);
        assert!(
            said(&t).contains("held for its issue's images"),
            "{}",
            said(&t)
        );
    }
    let t = round_world();
    matched(&t, "sp-a", Some("ta"));
    assert_eq!(
        t.run(&["round", "open", "--members", "sp-a:ta"]),
        0,
        "{}",
        t.err()
    );
}

#[test_id(th2y3uz)]
#[test]
fn a_tip_returned_for_differences_is_admitted_to_no_round() {
    let t = round_world();
    matched(&t, "sp-a", None);
    for row in t.lc.rows.borrow_mut().as_mut().unwrap().iter_mut() {
        if row.bead_id == "sp-a" {
            row.state = "REWORK".into();
        }
    }
    assert_eq!(t.run(&["round", "open", "--members", "sp-a:ta"]), 1);
    assert!(!t.lc.has("cut"));
}

#[test_id(t5wf7oe)]
#[test]
fn land_local_takes_only_a_matched_tip() {
    let land = ["land-local", "--head", "merged-ta", "--members", "sp-a:ta"];
    let world = || {
        let t = round_world();
        let tree = t.git.trees.borrow()["merged-ta"].clone();
        let cert = gate::cert::Cert::lint_only("spira", tree, "merged-ta", "sp-a", "x".into(), 0);
        gate::cert::write(&t.s().run.join("verdicts"), &cert).unwrap();
        t.git.ancestor("ta", "merged-ta");
        t
    };
    for passed in UNMATCHED {
        let t = world();
        matched(&t, "sp-a", passed);
        assert_ne!(t.run(&land), 0);
        assert!(
            said(&t).contains("held for its issue's images"),
            "{}",
            said(&t)
        );
        assert_eq!(t.git.get("refs/heads/local/main").as_deref(), Some("b0"));
    }
    let t = world();
    matched(&t, "sp-a", Some("ta"));
    assert_eq!(t.run(&land), 0, "{}", t.err());
    assert_eq!(
        t.git.get("refs/heads/local/main").as_deref(),
        Some("merged-ta")
    );
}

#[test_id(t6q7ve7)]
#[test]
fn push_mode_submit_pushes_only_a_matched_tip() {
    let world = |passed| {
        let t = T::new(LandMode::Push);
        t.submitted(&["sp-a"]);
        t.git.set("refs/heads/spira/sp-a", "t1");
        t.lc_row("sp-a", "SUBMITTED", "t1", 1);
        matched(&t, "sp-a", passed);
        t
    };
    for passed in UNMATCHED {
        let t = world(passed);
        assert_eq!(t.run(&["submit", "spira/sp-a"]), 0, "{}", t.err());
        assert!(!t.lib.has("push "), "{:?}", t.lib.calls.borrow());
        assert!(t.lc.has("submit_only sp-a t1"), "{:?}", t.lc.calls.borrow());
        assert!(t.out().contains("left SUBMITTED"), "{}", t.out());
    }
    let t = world(Some("t1"));
    t.git.ancestor("origin/main", "t1");
    assert_eq!(t.run(&["submit", "spira/sp-a"]), 0, "{}", t.err());
    assert!(
        t.lib.has("push origin spira/sp-a:main"),
        "{:?}",
        t.lib.calls.borrow()
    );

    let moved = world(Some("t1"));
    assert_eq!(moved.run(&["submit", "spira/sp-a"]), 0, "{}", moved.err());
    assert!(!moved.lib.has("rebase "), "{:?}", moved.lib.calls.borrow());
    assert!(!moved.lib.has("push "), "{:?}", moved.lib.calls.borrow());
    assert!(
        moved.lc.has("certify sp-a t1"),
        "{:?}",
        moved.lc.calls.borrow()
    );
}

#[test_id(teggkxa)]
#[test]
fn a_row_that_cannot_be_read_lands_nothing() {
    let t = T::new(LandMode::Push);
    t.submitted(&["sp-a"]);
    t.git.set("refs/heads/spira/sp-a", "t1");
    t.git.ancestor("origin/main", "t1");
    *t.lc.rows.borrow_mut() = Err("the control store did not answer".into());
    assert_ne!(t.run(&["submit", "spira/sp-a"]), 0);
    assert!(!t.lib.has("push "), "{:?}", t.lib.calls.borrow());
    assert!(said(&t).contains("cannot tell"), "{}", said(&t));
}

#[test_id(t6zv40o)]
#[test]
fn a_text_only_tip_lands_by_lint_only_when_matched() {
    let world = |passed| {
        let t = T::new(LandMode::QueueLocal);
        t.git.set("refs/heads/local/main", "b0");
        t.git.set("refs/heads/spira/sp-a", "t1");
        t.git.ancestor("b0", "t1");
        t.git.trees.borrow_mut().insert(
            "t1".into(),
            "4444444444444444444444444444444444444444".into(),
        );
        t.git.stat("local/main", "t1", &[("docs/y.md", 1, 1)]);
        t.lc_row("sp-a", "SUBMITTED", "t1", 1);
        matched(&t, "sp-a", passed);
        t
    };
    for passed in UNMATCHED {
        let t = world(passed);
        t.run(&["submit", "spira/sp-a"]);
        assert_eq!(t.landed_ref().as_deref(), Some("b0"), "{}", said(&t));
        assert!(said(&t).contains("does not land by lint"), "{}", said(&t));
    }
    let t = world(Some("t1"));
    assert_eq!(t.run(&["submit", "spira/sp-a"]), 0, "{}", t.err());
    assert_eq!(t.landed_ref().as_deref(), Some("t1"), "{}", said(&t));
}

#[test_id(tzftni6)]
#[test]
fn the_forge_batch_and_open_batch_admit_no_held_row() {
    let world = |holds: Vec<String>| {
        let t = T::new(LandMode::Queue);
        t.git.set("origin/main", "b0");
        t.git.set("refs/heads/spira/sp-s", "ts");
        *t.git.branches.borrow_mut() = vec![("spira/sp-s".into(), "ts".into())];
        t.lc_row("sp-s", "CERTIFIED", "ts", 1);
        for row in t.lc.rows.borrow_mut().as_mut().unwrap().iter_mut() {
            row.holds = holds.clone();
        }
        t
    };
    for verb in [&["open-batch"][..], &["batch", "open"]] {
        let t = world(vec!["issue-match".into()]);
        t.run(verb);
        assert!(!cut_a_batch(&t), "{verb:?}: {}", said(&t));
        assert!(said(&t).contains("held (issue-match)"), "{}", said(&t));

        let t = world(Vec::new());
        matched(&t, "sp-s", Some("ts"));
        t.run(verb);
        assert!(cut_a_batch(&t), "{verb:?}: {}", said(&t));
    }
}

#[test_id(t6x5sdj)]
#[test]
fn a_staged_member_is_promoted_only_while_its_tip_is_matched() {
    for (passed, promoted) in [(Some("an-earlier-tip"), false), (Some("tb"), true)] {
        let (t, running, staged) = staged_behind_green();
        matched(&t, "sp-b", passed);
        assert_eq!(t.run(&["round", "land", &running]), 0, "{}", t.err());
        for (batch, state) in [(&running, "LANDED"), (&staged, "CI_RUNNING")] {
            t.lc.batch_states
                .borrow_mut()
                .insert(batch.clone(), (state.into(), "9".into()));
        }
        t.run(&["round", "promote"]);
        assert_eq!(t.lc.has("promote "), promoted, "{passed:?}: {}", said(&t));
    }
}

#[test_id(tf1m5gf)]
#[test]
fn a_landing_does_not_move_the_tip_of_an_item_held_for_a_match() {
    let t = waiting_world();
    matched(&t, "sp-a", Some("ta"));
    assert_eq!(t.run(&["rebase-waiting"]), 0, "{}", t.err());
    let calls = t.scripts.calls.borrow().clone();
    assert!(
        !calls.iter().any(|c| c.starts_with("rebase-stale sp-a")),
        "{calls:?}"
    );
    assert!(
        calls.contains(&"rebase-stale sp-b spira".to_string()),
        "{calls:?}"
    );
}
