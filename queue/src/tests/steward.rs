//! The steward's change pass at the queue's admission: a tip the product brief selects lands
//! only with a fits at that tip.

use super::round::round_world;
use super::*;

const BRIEF: &str = "## Surfaces\n- Cards: at `/cards`, served by `web/cards.rs`\n";

/// `tip` carries the brief and changes `path` since it left `base`.
fn changes(t: &T, base: &str, tip: &str, path: &str) {
    t.git
        .files
        .borrow_mut()
        .insert(format!("{tip}:.spira/product.md"), BRIEF.into());
    t.git.stat(base, tip, &[(path, 1, 0)]);
}

fn verdict(t: &T, id: &str, cause: &str) {
    t.lc.facts
        .borrow_mut()
        .push((id.into(), "steward-verdict".into(), cause.into()));
}

fn recorded(t: &T, id: &str, kind: &str) -> Vec<String> {
    t.lc.facts
        .borrow()
        .iter()
        .filter(|(b, k, _)| b == id && k == kind)
        .map(|(.., c)| c.clone())
        .collect()
}

fn cut(t: &T) -> i32 {
    t.run(&["round", "open", "--members", "sp-a:ta"])
}

const ISSUE: &str = "github:o/r#7";

/// `sp-a`'s content row carries `external_ref`.
fn filed_from(t: &T, external_ref: &str) {
    let mut rows = t.bd.rows.borrow_mut();
    if !rows.iter().any(|r| r.id == "sp-a") {
        rows.push(crate::model::BeadRow {
            id: "sp-a".into(),
            ..Default::default()
        });
    }
    for r in rows.iter_mut().filter(|r| r.id == "sp-a") {
        r.external_ref = Some(external_ref.into());
    }
}

#[test_id(tr66il7)]
#[test]
fn an_operator_filed_issues_item_is_cut_unread_and_marked_with_the_issue() {
    let t = round_world();
    changes(&t, "local/main", "ta", "web/cards.rs");
    filed_from(&t, ISSUE);
    assert_eq!(cut(&t), 0, "{}{}", t.out(), t.err());
    assert!(t.lc.has("cut "));
    assert_eq!(
        recorded(&t, "sp-a", "steward-skipped"),
        ["ta local/main github:o/r#7"]
    );
}

#[test_id(tvm3nxe)]
#[test]
fn an_untrusted_issues_item_is_held_on_the_cut() {
    let t = round_world();
    changes(&t, "local/main", "ta", "web/cards.rs");
    filed_from(&t, "github-untrusted:o/r#7");
    assert_ne!(cut(&t), 0);
    assert!(t.out().contains("refused=sp-a kind=steward"), "{}", t.out());
    assert!(recorded(&t, "sp-a", "steward-skipped").is_empty());
}

#[test_id(tfizq7p)]
#[test]
fn a_returned_tip_of_an_operator_filed_issues_item_is_still_held() {
    let t = round_world();
    changes(&t, "local/main", "ta", "web/cards.rs");
    filed_from(&t, ISSUE);
    verdict(&t, "sp-a", "ta return\nby hand");
    assert_ne!(cut(&t), 0);
    assert!(!t.lc.has("cut "));
    assert!(recorded(&t, "sp-a", "steward-skipped").is_empty());
}

#[test_id(tpq2cex)]
#[test]
fn land_local_lands_an_operator_filed_issues_member_with_no_verdict() {
    let t = round_world();
    changes(&t, "local/main", "ta", "web/cards.rs");
    filed_from(&t, ISSUE);
    let tree = t.git.trees.borrow()["merged-ta"].clone();
    let cert = gate::cert::Cert::lint_only("spira", tree, "merged-ta", "sp-a", "x".into(), 0);
    gate::cert::write(&t.s().run.join("verdicts"), &cert).unwrap();
    t.git.ancestor("ta", "merged-ta");
    let land = ["land-local", "--head", "merged-ta", "--members", "sp-a:ta"];
    assert_eq!(t.run(&land), 0, "{}", t.err());
    assert_eq!(
        t.git.get("refs/heads/local/main").as_deref(),
        Some("merged-ta")
    );
    assert_eq!(
        recorded(&t, "sp-a", "steward-skipped"),
        ["ta local/main github:o/r#7"]
    );
}

#[test_id(tv3xgui)]
#[test]
fn push_mode_lands_an_operator_filed_issues_tip_with_no_verdict() {
    let t = T::new(LandMode::Push);
    t.submitted(&["sp-a"]);
    filed_from(&t, ISSUE);
    t.git.set("refs/heads/spira/sp-a", "t1");
    changes(&t, "origin/main", "t1", "web/cards.rs");
    t.git.ancestor("origin/main", "t1");
    assert_eq!(push_submit(&t), 0, "{}", t.err());
    assert!(t.lib.has("push origin spira/sp-a:main"), "{}", t.out());
    assert_eq!(
        recorded(&t, "sp-a", "steward-skipped"),
        ["t1 origin/main github:o/r#7"]
    );
}

#[test_id(tgb26ck)]
#[test]
fn a_forge_batch_includes_an_operator_filed_issues_member_with_no_verdict() {
    let t = super::forge_store::forge_world();
    changes(&t, "origin/main", "ta", "web/cards.rs");
    filed_from(&t, ISSUE);
    assert_eq!(t.run(&super::forge_store::open_args()), 0, "{}", t.err());
    assert!(t.out().contains("pr=77"), "{}", t.out());
    assert_eq!(
        recorded(&t, "sp-a", "steward-skipped"),
        ["ta origin/main github:o/r#7"]
    );
}

#[test_id(tmn60ma)]
#[test]
fn the_cut_leaves_a_selected_tip_until_the_steward_says_fits_at_it() {
    let t = round_world();
    changes(&t, "local/main", "ta", "web/cards.rs");
    assert_ne!(cut(&t), 0);
    assert!(t.out().contains("refused=sp-a kind=steward"), "{}", t.out());
    assert!(!t.lc.has("cut "));
    assert_eq!(recorded(&t, "sp-a", "steward-wanted"), ["ta local/main"]);

    assert_ne!(cut(&t), 0);
    assert_eq!(
        recorded(&t, "sp-a", "steward-wanted").len(),
        1,
        "once a tip"
    );

    verdict(&t, "sp-a", "ta fits");
    assert_eq!(cut(&t), 0, "{}", t.err());
    assert!(t.lc.has("cut "));
}

#[test_id(tjqjgxs)]
#[test]
fn a_verdict_at_an_older_tip_does_not_admit_a_newer_one() {
    let t = round_world();
    changes(&t, "local/main", "ta", "web/cards.rs");
    verdict(&t, "sp-a", "t-older fits");
    assert_ne!(cut(&t), 0);
    assert!(t.out().contains("refused=sp-a kind=steward"), "{}", t.out());
}

#[test_id(tgxmsyz)]
#[test]
fn a_tip_that_touches_nothing_listed_or_has_no_brief_is_cut_as_before() {
    let t = round_world();
    changes(&t, "local/main", "ta", "web/other.rs");
    assert_eq!(cut(&t), 0, "{}", t.err());

    let t = round_world();
    t.git.stat("local/main", "ta", &[("web/cards.rs", 1, 0)]);
    assert_eq!(cut(&t), 0, "{}", t.err());
    assert!(t.lc.facts.borrow().is_empty());
}

#[test_id(tsiqoi7)]
#[test]
fn a_brief_git_cannot_read_admits_nothing() {
    let t = round_world();
    t.git.cannot_say.borrow_mut().insert("brief");
    assert_ne!(cut(&t), 0);
    assert!(t.out().contains("kind=steward"), "{}{}", t.out(), t.err());
    assert!(!t.lc.has("cut "));
}

#[test_id(ti8hl1h)]
#[test]
fn an_express_item_is_cut_unread_and_marked_to_be_read_after_it_lands() {
    let t = round_world();
    changes(&t, "local/main", "ta", "web/cards.rs");
    t.lc.express.borrow_mut().push("sp-a".into());
    assert_eq!(cut(&t), 0, "{}", t.err());
    assert_eq!(
        recorded(&t, "sp-a", "steward-skipped"),
        ["ta local/main express"]
    );
}

#[test_id(t0ef57j)]
#[test]
fn land_local_refuses_a_selected_member_with_no_verdict_and_moves_nothing() {
    let t = round_world();
    changes(&t, "local/main", "ta", "web/cards.rs");
    let tree = t.git.trees.borrow()["merged-ta"].clone();
    let cert = gate::cert::Cert::lint_only("spira", tree, "merged-ta", "sp-a", "x".into(), 0);
    gate::cert::write(&t.s().run.join("verdicts"), &cert).unwrap();
    t.git.ancestor("ta", "merged-ta");
    let land = ["land-local", "--head", "merged-ta", "--members", "sp-a:ta"];
    assert_ne!(t.run(&land), 0);
    assert!(t.err().contains("has no steward fits"), "{}", t.err());
    assert_eq!(t.git.get("refs/heads/local/main").as_deref(), Some("b0"));

    verdict(&t, "sp-a", "ta fits");
    assert_eq!(t.run(&land), 0, "{}", t.err());
    assert_eq!(
        t.git.get("refs/heads/local/main").as_deref(),
        Some("merged-ta")
    );
}

#[test_id(ty2zbfw)]
#[test]
fn a_break_glass_landing_is_not_held_and_is_marked_to_be_read_after_it_lands() {
    let t = round_world();
    changes(&t, "local/main", "ta", "web/cards.rs");
    t.git.ancestor("ta", "merged-ta");
    for (k, v) in [
        ("SPIRA_LAND_UNGATED", "outage"),
        ("SPIRA_LAND_UNGATED_BY", "operator"),
        ("SPIRA_LAND_UNGATED_EVIDENCE", "ta"),
    ] {
        t.env.vars.borrow_mut().insert(k.into(), v.into());
    }
    t.git.set("ta", "ta");
    assert_eq!(
        t.run(&["land-local", "--head", "merged-ta", "--members", "sp-a:ta"]),
        0,
        "{}",
        t.err()
    );
    assert_eq!(
        recorded(&t, "sp-a", "steward-skipped"),
        ["ta local/main hand-land"]
    );
}

fn push_submit(t: &T) -> i32 {
    t.run(&["submit", "spira/sp-a"])
}

#[test_id(t9gyykb)]
#[test]
fn push_mode_does_not_land_a_selected_tip_until_the_steward_says_fits_at_it() {
    let t = T::new(LandMode::Push);
    t.submitted(&["sp-a"]);
    t.git.set("refs/heads/spira/sp-a", "t1");
    changes(&t, "origin/main", "t1", "web/cards.rs");
    assert_eq!(push_submit(&t), 0, "{}", t.err());
    assert!(!t.lib.has("push "), "{:?}", t.lib.calls.borrow());
    assert!(!t.lib.has("bead_close"));
    assert!(t.out().contains("has no steward fits"), "{}", t.out());

    verdict(&t, "sp-a", "t1 fits");
    assert_eq!(push_submit(&t), 0, "{}", t.err());
    assert!(!t.lib.has("push "), "the base moved past the tip");
    assert!(!t.lib.has("rebase "), "{:?}", t.lib.calls.borrow());

    t.git.ancestor("origin/main", "t1");
    assert_eq!(push_submit(&t), 0, "{}", t.err());
    assert!(t.lib.has("push origin spira/sp-a:main"));
    assert!(!t.lib.has("rebase "), "{:?}", t.lib.calls.borrow());
}

#[test_id(t3rd0o6)]
#[test]
fn a_selected_text_only_tip_does_not_land_by_lint() {
    let t = T::new(LandMode::QueueLocal);
    super::text_branch(&t, &[("docs/y.md", 1, 1)]);
    t.git.files.borrow_mut().insert(
        "t1:.spira/product.md".into(),
        "## Surfaces\n- Docs: served by `docs/y.md`\n".into(),
    );
    assert_eq!(t.run(&["submit", "spira/sp-a"]), 0, "{}", t.err());
    assert_eq!(t.landed_ref().as_deref(), Some("b0"));
    assert!(t
        .scripts
        .calls
        .borrow()
        .iter()
        .any(|c| c.starts_with("gate ")));
}

#[test_id(tfsqerl)]
#[test]
fn a_selected_text_only_tip_that_is_express_or_fits_still_lands_by_lint() {
    for express in [true, false] {
        let t = T::new(LandMode::QueueLocal);
        super::text_branch(&t, &[("docs/y.md", 1, 1)]);
        t.git.files.borrow_mut().insert(
            "t1:.spira/product.md".into(),
            "## Surfaces\n- Docs: served by `docs/y.md`\n".into(),
        );
        if express {
            t.lc.express.borrow_mut().push("sp-a".into());
        } else {
            verdict(&t, "sp-a", "t1 fits");
        }
        assert_eq!(t.run(&["submit", "spira/sp-a"]), 0, "{}", t.err());
        assert_eq!(t.landed_ref().as_deref(), Some("t1"), "{}", t.out());
    }
}

#[test_id(tkjvtwc)]
#[test]
fn a_forge_batch_leaves_out_a_selected_member_until_the_steward_says_fits() {
    let t = super::forge_store::forge_world();
    changes(&t, "origin/main", "ta", "web/cards.rs");
    let open = super::forge_store::open_args();
    t.run(&open);
    assert!(
        t.err().contains("has no steward fits") || t.out().contains("has no steward fits"),
        "{}{}",
        t.out(),
        t.err()
    );
    assert!(!t.out().contains("pr=77"), "{}", t.out());

    verdict(&t, "sp-a", "ta fits");
    assert_eq!(t.run(&open), 0, "{}", t.err());
    assert!(t.out().contains("pr=77"), "{}", t.out());
}

#[test_id(tqu35je)]
#[test]
fn a_promotion_refuses_a_staged_member_whose_tip_has_no_fits() {
    let (t, n, s) = super::round::staged_behind_green();
    assert_eq!(t.run(&["round", "stage-test"]), 0, "{}", t.err());
    assert_eq!(t.run(&["round", "land", &n]), 0, "{}", t.err());
    t.lc.batch_states
        .borrow_mut()
        .insert(n, ("LANDED".into(), "9".into()));
    t.lc.batch_states
        .borrow_mut()
        .insert(s.clone(), ("CI_RUNNING".into(), "2".into()));
    changes(&t, "local/main", "tb", "web/cards.rs");
    t.run(&["round", "promote"]);
    assert!(
        !t.lc.has(&format!("promote {s}")),
        "{:?}",
        t.lc.calls.borrow()
    );
}

#[test_id(troewhj)]
#[test]
fn rebase_waiting_leaves_a_selected_tip_that_merges_and_moves_one_that_conflicts() {
    let t = super::rebase::waiting_world();
    changes(&t, "local/main", "tb", "web/cards.rs");
    let rebased = |t: &T| {
        t.scripts
            .calls
            .borrow()
            .iter()
            .any(|c| c == "rebase-stale sp-b spira")
    };
    assert_eq!(t.run(&["rebase-waiting"]), 0, "{}", t.err());
    assert!(!rebased(&t), "{:?}", t.scripts.calls.borrow());

    t.git
        .conflict_with_base
        .borrow_mut()
        .insert("tb".into(), vec!["web/cards.rs".into()]);
    assert_eq!(t.run(&["rebase-waiting"]), 0, "{}", t.err());
    assert!(rebased(&t), "{:?}", t.scripts.calls.borrow());
}

#[test_id(tkied7u)]
#[test]
fn the_cut_takes_a_returned_tip_the_operator_overruled_and_no_other() {
    let t = round_world();
    changes(&t, "local/main", "ta", "web/cards.rs");
    verdict(&t, "sp-a", "ta return\nby hand");
    let overrule = |cause: &str| {
        t.lc.facts
            .borrow_mut()
            .push(("sp-a".into(), "steward-overrule".into(), cause.into()));
    };
    overrule("t-older by=pat authority=own-act ruling=sp-r\nfine");
    assert_ne!(cut(&t), 0);
    assert!(!t.lc.has("cut "));
    overrule("ta by=pat authority=own-act ruling=sp-r\nfine");
    assert_eq!(cut(&t), 0, "{}", t.err());
    assert!(t.lc.has("cut "));
}
