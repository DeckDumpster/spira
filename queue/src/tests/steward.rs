//! The steward advises and never blocks: a tip the product brief selects is admitted, moved and
//! landed in every queue land mode with no steward fact read.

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

fn cut(t: &T) -> i32 {
    t.run(&["round", "open", "--members", "sp-a:ta"])
}

#[test_id(t248gnt)]
#[test]
fn the_cut_takes_a_selected_tip_the_steward_never_read() {
    let t = round_world();
    changes(&t, "local/main", "ta", "web/cards.rs");
    assert_eq!(cut(&t), 0, "{}{}", t.out(), t.err());
    assert!(t.lc.has("cut "));
    assert!(t.lc.facts.borrow().is_empty());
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

#[test_id(t3pt1jc)]
#[test]
fn land_local_lands_a_selected_member_the_steward_never_read() {
    let t = round_world();
    changes(&t, "local/main", "ta", "web/cards.rs");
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
    assert!(t.lc.facts.borrow().is_empty());
}

fn push_submit(t: &T) -> i32 {
    t.run(&["submit", "spira/sp-a"])
}

#[test_id(tbo5h9b)]
#[test]
fn push_mode_lands_a_selected_tip_the_steward_never_read() {
    let t = T::new(LandMode::Push);
    t.submitted(&["sp-a"]);
    t.git.set("refs/heads/spira/sp-a", "t1");
    changes(&t, "origin/main", "t1", "web/cards.rs");
    t.git.ancestor("origin/main", "t1");
    assert_eq!(push_submit(&t), 0, "{}", t.err());
    assert!(t.lib.has("push origin spira/sp-a:main"), "{}", t.out());
    assert!(t.lc.facts.borrow().is_empty());
}

#[test_id(tpscu65)]
#[test]
fn a_selected_text_only_tip_lands_by_lint() {
    let t = T::new(LandMode::QueueLocal);
    super::text_branch(&t, &[("docs/y.md", 1, 1)]);
    t.git.files.borrow_mut().insert(
        "t1:.spira/product.md".into(),
        "## Surfaces\n- Docs: served by `docs/y.md`\n".into(),
    );
    assert_eq!(t.run(&["submit", "spira/sp-a"]), 0, "{}", t.err());
    assert_eq!(t.landed_ref().as_deref(), Some("t1"), "{}", t.out());
    assert!(t.lc.facts.borrow().is_empty());
}

#[test_id(tpsmc1j)]
#[test]
fn a_forge_batch_includes_a_selected_member_the_steward_never_read() {
    let t = super::forge_store::forge_world();
    changes(&t, "origin/main", "ta", "web/cards.rs");
    assert_eq!(t.run(&super::forge_store::open_args()), 0, "{}", t.err());
    assert!(t.out().contains("pr=77"), "{}", t.out());
    assert!(t.lc.facts.borrow().is_empty());
}

#[test_id(t23qop4)]
#[test]
fn a_promotion_takes_a_staged_member_the_steward_never_read() {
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
        t.lc.has(&format!("promote {s}")),
        "{:?}",
        t.lc.calls.borrow()
    );
}

#[test_id(tajzq5o)]
#[test]
fn rebase_waiting_moves_a_selected_tip_that_merges() {
    let t = super::rebase::waiting_world();
    changes(&t, "local/main", "tb", "web/cards.rs");
    assert_eq!(t.run(&["rebase-waiting"]), 0, "{}", t.err());
    assert!(
        t.scripts
            .calls
            .borrow()
            .iter()
            .any(|c| c == "rebase-stale sp-b spira"),
        "{:?}",
        t.scripts.calls.borrow()
    );
}
