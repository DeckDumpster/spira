use super::kit::*;
use super::*;
use batcher_pure::attribute::Attribution;
use decider::Decision;
use unit_model::Exit;

fn on(base: &str, ids: &[&str]) -> Repo {
    Repo {
        base_sha: base.into(),
        ..pooled(ids)
    }
}

/// `d`'s assemble and open answered: the round `batch` certifying.
fn certifying(d: &Decision<Kept>, batch: &str) -> Kept {
    let asked = leg_asked(d, ASSEMBLE);
    let merged = Assembled {
        merged: asked.members,
        wt: "wt0".into(),
        base: asked.base,
        ..Assembled::default()
    };
    let opened = reply(d, ASSEMBLE, ok(&merged));
    reply(&opened, ROUND_OPEN, ok(&named(batch))).carry
}

/// `d`'s round attributed as unjudged, the decision that abandons it.
fn unjudged(d: &Decision<Kept>, batch: &str) -> Decision<Kept> {
    let attributing = leg_ran(&certifying(d, batch), Exit::Code(1), "").carry;
    let said = Attribution::Faulted("grader died".into()).line();
    leg_ran(&attributing, Exit::Code(0), &said)
}

/// `d`'s round certified green and landed.
fn landed(d: &Decision<Kept>, batch: &str) -> Kept {
    let green = leg_ran(&certifying(d, batch), Exit::Code(0), "");
    reply(&green, LAND, Outcome::Succeeded("{}".into())).carry
}

/// `d`'s round certified green, its land refused.
fn green_unlanded(d: &Decision<Kept>, batch: &str) -> Kept {
    let green = leg_ran(&certifying(d, batch), Exit::Code(0), "");
    reply(&green, LAND, failed("lock busy")).carry
}

/// `d`'s round closed with every member ejected: nothing landed.
fn emptied(d: &Decision<Kept>, batch: &str) -> Kept {
    let attributing = leg_ran(&certifying(d, batch), Exit::Code(1), "").carry;
    let said = Attribution::Emptied("every member ejected".into()).line();
    leg_ran(&attributing, Exit::Code(0), &said).carry
}

/// A round of `ids` cut from a fresh carry on `base0` that ended unjudged.
fn owing(ids: &[&str]) -> Kept {
    unjudged(&observed(&Kept::default(), on("base0", ids)), "B1").carry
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

fn noted(d: &Decision<Kept>) -> BTreeMap<String, String> {
    if !names(d).contains(&NOTE_LEFT_OUT.to_string()) {
        return BTreeMap::new();
    }
    let left: Vec<batcher_pure::cut::LeftOut> =
        serde_json::from_str(&leg_asked(d, NOTE_LEFT_OUT).why).unwrap();
    left.into_iter()
        .map(|l| (l.id.clone(), format!("{} {}", l.tag(), l.line(R))))
        .collect()
}

fn tag_of(d: &Decision<Kept>, id: &str) -> String {
    noted(d)
        .get(id)
        .map(|s| s.split(' ').next().unwrap().to_string())
        .unwrap_or_default()
}

fn alarmed(d: &Decision<Kept>) -> bool {
    names(d).contains(&PAUSE_ALARM.to_string())
}

fn depending(mut repo: Repo, id: &str, on: &str) -> Repo {
    repo.pool.iter_mut().find(|m| m.id == id).unwrap().deps = vec![on.into()];
    repo.blockers = vec![on.into()];
    repo
}

#[test_id(tm2l40y)]
#[test]
fn free_members_are_cut_first_and_the_owing_one_is_told_why() {
    let d = observed(&owing(&["a"]), on("base0", &["a", "b", "c"]));
    assert_eq!(cut_of(&d), ["b", "c"]);
    assert_eq!(tag_of(&d, "a"), "unjudged-solo");
    let line = &noted(&d)["a"];
    assert!(line.contains("B1"), "{line}");
    assert!(line.contains("a green round at this tip, or a new commit"), "{line}");
    assert!(!alarmed(&d), "{:?}", names(&d));
}

#[test_id(t599npl)]
#[test]
fn the_solo_cut_follows_a_free_one_and_the_mark_survives_a_landing() {
    let free = observed(&owing(&["a"]), on("base0", &["a", "b", "c"]));
    let d = observed(&landed(&free, "B2"), on("base1", &["a", "d"]));
    assert_eq!(cut_of(&d), ["a"]);
    assert_eq!(tag_of(&d, "d"), "solo-round");
    assert!(noted(&d)["d"].contains("a alone"), "{:?}", noted(&d));
}

#[test_id(ttwilxl)]
#[test]
fn a_refused_solo_cut_blocks_nothing() {
    let free = observed(&owing(&["a"]), on("base0", &["a", "b", "c"]));
    let d = observed(&emptied(&free, "B2"), on("base0", &["a", "d"]));
    assert_eq!(cut_of(&d), ["d"]);
    assert!(!alarmed(&d), "{:?}", names(&d));
}

#[test_id(tv5wc7w)]
#[test]
fn free_members_that_cannot_be_cut_do_not_hold_back_the_solo_cut() {
    let kept = owing(&["a", "b"]);
    let blocked = observed(&kept, depending(on("base0", &["a", "e"]), "e", "a"));
    assert_eq!(cut_of(&blocked), ["a"]);
    assert_eq!(tag_of(&blocked, "e"), "blocked");
    let mut repo = on("base0", &["a", "e"]);
    repo.pool[1].sifted_tip = None;
    let unsifted = observed(&kept, repo);
    assert_eq!(cut_of(&unsifted), ["a"]);
    assert_eq!(tag_of(&unsifted, "e"), "no-sift");
}

#[test_id(tbs79bt)]
#[test]
fn a_free_member_stacked_on_an_owing_one_is_not_in_the_free_cut() {
    let mut repo = on("base0", &["a", "e", "f"]);
    repo.pool[1].stack = vec!["a:tip-a".into()];
    let d = observed(&owing(&["a"]), repo);
    assert_eq!(cut_of(&d), ["f"]);
    assert_eq!(tag_of(&d, "e"), "stacked-on-barred");
}

#[test_id(t8j65zz)]
#[test]
fn when_neither_side_can_be_cut_the_alarm_offers_the_recut() {
    let pool = || depending(on("base0", &["a", "e"]), "e", "a");
    let d = observed(&owing(&["a"]), pool());
    assert_eq!(cut_of(&d), Vec::<String>::new());
    assert!(alarmed(&d), "{:?}", names(&d));
    let why = leg_asked(&d, PAUSE_ALARM).why;
    assert!(why.contains("batcher recut"), "{why}");
    let mut repo = pool();
    repo.recuts = vec![batcher_pure::pace::Recut {
        batch: "B1".into(),
        by: "concierge".into(),
        reason: "host fixed".into(),
        at: 1,
    }];
    assert_eq!(cut_of(&observed(&d.carry, repo)), ["a"]);
}

#[test_id(tc0mqx2)]
#[test]
fn every_member_of_a_larger_round_is_tried_alone_in_turn() {
    let first = observed(&owing(&["a", "b"]), on("base0", &["a", "b", "c"]));
    assert_eq!(cut_of(&first), ["c"]);
    let second = observed(&landed(&first, "B2"), on("base1", &["a", "b", "d"]));
    assert_eq!(cut_of(&second), ["a"]);
    let third = observed(&landed(&second, "B3"), on("base2", &["b", "d"]));
    assert_eq!(cut_of(&third), ["d"]);
    let fourth = observed(&landed(&third, "B4"), on("base3", &["b"]));
    assert_eq!(cut_of(&fourth), ["b"]);
}

#[test_id(tdo5so6)]
#[test]
fn a_second_unjudged_round_gives_the_free_members_the_turn_again() {
    let of_c = observed(&owing(&["a"]), on("base0", &["a", "c"]));
    assert_eq!(cut_of(&of_c), ["c"]);
    let both = unjudged(&of_c, "B2").carry;
    let d = observed(&both, on("base0", &["a", "c", "d"]));
    assert_eq!(cut_of(&d), ["d"]);
    let next = observed(&landed(&d, "B3"), on("base1", &["a", "c", "e"]));
    assert_eq!(cut_of(&next), ["a"]);
}

#[test_id(twhza09)]
#[test]
fn a_solo_cut_that_opens_no_round_passes_the_turn() {
    let free = observed(&owing(&["a"]), on("base0", &["a", "b"]));
    let solo = observed(&landed(&free, "B2"), on("base1", &["a", "d"]));
    assert_eq!(cut_of(&solo), ["a"]);
    let merged = Assembled {
        merged: members(&["a"]),
        wt: "wt0".into(),
        base: "base1".into(),
        ..Assembled::default()
    };
    let asked = reply(&solo, ASSEMBLE, ok(&merged));
    let refused = reply(&asked, ROUND_OPEN, failed("queue round open refused"));
    let after = observed(&refused.carry, on("base1", &["a", "d"]));
    let after = if cut_of(&after).is_empty() {
        observed(&after.carry, on("base1", &["a", "d"]))
    } else {
        after
    };
    assert_eq!(cut_of(&after), ["d"]);
}

#[test_id(t1ztxhg)]
#[test]
fn a_free_base_fix_goes_ahead_of_the_solo_cut() {
    let free = observed(&owing(&["a"]), on("base0", &["a", "b"]));
    let mut repo = on("base1", &["a", "f"]);
    repo.pool[1].base_fix = true;
    assert_eq!(cut_of(&observed(&landed(&free, "B2"), repo)), ["f"]);
}

#[test_id(tgptynh)]
#[test]
fn a_new_tip_readmits_the_member() {
    let mut repo = on("base0", &["a", "b"]);
    repo.pool[0].tip = "tip-a2".into();
    repo.pool[0].sifted_tip = Some("tip-a2".into());
    let d = observed(&owing(&["a"]), repo);
    assert_eq!(cut_of(&d), ["a", "b"]);
}

#[test_id(tx0ite3)]
#[test]
fn a_green_round_at_the_tip_readmits_the_member() {
    let free = observed(&owing(&["a"]), on("base0", &["a", "c"]));
    let solo = observed(&landed(&free, "B2"), on("base1", &["a"]));
    let kept = green_unlanded(&solo, "B3");
    let d = observed(&kept, on("base1", &["a", "b"]));
    assert_eq!(cut_of(&d), ["a", "b"]);
}

#[test_id(ty9363r)]
#[test]
fn an_absence_from_the_pool_does_not_lift_the_mark() {
    let away = observed(&owing(&["a"]), on("base1", &[]));
    let d = observed(&away.carry, on("base1", &["a", "b"]));
    assert_eq!(cut_of(&d), ["b"]);
}

#[test_id(tycfc8n)]
#[test]
fn a_marked_branch_that_moved_or_is_gone_lifts_the_mark_while_the_member_is_away() {
    for seen in [None, Some("tip-a2".to_string())] {
        let mut repo = on("base1", &[]);
        repo.marked_tips = [("a".to_string(), seen)].into();
        let away = observed(&owing(&["a"]), repo);
        let d = observed(&away.carry, on("base1", &["a", "b"]));
        assert_eq!(cut_of(&d), ["a", "b"]);
    }
    let mut repo = on("base1", &[]);
    repo.marked_tips = [("a".to_string(), Some("tip-a".to_string()))].into();
    let away = observed(&owing(&["a"]), repo);
    let d = observed(&away.carry, on("base1", &["a", "b"]));
    assert_eq!(cut_of(&d), ["b"]);
}
