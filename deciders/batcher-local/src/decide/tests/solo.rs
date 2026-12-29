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

/// `ids` owing after their solo trial went unjudged too: the free members' turn.
fn free_turn(ids: &[&str]) -> Kept {
    let trial = observed(&owing(ids), on("base0s", ids));
    unjudged(&trial, "B1s").carry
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

/// A round of `ids` cut on `base0` that its menders judged the machine's.
fn environmental(ids: &[&str]) -> Decision<Kept> {
    let d = observed(&Kept::default(), on("base0", ids));
    let attributing = leg_ran(&certifying(&d, "B1"), Exit::Code(1), "").carry;
    let said = Attribution::Environment("docker froze".into()).line();
    leg_ran(&attributing, Exit::Code(0), &said)
}

#[test_id(tv2li6t)]
#[test]
fn a_round_judged_environment_owes_no_solo_trial_and_its_members_are_cut_together_again() {
    let ended = environmental(&["a", "b", "c"]);
    let why = leg_asked(&ended, ABANDON).why;
    assert!(!why.contains("solo trial"), "{why}");
    let d = observed(&ended.carry, on("base0", &["a", "b", "c"]));
    assert_eq!(cut_of(&d), ["a", "b", "c"]);
    assert!(!names(&d).contains(&NOTE_LEFT_OUT.to_string()), "{:?}", names(&d));
    assert!(!alarmed(&d), "{:?}", names(&d));
}

#[test_id(txostra)]
#[test]
fn a_round_with_a_red_nobody_judged_still_owes_the_solo_trial_whatever_else_was_judged() {
    let d = observed(&owing(&["a", "b"]), on("base0", &["a", "b", "c"]));
    assert_eq!(cut_of(&d), ["a"]);
    assert_eq!(tag_of(&d, "b"), "unjudged-solo");
    assert_eq!(tag_of(&d, "c"), "solo-round");
}

#[test_id(tm2l40y)]
#[test]
fn the_cut_after_an_unjudged_round_is_the_owing_one_alone_and_the_free_are_told_why() {
    let d = observed(&owing(&["a"]), on("base1", &["a", "b", "c"]));
    assert_eq!(cut_of(&d), ["a"]);
    assert!(noted(&d)["b"].contains("a alone"), "{:?}", noted(&d));
    assert_eq!(tag_of(&d, "c"), "solo-round");
    assert!(!alarmed(&d), "{:?}", names(&d));
}

#[test_id(tf0jg6j)]
#[test]
fn after_an_unjudged_solo_trial_the_free_members_are_cut_and_the_owing_one_is_told_why() {
    let d = observed(&free_turn(&["a"]), on("base0", &["a", "b", "c"]));
    assert_eq!(cut_of(&d), ["b", "c"]);
    assert_eq!(tag_of(&d, "a"), "unjudged-solo");
    let line = &noted(&d)["a"];
    assert!(line.contains("B1s"), "{line}");
    assert!(line.contains("a green round at this tip, or a new commit"), "{line}");
}

#[test_id(t599npl)]
#[test]
fn the_solo_cut_follows_a_free_one_and_the_mark_survives_a_landing() {
    let free = observed(&free_turn(&["a"]), on("base0", &["a", "b", "c"]));
    let d = observed(&landed(&free, "B2"), on("base1", &["a", "d"]));
    assert_eq!(cut_of(&d), ["a"]);
    assert_eq!(tag_of(&d, "d"), "solo-round");
    assert!(noted(&d)["d"].contains("a alone"), "{:?}", noted(&d));
}

#[test_id(ttwilxl)]
#[test]
fn a_refused_solo_cut_blocks_nothing() {
    let free = observed(&free_turn(&["a"]), on("base0", &["a", "b", "c"]));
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
        members: Vec::new(),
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
    assert_eq!(cut_of(&first), ["a"]);
    let second = observed(&landed(&first, "B2"), on("base1", &["b", "c"]));
    assert_eq!(cut_of(&second), ["c"]);
    let third = observed(&landed(&second, "B3"), on("base2", &["b", "d"]));
    assert_eq!(cut_of(&third), ["b"]);
}

#[test_id(tdo5so6)]
#[test]
fn a_second_unjudged_round_does_not_put_the_owed_member_off_again() {
    let of_c = observed(&free_turn(&["a"]), on("base0", &["a", "c"]));
    assert_eq!(cut_of(&of_c), ["c"]);
    let d = observed(&unjudged(&of_c, "B2").carry, on("base1", &["a", "c", "e"]));
    assert_eq!(cut_of(&d), ["a"]);
}

#[test_id(tmk0tkw)]
#[test]
fn an_unjudged_solo_trial_does_not_put_its_member_ahead_of_another_owing_one() {
    let first = observed(&owing(&["a", "b"]), on("base0", &["a", "b"]));
    assert_eq!(cut_of(&first), ["a"]);
    let free = observed(&unjudged(&first, "B2").carry, on("base1", &["a", "b", "c"]));
    assert_eq!(cut_of(&free), ["c"]);
    let d = observed(&landed(&free, "B3"), on("base2", &["a", "b", "e"]));
    assert_eq!(cut_of(&d), ["b"]);
}

#[test_id(twhza09)]
#[test]
fn a_solo_cut_that_opens_no_round_waits_one_free_round_and_yields_to_another_owing_member() {
    for (ids, next) in [(vec!["a"], "a"), (vec!["a", "f"], "f")] {
        let mut pool = ids.clone();
        pool.push("d");
        let solo = observed(&owing(&ids), on("base0f", &pool));
        assert_eq!(cut_of(&solo), ["a"]);
        let merged = Assembled {
            merged: members(&["a"]),
            wt: "wt0".into(),
            base: "base0f".into(),
            ..Assembled::default()
        };
        let asked = reply(&solo, ASSEMBLE, ok(&merged));
        let refused = reply(&asked, ROUND_OPEN, failed("queue round open refused"));
        let mut free = observed(&refused.carry, on("base1", &pool));
        if cut_of(&free).is_empty() {
            free = observed(&free.carry, on("base1", &pool));
        }
        assert_eq!(cut_of(&free), ["d"]);
        let d = observed(&landed(&free, "B3"), on("base2", &pool));
        assert_eq!(cut_of(&d), [next]);
    }
}

#[test_id(t1ztxhg)]
#[test]
fn a_free_base_fix_goes_ahead_of_the_solo_cut() {
    let mut repo = on("base1", &["a", "f"]);
    repo.pool[1].base_fix = true;
    assert_eq!(cut_of(&observed(&owing(&["a"]), repo)), ["f"]);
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
fn a_green_round_at_the_tip_lifts_the_mark_and_cuts_the_member_alone_until_it_lands() {
    let free = observed(&free_turn(&["a"]), on("base0", &["a", "c"]));
    let solo = observed(&landed(&free, "B2"), on("base1", &["a"]));
    let kept = green_unlanded(&solo, "B3");
    assert!(rc(&kept).owing.is_empty());
    let d = observed(&kept, on("base1", &["a", "b"]));
    assert_eq!(cut_of(&d), ["a"]);
}

#[test_id(ty9363r)]
#[test]
fn an_absence_from_the_pool_does_not_lift_the_mark() {
    let away = observed(&owing(&["a"]), on("base1", &[]));
    let d = observed(&away.carry, on("base1", &["a", "b"]));
    assert_eq!(cut_of(&d), ["a"]);
    assert_eq!(tag_of(&d, "b"), "solo-round");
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
    assert_eq!(cut_of(&d), ["a"]);
    assert_eq!(tag_of(&d, "b"), "solo-round");
}

#[test_id(tdyshw7)]
#[test]
fn free_members_whose_own_cut_is_held_are_not_told_the_next_cut_takes_them() {
    let free = observed(&free_turn(&["a"]), on("base0", &["a", "c"]));
    let merged_nothing = Assembled {
        wt: "wt0".into(),
        base: "base0".into(),
        ..Assembled::default()
    };
    let held = reply(&free, ASSEMBLE, ok(&merged_nothing));
    let d = observed(&held.carry, on("base1", &["a", "c"]));
    assert_eq!(cut_of(&d), ["a"]);
    let held_on_this_base = observed(&held.carry, on("base0", &["a", "c"]));
    assert_eq!(tag_of(&held_on_this_base, "c"), "");
}

/// `a` owing, a free round of `c` certifying at head `h1`, and `a` cut alone on top of it.
fn stacked_solo() -> Decision<Kept> {
    let policy = Policy {
        max_open: 2,
        ..Policy::default()
    };
    let free = observed(&free_turn(&["a"]), on("base0", &["a", "c"]));
    let mut below = certifying(&free, "B2");
    below.carry.repos.get_mut(R).unwrap().head = "h1".into();
    let repo = Repo {
        open_round: Some(listed_round("B2", "c", "h1", "opened")),
        ..on("base0", &["a", "c"])
    };
    let solo = observed_with(&policy, &below, repo);
    assert_eq!(cut_of(&solo), ["a"]);
    solo
}

fn listed_round(id: &str, member: &str, head: &str, phase: &str) -> Round {
    Round {
        id: id.into(),
        members: vec![member.into()],
        tips: vec![format!("tip-{member}")],
        head: head.into(),
        base: "base0".into(),
        worktree: "wt0".into(),
        phase: phase.into(),
        driven: true,
        ..Round::default()
    }
}

#[test_id(t5v6nbn)]
#[test]
fn a_solo_round_held_green_over_a_round_below_readmits_its_member() {
    let kept = certifying(&stacked_solo(), "B3");
    assert!(!rc(&kept).owing.is_empty());
    let unit = rc(&kept).rounds()[1].leg.clone().unwrap();
    let green = turn(ran_heard(&unit, Exit::Code(0), ""), &kept, &quiet());
    assert_eq!(rc(&green.carry).rounds()[1].state, State::Certified);
    assert!(rc(&green.carry).owing.is_empty());
}

#[test_id(tw3yxod)]
#[test]
fn a_solo_round_the_queue_lists_green_readmits_its_member() {
    let free = observed(&free_turn(&["a"]), on("base0", &["a", "c"]));
    let solo = observed(&landed(&free, "B2"), on("base1", &["a"]));
    let kept = certifying(&solo, "B3");
    let repo = Repo {
        open_round: Some(listed_round("B3", "a", "h3", "green")),
        ..on("base1", &["a"])
    };
    let d = observed(&kept, repo);
    assert_eq!(state_of(&d.carry), State::Landing);
    assert!(rc(&d.carry).owing.is_empty());
}

#[test_id(tnzxnpg)]
#[test]
fn a_stacked_solo_round_the_queue_lists_green_readmits_its_member() {
    let policy = Policy {
        max_open: 2,
        ..Policy::default()
    };
    let kept = certifying(&stacked_solo(), "B3");
    let repo = Repo {
        open_round: Some(listed_round("B2", "c", "h1", "opened")),
        open_above: vec![listed_round("B3", "a", "h3", "green")],
        ..on("base0", &["a", "c"])
    };
    let d = observed_with(&policy, &kept, repo);
    assert_eq!(rc(&d.carry).rounds()[1].state, State::Certified);
    assert!(rc(&d.carry).owing.is_empty());
}

#[test_id(tmqorfz)]
#[test]
fn an_adopted_green_round_at_the_tip_readmits_its_member() {
    let repo = Repo {
        open_round: Some(Round {
            driven: false,
            age_secs: UNDRIVEN_GRACE_S,
            ..listed_round("B9", "a", "h9", "green")
        }),
        ..on("base0", &["a"])
    };
    let kept = owing(&["a"]);
    assert!(!rc(&kept).owing.is_empty());
    let d = observed(&kept, repo);
    assert_eq!(state_of(&d.carry), State::Landing);
    assert!(rc(&d.carry).owing.is_empty());
}

#[test_id(t1j2ofn)]
#[test]
fn a_member_marked_again_keeps_the_time_it_was_first_owed() {
    let first = owing(&["a"]);
    let since = rc(&first).owing[0].since_ms;
    let mut later = observed(&first, on("base1", &["a"]));
    later.carry.carry.repos.get_mut(R).unwrap().owing[0].since_ms = since - 1;
    let again = unjudged(&later, "B2").carry;
    assert_eq!(rc(&again).owing[0].round, "B2");
    assert_eq!(rc(&again).owing[0].since_ms, since - 1);
}
