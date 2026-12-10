use super::kit::*;
use super::*;

#[test_id(tenva87)]
#[test]
fn an_idle_repo_with_a_pool_cuts_a_round_by_fetching_then_assembling_in_merge_order() {
    let mut repo = pooled(&["b1", "b2"]);
    repo.pool[0].deps = vec!["b2".into()];
    let d = observed(&Kept::default(), repo);
    assert_eq!(state_of(&d.carry), State::Assembling);
    assert_eq!(names(&d), [FETCH, ASSEMBLE]);
    assert_eq!(
        (
            leg_asked(&d, FETCH).base.as_str(),
            key_of(&d, FETCH).as_str()
        ),
        ("base0", "repo-a:base0")
    );
    let asked = leg_asked(&d, ASSEMBLE);
    assert_eq!(asked.members, members(&["b1", "b2"]));
    assert_eq!(
        rc(&d.carry).round_key.as_deref(),
        Some(asked.round_key.as_str())
    );
    assert!(asked.onto.is_empty());
}

#[test_id(ton714y)]
#[test]
fn an_idle_repo_with_no_pool_cuts_nothing_and_keeps_no_carry() {
    let d = observed(&Kept::default(), pooled(&[]));
    assert!(d.effects.is_empty(), "{:?}", names(&d));
    assert!(d.carry.carry.repos.is_empty());
    assert!(
        !observed(&Kept::default(), pooled(&["b1"]))
            .effects
            .is_empty(),
        "the same repo with a pool cuts"
    );
}

#[test_id(t7fontz)]
#[test]
fn a_member_with_no_sift_pass_at_its_tip_is_left_out_and_noted() {
    let mut repo = pooled(&["b1", "b2"]);
    repo.pool[0].sifted_tip = Some("older".into());
    let d = observed(&Kept::default(), repo);
    assert_eq!(names(&d), [NOTE_LEFT_OUT, FETCH, ASSEMBLE]);
    assert_eq!(leg_asked(&d, ASSEMBLE).members, members(&["b2"]));
    assert!(leg_asked(&d, NOTE_LEFT_OUT).why.contains("b1"));
}

#[test_id(tn43taf)]
#[test]
fn a_member_blocked_by_an_unlanded_prerequisite_is_not_cut_and_is_recorded_blocked() {
    let mut repo = pooled(&["b1"]);
    repo.pool[0].deps = vec!["dep".into()];
    repo.blockers = vec!["dep".into()];
    let d = observed(&Kept::default(), repo);
    assert!(!names(&d).contains(&ASSEMBLE.to_string()));
    assert_eq!(rc(&d.carry).blocked["b1"], "dep");
    assert!(rc(&d.carry).skip_why.as_deref().unwrap().contains("dep"));
}

#[test_id(t9m85su)]
#[test]
fn the_cut_is_capped_at_the_policys_member_count() {
    let policy = Policy {
        max_members: 2,
        ..Policy::default()
    };
    let d = observed_with(&policy, &Kept::default(), pooled(&["b1", "b2", "b3"]));
    assert_eq!(leg_asked(&d, ASSEMBLE).members.len(), 2);
    assert!(leg_asked(&d, NOTE_LEFT_OUT).why.contains("b3"));
}

#[test_id(t2dgo10)]
#[test]
fn a_stopped_repo_is_held_and_cuts_nothing_until_the_stop_is_lifted() {
    let stopped = Repo {
        stopped: true,
        ..pooled(&["b1"])
    };
    let held = observed(&Kept::default(), stopped);
    assert_eq!(state_of(&held.carry), State::Held);
    assert_eq!(names(&held), [PAUSE_ALARM]);
    assert!(rc(&held.carry).skip_why.is_some());
    let raising = observed(&held.carry, pooled(&["b1"]));
    assert_eq!(
        names(&raising),
        [FETCH, ASSEMBLE],
        "no clear overtakes a raise still unanswered"
    );
    let raised = reply(&held, PAUSE_ALARM, Outcome::Succeeded(String::new()));
    let lifted = observed(&raised.carry, pooled(&["b1"]));
    assert_eq!(state_of(&lifted.carry), State::Assembling);
    assert_eq!(names(&lifted), [FETCH, ASSEMBLE, PAUSE_CLEAR]);
    assert!(rc(&lifted.carry).pause_alarm.is_some());
}

#[test_id(tragj5r)]
#[test]
fn a_standing_stop_is_announced_once_and_a_persons_stop_is_never_announced() {
    let stopped = Repo {
        stopped: true,
        ..pooled(&["b1"])
    };
    let first = observed(&Kept::default(), stopped.clone());
    assert!(leg_asked(&first, PAUSE_ALARM).why.contains(R));
    let again = observed(&first.carry, stopped.clone());
    assert!(again.effects.is_empty(), "{:?}", names(&again));
    let persons = Repo {
        persons_stop: true,
        ..stopped
    };
    let d = observed(&Kept::default(), persons);
    assert!(d.effects.is_empty(), "{:?}", names(&d));
}

#[test_id(t2kq63x)]
#[test]
fn an_alarm_whose_delivery_failed_is_raised_again_on_the_next_tick() {
    let stopped = Repo {
        stopped: true,
        ..pooled(&["b1"])
    };
    let first = observed(&Kept::default(), stopped.clone());
    let undelivered = reply(&first, PAUSE_ALARM, failed("no"));
    assert!(
        rc(&undelivered.carry)
            .pause_alarm
            .as_ref()
            .unwrap()
            .undelivered
    );
    let again = observed(&undelivered.carry, stopped);
    assert_eq!(names(&again), [PAUSE_ALARM]);
    assert!(leg_asked(&again, PAUSE_ALARM).replaces);
}

#[test_id(t9sknfv)]
#[test]
fn a_hand_landings_cut_hold_bars_the_cut() {
    let held = Repo {
        cut_hold: Some("ann (landing by hand) until 5".into()),
        ..pooled(&["b1"])
    };
    let d = observed(&Kept::default(), held);
    assert!(d.effects.is_empty(), "{:?}", names(&d));
    assert_eq!(state_of(&d.carry), State::Held);
    assert!(rc(&d.carry).skip_why.as_deref().unwrap().contains("ann"));
}

#[test_id(tiob2ur)]
#[test]
fn an_operators_hold_pause_bars_the_cut_however_long_it_stands() {
    let held = Repo {
        paused: Some("hold: maintenance".into()),
        paused_since: Some(1),
        ..pooled(&["b1"])
    };
    let d = observed(&Kept::default(), held);
    assert!(d.effects.is_empty(), "{:?}", names(&d));
    assert_eq!(state_of(&d.carry), State::Held);
}

#[test_id(td7bca9)]
#[test]
fn a_red_pause_bars_the_cut_while_the_base_is_unmoved_and_lifts_when_it_moves() {
    let paused = Repo {
        paused: Some("red round".into()),
        paused_since: Some(NOW / 1000 - 10),
        ..pooled(&["b1"])
    };
    let barred = observed(&Kept::default(), paused.clone());
    assert_eq!(names(&barred), [PAUSE_ALARM]);
    assert_eq!(rc(&barred.carry).paused_on.as_deref(), Some("base0"));
    let moved = Repo {
        base_sha: "base1".into(),
        ..paused
    };
    let lifted = observed(&barred.carry, moved);
    assert_eq!(leg_asked(&lifted, PAUSE).bead, "lift");
    assert!(names(&lifted).contains(&ASSEMBLE.to_string()));
    assert_eq!(state_of(&lifted.carry), State::Assembling);
}

#[test_id(tpytcj0)]
#[test]
fn a_red_pause_held_past_its_own_bound_lifts_itself_once() {
    let policy = Policy {
        pause_lift_s: 100,
        ..Policy::default()
    };
    let paused = Repo {
        paused: Some("red round".into()),
        paused_since: Some(NOW / 1000 - 101),
        ..pooled(&["b1"])
    };
    let d = observed_with(&policy, &Kept::default(), paused);
    let lift = leg_asked(&d, PAUSE);
    assert_eq!(lift.bead, "lift");
    assert!(lift.key.contains("expired"));
    assert_eq!(rc(&d.carry).pace.pause_lifts, 1);
    assert!(names(&d).contains(&ASSEMBLE.to_string()));
}

#[test_id(t4y7msg)]
#[test]
fn a_round_key_whose_cut_assembled_nothing_is_not_cut_again_until_the_pool_changes() {
    let held = reply(&round_cut(&["b1"]), ASSEMBLE, ok(&assembled(&[])));
    let same = observed(&held.carry, pooled(&["b1"]));
    assert!(!names(&same).contains(&ASSEMBLE.to_string()));
    assert!(rc(&same.carry).skip_why.is_some());
    let changed = observed(&held.carry, pooled(&["b1", "b2"]));
    assert!(names(&changed).contains(&ASSEMBLE.to_string()));
    assert_eq!(state_of(&changed.carry), State::Assembling);
}

#[test_id(tsmep28)]
#[test]
fn a_driven_round_in_the_queue_bars_a_further_cut_while_max_open_is_one() {
    let open = Round {
        id: "B9".into(),
        members: vec!["x".into()],
        tips: vec!["tx".into()],
        head: "h9".into(),
        driven: true,
        ..Round::default()
    };
    let repo = Repo {
        open_round: Some(open),
        ..pooled(&["b1"])
    };
    let d = observed(&Kept::default(), repo);
    assert!(d.effects.is_empty(), "{:?}", names(&d));
    assert_eq!(state_of(&d.carry), State::Idle);
    assert_eq!(
        names(&observed(&Kept::default(), pooled(&["b1"]))),
        [FETCH, ASSEMBLE],
        "the same pool with no round open is cut"
    );
}

#[test_id(tzq2848)]
#[test]
fn a_second_round_is_cut_onto_the_head_of_the_one_below_when_max_open_allows() {
    let open = Round {
        id: "B1".into(),
        members: vec!["b1".into()],
        tips: vec!["tip-b1".into()],
        head: "h1".into(),
        base: "base0".into(),
        driven: true,
        phase: "opened".into(),
        ..Round::default()
    };
    let repo = Repo {
        open_round: Some(open),
        branch_tips: [("b1".to_string(), "tip-b1".to_string())].into(),
        ..pooled(&["b1", "b2"])
    };
    let mut carry = round_certifying(&["b1"]).carry;
    carry.carry.repos.get_mut(R).unwrap().head = "h1".into();
    let one = observed(&carry, repo.clone());
    assert!(!names(&one).contains(&ASSEMBLE.to_string()));
    let policy = Policy {
        max_open: 2,
        ..Policy::default()
    };
    let two = observed_with(&policy, &carry, repo);
    let asked = leg_asked(&two, ASSEMBLE);
    assert_eq!(asked.members, members(&["b2"]));
    assert_eq!(asked.onto, "h1");
    assert_eq!(asked.below, members(&["b1"]));
    let rounds = rc(&two.carry).rounds();
    assert_eq!(rounds.len(), 2);
    assert_eq!(rounds[1].state, State::Assembling);
}
