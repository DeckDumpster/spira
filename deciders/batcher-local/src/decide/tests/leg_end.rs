use super::kit::*;
use super::*;
use batcher_pure::attribute::Attribution;
use batcher_pure::core;

#[test_id(tfdmr5d)]
#[test]
fn a_certify_that_ends_green_asks_the_lifecycle_certify_then_the_land() {
    let d = round_landing(&["b1"]);
    assert_eq!(state_of(&d.carry), State::Landing);
    assert_eq!(names(&d), [LC_CERTIFY, LAND]);
    assert_eq!(key_of(&d, LAND), "B1");
}

/// `b1` certifying as `B1` at head `h1`, and `b2` cut, assembled and opened on it as `B2`, its
/// certify leg asked for.
fn stacked() -> Decision<Kept> {
    let policy = Policy {
        max_open: 2,
        ..Policy::default()
    };
    let mut below = round_certifying(&["b1"]).carry;
    below.carry.repos.get_mut(R).unwrap().head = "h1".into();
    let open = Round {
        id: "B1".into(),
        members: vec!["b1".into()],
        tips: vec!["tip-b1".into()],
        head: "h1".into(),
        driven: true,
        phase: "opened".into(),
        ..Round::default()
    };
    let repo = Repo {
        open_round: Some(open),
        ..pooled(&["b1", "b2"])
    };
    let cut = observed_with(&policy, &below, repo);
    let assembled = reply(&cut, ASSEMBLE, ok(&assembled(&["b2"])));
    reply(&assembled, ROUND_OPEN, ok(&named("B2")))
}

#[test_id(t2hzyvb)]
#[test]
fn a_certify_that_ends_green_with_a_round_below_waits_to_land() {
    let stacked = stacked();
    let upper = leg_asked(&stacked, CERTIFY).unit;
    let lower = rc(&stacked.carry).rounds()[0].leg.clone().unwrap();
    let waits = turn(
        ran_heard(&upper, Exit::Code(0), ""),
        &stacked.carry,
        &quiet(),
    );
    assert_eq!(rc(&waits.carry).rounds()[1].state, State::Certified);
    assert!(waits.effects.is_empty(), "{:?}", names(&waits));
    let lower_green = turn(ran_heard(&lower, Exit::Code(0), ""), &waits.carry, &quiet());
    assert_eq!(key_of(&lower_green, LAND), "B1");
    let landed = reply(&lower_green, LAND, Outcome::Succeeded("{}".into()));
    let next = observed(&landed.carry, pooled(&[]));
    assert_eq!(names(&next), [LC_CERTIFY, LAND]);
    assert_eq!(key_of(&next, LAND), "B2");
    assert_eq!(state_of(&next.carry), State::Landing);
}

#[test_id(tklyigm)]
#[test]
fn a_certify_that_ends_red_is_attributed_from_its_own_kept_results() {
    let d = leg_ran(
        &round_certifying(&["b1"]).carry,
        Exit::Code(1),
        "pass red: suite-x",
    );
    assert_eq!(state_of(&d.carry), State::Attributing);
    assert!(rc(&d.carry).attributed);
    let leg = leg_asked(&d, CORPUS);
    assert_eq!(leg.why, ATTRIBUTE);
    assert!(leg.after_certify);
}

#[test_id(t4x3g4r)]
#[test]
fn a_leg_ended_with_a_signal_term_is_stopped_with_no_verdict() {
    let certifying = round_certifying(&["b1"]).carry;
    let d = leg_ran(&certifying, Exit::Signal(SIGTERM), "");
    assert!(d.effects.is_empty(), "{:?}", names(&d));
    assert_eq!(state_of(&d.carry), State::Idle);
    assert!(no_batch(&d.carry));
}

#[test_id(tbi381a)]
#[test]
fn a_leg_lost_with_the_vm_is_certified_again_until_the_limit_then_parked() {
    let mut carry = round_certifying(&["b1"]).carry;
    for n in 1..=LOST_VM_RECERTIFIES {
        let d = leg_ran(&carry, Exit::Code(round_codes::VM_LOST), "");
        assert_eq!(names(&d), [CERTIFY]);
        assert_eq!(rc(&d.carry).lost_vms, n);
        assert_eq!(state_of(&d.carry), State::Certifying);
        carry = d.carry;
    }
    let parked = leg_ran(&carry, Exit::Code(round_codes::VM_LOST), "");
    assert!(!names(&parked).contains(&CERTIFY.to_string()));
    assert_eq!(state_of(&parked.carry), State::Idle);
}

#[test_id(ty0azun)]
#[test]
fn a_vm_that_never_produced_output_is_certified_once_more_then_parked() {
    let carry = round_certifying(&["b1"]).carry;
    let again = leg_ran(&carry, Exit::Code(round_codes::VM_NO_OUTPUT), "");
    assert_eq!(names(&again), [CERTIFY]);
    assert_eq!(rc(&again.carry).no_output_vms, NO_OUTPUT_RECERTIFIES);
    let parked = leg_ran(&again.carry, Exit::Code(round_codes::VM_NO_OUTPUT), "");
    assert!(!names(&parked).contains(&CERTIFY.to_string()));
    assert_eq!(state_of(&parked.carry), State::Idle);
}

#[test_id(t4up4h5)]
#[test]
fn a_certify_refused_as_busy_waits_with_no_leg_and_no_act() {
    let carry = round_certifying(&["b1"]).carry;
    let d = leg_ran(&carry, Exit::Code(round_codes::CERTIFY_BUSY), "");
    assert!(d.effects.is_empty(), "{:?}", names(&d));
    assert!(rc(&d.carry).certify_held);
    assert!(rc(&d.carry).leg.is_none());
    assert_eq!(state_of(&d.carry), State::Certifying);
}

#[test_id(tsve0ve)]
#[test]
fn a_run_that_is_no_carried_leg_changes_nothing() {
    let carry = round_certifying(&["b1"]).carry;
    let heard = |task: &str, key: &str| {
        let ran = UnitRan {
            handle: UnitHandle::of(task, key).unwrap(),
            exit: Exit::Code(0),
            duration_ms: 1,
        };
        Event::Heard {
            tag: UNIT_RAN.into(),
            body: serde_json::to_string(&ran).unwrap(),
        }
    };
    for (task, key) in [(NAME, "some-other-leg"), ("other.task", "x")] {
        let d = turn(heard(task, key), &carry, &quiet());
        assert!(d.effects.is_empty(), "{task} {key}: {:?}", names(&d));
        assert_eq!(d.carry, carry, "{task} {key}");
    }
    let own = rc(&carry).leg.clone().unwrap();
    let d = turn(heard(NAME, &own), &carry, &quiet());
    assert_eq!(
        names(&d),
        [LC_CERTIFY, LAND],
        "the carried leg's run moves the round"
    );
}

#[test_id(td2wdok)]
#[test]
fn a_leg_started_for_an_earlier_head_than_the_store_lists_has_its_result_discarded() {
    let mut carry = round_certifying(&["b1"]).carry;
    let r = carry.carry.repos.get_mut(R).unwrap();
    r.leg_head = "h-old".into();
    r.head = "h-old".into();
    let unit = r.leg.clone().unwrap();
    let listed_at = |head: &str| {
        let mut rows: serde_json::Value = serde_json::from_str(&listed("CI_RUNNING")).unwrap();
        rows[0]["head"] = head.into();
        facts(&rows.to_string(), "[]")
    };
    let green = || ran_heard(&unit, Exit::Code(0), "");
    let moved = turn(green(), &carry, &listed_at("h-new"));
    assert!(moved.effects.is_empty(), "{:?}", names(&moved));
    assert_eq!(moved.carry, carry);
    let same = turn(green(), &carry, &listed_at("h-old"));
    assert_eq!(names(&same), [LC_CERTIFY, LAND]);
}

#[test_id(tmuwtxa)]
#[test]
fn an_attribution_that_lands_survivors_certifies_them_again_on_the_next_free_slot() {
    let said = Attribution::Land {
        members: members(&["b1"]),
        attribution_secs: Some(3),
        mended: false,
        head: "h2".into(),
    }
    .line();
    let d = leg_ran(&round_attributing(&["b1", "b2"]), Exit::Code(0), &said);
    assert!(d.effects.is_empty(), "{:?}", names(&d));
    assert_eq!(state_of(&d.carry), State::Certifying);
    let rc = rc(&d.carry);
    assert!(rc.certify_held);
    assert_eq!(rc.members, members(&["b1"]));
    assert_eq!(rc.certify_head, "h2");
    assert_eq!(rc.round_key, Some(core::round_key(&members(&["b1"]))));
}

#[test_id(tbavuht)]
#[test]
fn an_attribution_that_ejected_every_member_ends_the_round_quietly() {
    let said = Attribution::Land {
        members: vec![],
        attribution_secs: None,
        mended: false,
        head: String::new(),
    }
    .line();
    let d = leg_ran(&round_attributing(&["b1"]), Exit::Code(0), &said);
    assert!(names(&d).iter().all(|n| n == ABANDON), "{:?}", names(&d));
    assert_eq!(state_of(&d.carry), State::Idle);
    assert!(no_batch(&d.carry));
}

#[test_id(tmpiebh)]
#[test]
fn an_attribution_blocked_before_ci_ends_the_round_red_and_pauses_the_repo() {
    let said = Attribution::Blocked("no mender".into()).line();
    let d = leg_ran(&round_attributing(&["b1"]), Exit::Code(0), &said);
    assert!(names(&d).contains(&ABANDON.to_string()));
    let pause = leg_asked(&d, PAUSE);
    assert_eq!(pause.bead, "pause");
    assert!(pause.why.contains("no mender"));
    assert_eq!(state_of(&d.carry), State::Idle);
    assert!(rc(&d.carry).pause_cause.is_some());
}

#[test_id(t3e8ph6)]
#[test]
fn an_attribution_that_flipped_too_many_tests_abandons_uncharged_with_no_pause() {
    let said = Attribution::FlipLimit(vec!["t1".into(), "t2".into()]).line();
    let d = leg_ran(&round_attributing(&["b1"]), Exit::Code(0), &said);
    assert!(leg_asked(&d, ABANDON).why.contains("2 tests"));
    assert!(!names(&d).contains(&PAUSE.to_string()));
    assert_eq!(state_of(&d.carry), State::Idle);
}

#[test_id(tyg2n3s)]
#[test]
fn an_attribution_that_could_not_judge_the_red_abandons_uncharged_and_remembers_the_round() {
    let said = Attribution::Faulted("grader died".into()).line();
    let d = leg_ran(&round_attributing(&["b1"]), Exit::Code(0), &said);
    assert!(names(&d).contains(&ABANDON.to_string()));
    assert!(!names(&d).contains(&PAUSE.to_string()));
    assert_eq!(rc(&d.carry).unjudged.len(), 1);
}

#[test_id(tdbf9zt)]
#[test]
fn an_attribution_that_said_nothing_ends_the_round_red_with_the_leg_text_in_the_pause() {
    let d = leg_ran(&round_attributing(&["b1"]), Exit::Code(2), "last words");
    let pause = leg_asked(&d, PAUSE);
    assert!(
        pause.why.contains("no outcome") && pause.why.contains("last words"),
        "{}",
        pause.why
    );
    assert_eq!(state_of(&d.carry), State::Idle);
}

#[test_id(t5qzjcn)]
#[test]
fn an_attribution_that_found_the_round_abandoned_ends_without_a_verdict() {
    let attributing = round_attributing(&["b1"]);
    assert_eq!(state_of(&attributing), State::Attributing);
    let d = leg_ran(&attributing, Exit::Code(0), &Attribution::Abandoned.line());
    assert!(d.effects.is_empty(), "{:?}", names(&d));
    assert_eq!(state_of(&d.carry), State::Idle);
}

#[test_id(ttbak6l)]
#[test]
fn an_attribution_leg_the_unit_facts_show_exited_waits_for_its_own_unit_ran_and_outcome_line() {
    let carry = round_attributing(&["b1", "b2"]);
    let unit = rc(&carry).leg.clone().expect("an attribution leg");
    let handle = UnitHandle::of(NAME, &unit).unwrap();
    let facts_say_exited = serde_json::to_string(&UnitFacts {
        state: UnitState::Inactive,
        main_pid: None,
        exit: Some(Exit::Code(0)),
        since_ms: None,
    })
    .unwrap();
    let probed = turn(
        answered(
            UNIT_FACTS,
            &serde_json::to_string(&handle).unwrap(),
            Outcome::Succeeded(facts_say_exited),
        ),
        &carry,
        &quiet(),
    );
    assert_eq!(state_of(&probed.carry), State::Attributing);
    assert_eq!(rc(&probed.carry).leg.as_deref(), Some(unit.as_str()));
    let said = Attribution::Land {
        members: members(&["b1"]),
        attribution_secs: Some(3),
        mended: false,
        head: "h2".into(),
    }
    .line();
    let d = turn(
        ran_heard(&unit, Exit::Code(0), &said),
        &probed.carry,
        &quiet(),
    );
    assert_eq!(state_of(&d.carry), State::Certifying);
    assert_eq!(rc(&d.carry).members, members(&["b1"]));
}
