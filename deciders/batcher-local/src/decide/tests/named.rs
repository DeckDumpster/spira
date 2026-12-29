use super::kit::*;
use super::*;
use batcher_pure::{cut, pace};
use decider::Decision;
use unit_model::Exit;

fn on(base: &str, ids: &[&str]) -> Repo {
    Repo {
        base_sha: base.into(),
        ..pooled(ids)
    }
}

/// `d`'s cut assembled, opened as `batch`, and its pass ended `exit`.
fn passed(d: &Decision<Kept>, batch: &str, exit: i32) -> Decision<Kept> {
    let asked = leg_asked(d, ASSEMBLE);
    let merged = Assembled {
        merged: asked.members,
        wt: "wt0".into(),
        base: asked.base,
        ..Assembled::default()
    };
    let opened = reply(d, ASSEMBLE, ok(&merged));
    let certifying = reply(&opened, ROUND_OPEN, ok(&named(batch))).carry;
    leg_ran(&certifying, Exit::Code(exit), "")
}

/// `a` and `b` passed as `B1`, which then left the queue without landing.
fn proven() -> Kept {
    let green = passed(
        &observed(&Kept::default(), on("base0", &["a", "b"])),
        "B1",
        0,
    );
    reply(&green, LAND, failed("refused: dirty")).carry
}

fn cut_of(d: &Decision<Kept>) -> Vec<String> {
    if !names(d).contains(&ASSEMBLE.to_string()) {
        return vec![];
    }
    leg_asked(d, ASSEMBLE)
        .members
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

fn recut(members: &[(&str, &str)]) -> pace::Recut {
    pace::Recut {
        batch: "B1".into(),
        members: members
            .iter()
            .map(|(i, t)| (i.to_string(), t.to_string()))
            .collect(),
        by: "concierge".into(),
        reason: "host fixed".into(),
        at: 1,
    }
}

#[test_id(tkj4o6b)]
#[test]
fn proven_members_are_cut_alone_and_the_others_follow_their_landing() {
    let pool = ["a", "b", "c", "d"];
    let alone = observed(&proven(), on("base1", &pool));
    assert_eq!(cut_of(&alone), ["a", "b"]);
    let green = passed(&alone, "B2", 0);
    let landed = reply(&green, LAND, Outcome::Succeeded("{}".into())).carry;
    assert!(rc(&landed).proven.is_empty());
    let next = observed(&landed, on("base2", &["c", "d"]));
    assert_eq!(cut_of(&next), ["c", "d"]);
}

#[test_id(tkj4o6c)]
#[test]
fn a_member_whose_tip_moved_is_proven_no_longer() {
    let mut repo = on("base1", &["a", "b", "c"]);
    repo.pool[0].tip = "tip-a2".into();
    repo.pool[0].sifted_tip = Some("tip-a2".into());
    assert_eq!(cut_of(&observed(&proven(), repo)), ["b"]);
}

#[test_id(tkj4o6d)]
#[test]
fn a_red_pass_proves_nothing() {
    let alone = observed(&proven(), on("base1", &["a", "b", "c"]));
    let red = passed(&alone, "B2", 1);
    assert!(rc(&red.carry).proven.is_empty());
}

#[test_id(tkj4o6e)]
#[test]
fn a_recut_takes_the_named_members_once_and_no_others() {
    let mut repo = on("base1", &["a", "b", "c"]);
    repo.recuts = vec![recut(&[("c", "tip-c"), ("a", "tip-a")])];
    let d = observed(&Kept::default(), repo.clone());
    let mut got = cut_of(&d);
    got.sort();
    assert_eq!(got, ["a", "c"]);
    let green = passed(&d, "B2", 0);
    let landed = reply(&green, LAND, Outcome::Succeeded("{}".into())).carry;
    assert_eq!(rc(&landed).recut_done, [recut_key(&repo.recuts[0])]);
}

#[test_id(tkj4o6f)]
#[test]
fn a_recut_that_cannot_take_every_member_cuts_nothing_and_says_why() {
    let mut repo = on("base1", &["a", "b"]);
    repo.recuts = vec![recut(&[("a", "tip-a"), ("g", "tip-g")])];
    repo.left_out = vec![cut::LeftOut {
        id: "g".into(),
        tip: "tip-g".into(),
        cause: cut::Cause::GateUnjudged {
            paths: vec!["gate.steps".into()],
        },
    }];
    let d = observed(&Kept::default(), repo.clone());
    assert!(cut_of(&d).is_empty());
    let why = rc(&d.carry).skip_why.clone().unwrap();
    assert!(why.contains("g: it changes files its gate owns (gate.steps)"), "{why}");
    let next = observed(&d.carry, repo);
    assert_eq!(cut_of(&next), ["a", "b"], "said once, then the usual cut");
}

/// `d`'s assemble answered with only `merged` having merged.
fn merged_only(d: &Decision<Kept>, merged: &[&str]) -> Decision<Kept> {
    let asked = leg_asked(d, ASSEMBLE);
    let said = Assembled {
        merged: asked
            .members
            .into_iter()
            .filter(|(id, _)| merged.contains(&id.as_str()))
            .collect(),
        wt: "wt0".into(),
        base: asked.base,
        ..Assembled::default()
    };
    reply(d, ASSEMBLE, ok(&said))
}

#[test_id(tkj4o6m)]
#[test]
fn a_recut_whose_members_do_not_all_merge_opens_nothing_and_is_spent() {
    for merged in [&["a"][..], &[]] {
        let mut repo = on("base1", &["a", "b", "c"]);
        repo.recuts = vec![recut(&[("a", "tip-a"), ("b", "tip-b")])];
        let d = merged_only(&observed(&Kept::default(), repo.clone()), merged);
        assert!(!names(&d).contains(&ROUND_OPEN.to_string()), "{merged:?}");
        let why = rc(&d.carry).skip_why.clone().unwrap();
        assert!(why.contains("did not merge"), "{why}");
        assert_eq!(cut_of(&observed(&d.carry, repo)), ["a", "b", "c"]);
    }
}

#[test_id(tkj4o6n)]
#[test]
fn proven_members_held_together_go_back_to_the_usual_cut() {
    let mut carry = proven();
    carry
        .carry
        .repos
        .get_mut(R)
        .unwrap()
        .held_keys
        .push(batcher_pure::core::round_key(&leg_members(&["a", "b"])));
    let d = observed(&carry, on("base1", &["a", "b", "c"]));
    assert!(rc(&d.carry).proven.is_empty());
    assert_eq!(cut_of(&d), ["a", "b", "c"]);
}

fn leg_members(ids: &[&str]) -> Vec<(String, String)> {
    ids.iter()
        .map(|i| (i.to_string(), format!("tip-{i}")))
        .collect()
}
