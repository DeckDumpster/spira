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

const BACKEND_DOWN: &str = "ROUND-FAULT: FAULT phase=image rc=2: round-vm: CONTAINER-BACKEND: container backend podman: the daemon does not answer ()";

fn only_certify_again(d: &Decision<Kept>) {
    assert_eq!(names(d), [CERTIFY]);
    assert!(rc(&d.carry).unjudged.is_empty());
    assert!(!names(d).contains(&ABANDON.to_string()));
    assert!(!names(d).contains(&PAUSE_ALARM.to_string()));
}

#[test_id(tl9hs3e)]
#[test]
fn a_certify_that_faulted_in_its_setup_is_certified_again_with_no_recut_then_parked_open_as_infra() {
    let carry = round_certifying(&["b1"]).carry;
    let said = format!("fault=setup-fault\n{BACKEND_DOWN}\n");
    let again = leg_ran(&carry, Exit::Code(round_codes::SETUP_FAULT), &said);
    only_certify_again(&again);
    assert_eq!(rc(&again.carry).setup_faults, SETUP_FAULT_RECERTIFIES);
    assert_eq!(state_of(&again.carry), State::Certifying);
    let parked = leg_ran(&again.carry, Exit::Code(round_codes::SETUP_FAULT), &said);
    assert!(!names(&parked).contains(&CERTIFY.to_string()));
    assert!(!names(&parked).contains(&ABANDON.to_string()), "{:?}", names(&parked));
    assert!(!names(&parked).contains(&PAUSE_ALARM.to_string()), "{:?}", names(&parked));
    assert!(rc(&parked.carry).unjudged.is_empty());
    assert_eq!(state_of(&parked.carry), State::Idle);
}

#[test_id(tn4cw8y)]
#[test]
fn the_text_of_a_round_parked_on_a_setup_fault_quotes_the_round_fault_line_whole() {
    let text = setup_fault_parked(BACKEND_DOWN, "B1", 2);
    assert!(text.starts_with(BACKEND_DOWN), "{text}");
    assert!(!text.contains("its mender gave no answer"), "{text}");
}

#[test_id(tpb2x7k)]
#[test]
fn an_attribution_that_found_a_setup_fault_certifies_again_and_remembers_no_identity() {
    let said = Attribution::SetupFault(BACKEND_DOWN.into()).line();
    let attributing = round_attributing(&["b1"]);
    let again = leg_ran(&attributing, Exit::Code(0), &said);
    only_certify_again(&again);
    assert_eq!(state_of(&again.carry), State::Certifying);
    let parked = leg_ran(&again.carry, Exit::Code(round_codes::SETUP_FAULT), BACKEND_DOWN);
    assert!(!names(&parked).contains(&CERTIFY.to_string()));
    assert!(rc(&parked.carry).unjudged.is_empty());
    assert_eq!(state_of(&parked.carry), State::Idle);
}

#[test_id(tmf7nb4)]
#[test]
fn a_certify_the_machine_left_unjudged_is_not_attributed_and_its_identity_stays_cuttable() {
    let carry = round_certifying(&["b1"]).carry;
    let parked = leg_ran(&carry, Exit::Code(round_codes::FAULT), "fault=infra-fault\n");
    assert_eq!(names(&parked), [KEEP_CERTIFY_OUTPUT]);
    assert!(rc(&parked.carry).unjudged.is_empty());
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

const REFUSAL: &str = "eject of b1 from B1 refused: queue round eject exited 1: --suites names gate";

#[test_id(t7m3si3)]
#[test]
fn a_pause_for_a_refused_eject_leads_with_the_refusal_and_calls_no_suite_red() {
    let said = Attribution::EjectRefused(REFUSAL.into()).line();
    let d = leg_ran(&round_attributing(&["b1"]), Exit::Code(0), &said);
    assert!(names(&d).contains(&ABANDON.to_string()));
    let why = leg_asked(&d, PAUSE).why;
    assert!(why.starts_with(REFUSAL), "{why}");
    assert!(!why.contains("local corpus red"), "{why}");
    assert_eq!(state_of(&d.carry), State::Idle);
}

#[test_id(t4m4zpj)]
#[test]
fn a_certify_red_does_not_go_in_front_of_a_refused_eject_in_the_pause() {
    let red = leg_ran(&round_certifying(&["b1"]).carry, Exit::Code(1), "red-reason=unit-tests");
    let said = Attribution::EjectRefused(REFUSAL.into()).line();
    let why = leg_asked(&leg_ran(&red.carry, Exit::Code(0), &said), PAUSE).why;
    assert!(why.starts_with(REFUSAL), "{why}");
    assert!(why.ends_with("certify red in unit-tests"), "{why}");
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
    let pair = leg_ran(&round_attributing(&["b1", "b2"]), Exit::Code(0), &said);
    let why = leg_asked(&pair, ABANDON).why;
    for named in ["b1 at tip-b1", "b2 at tip-b2", "solo trial", "a green round at this tip, or a new commit"] {
        assert!(why.contains(named), "{why}");
    }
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

fn red_round() -> Round {
    Round {
        phase: "attributing".into(),
        red: true,
        ..super::undriven::undriven_round(500)
    }
}

fn red_listed(round: Round, paused: Option<u64>) -> Repo {
    Repo {
        open_round: Some(round),
        paused: paused.map(|_| "round B7: no outcome".to_string()),
        paused_since: paused,
        ..pooled(&[])
    }
}

fn pauses(d: &Decision<Kept>) -> usize {
    asked(d, PAUSE)
}

fn asked(d: &Decision<Kept>, effect: &str) -> usize {
    names(d).iter().filter(|n| *n == effect).count()
}

/// A red undriven round attributed and ended with no outcome: the carry after its end, and the pauses written.
fn ended_with_no_outcome() -> (Kept, usize) {
    let adopted = observed(&Kept::default(), red_listed(red_round(), None));
    assert_eq!(leg_asked(&adopted, CORPUS).why, ATTRIBUTE);
    let ended = leg_ran(&adopted.carry, Exit::Code(0), "");
    assert_eq!(pauses(&ended), 1);
    (ended.carry, 1)
}

#[test_id(tsmccu6)]
#[test]
fn an_attribution_that_ended_with_no_outcome_is_not_attributed_again_on_the_same_inputs() {
    let (mut carry, mut written) = ended_with_no_outcome();
    let mut alarms = 0;
    for _ in 0..3 {
        let d = observed(&carry, red_listed(red_round(), Some(NOW / 1000)));
        assert!(!names(&d).contains(&CORPUS.to_string()), "{:?}", names(&d));
        written += pauses(&d);
        alarms += asked(&d, PAUSE_ALARM);
        assert_eq!(rc(&d.carry).pace.pause_lifts, 0);
        carry = d.carry;
    }
    assert_eq!(written, 1);
    assert_eq!(alarms, 1);
}

#[test_id(tbsfx3s)]
#[test]
fn a_pause_lift_admits_one_more_attribution_whose_own_no_outcome_pauses_once_more() {
    let (mut carry, _) = ended_with_no_outcome();
    let paused = observed(&carry, red_listed(red_round(), Some(NOW / 1000)));
    carry = paused.carry;
    let lifted = observed(&carry, red_listed(red_round(), None));
    assert_eq!(leg_asked(&lifted, CORPUS).why, ATTRIBUTE);
    let ended = leg_ran(&lifted.carry, Exit::Code(0), "");
    assert_eq!(pauses(&ended), 1);
    let mut carry = ended.carry;
    let mut alarms = 0;
    for _ in 0..3 {
        let d = observed(&carry, red_listed(red_round(), Some(NOW / 1000 + 5)));
        assert!(!names(&d).contains(&CORPUS.to_string()), "{:?}", names(&d));
        assert_eq!(pauses(&d), 0);
        alarms += asked(&d, PAUSE_ALARM);
        carry = d.carry;
    }
    assert_eq!(alarms, 1);
}

#[test_id(t7m2wkp)]
#[test]
fn a_moved_round_head_admits_one_more_attribution() {
    let (carry, _) = ended_with_no_outcome();
    let moved = Round {
        head: "h8".into(),
        ..red_round()
    };
    let d = observed(&carry, red_listed(moved, Some(NOW / 1000)));
    assert_eq!(leg_asked(&d, CORPUS).why, ATTRIBUTE);
}

#[test_id(txq5n9d)]
#[test]
fn changed_members_admit_one_more_attribution() {
    let (carry, _) = ended_with_no_outcome();
    let changed = Round {
        members: vec!["b1".into(), "b2".into()],
        tips: vec!["tip-b1".into(), "tip-b2".into()],
        ..red_round()
    };
    let d = observed(&carry, red_listed(changed, Some(NOW / 1000)));
    assert_eq!(leg_asked(&d, CORPUS).why, ATTRIBUTE);
}

#[test_id(twugyae)]
#[test]
fn a_refused_round_left_standing_past_the_orphan_wait_and_the_pause_bound_is_not_redriven() {
    let policy = Policy::default();
    let (mut carry, _) = ended_with_no_outcome();
    let since = NOW / 1000;
    let (mut written, mut abandons) = (0, 0);
    for (step, paused) in [
        (0, Some(since)),
        (1, Some(since)),
        (2, Some(since)),
        (3, None),
    ] {
        let at = NOW + step * policy.orphan_wait_s * 1000;
        let d = observed_at(&policy, &carry, red_listed(red_round(), paused), at);
        for refused in [CORPUS, REDRIVE] {
            assert!(
                !names(&d).contains(&refused.to_string()),
                "step {step}: {:?}",
                names(&d)
            );
        }
        if step < 2 {
            assert_eq!(asked(&d, ABANDON), 0, "step {step}: {:?}", names(&d));
        }
        written += pauses(&d);
        abandons += asked(&d, ABANDON);
        carry = d.carry;
    }
    assert_eq!(written, 1, "only the machine's own lift past its bound");
    assert_eq!(
        abandons, 1,
        "the lifted round abandoned once, so the lift cuts"
    );
}

#[test_id(tp1v7ub)]
#[test]
fn a_refused_round_whose_pause_the_machine_lifted_is_abandoned_uncharged_and_not_attributed() {
    let (carry, _) = ended_with_no_outcome();
    let late = NOW / 1000 - 1000;
    let lifting = observed(&carry, red_listed(red_round(), Some(late)));
    assert_eq!(pauses(&lifting), 1, "the lift itself");
    assert!(!names(&lifting).contains(&CORPUS.to_string()));
    let abandon = leg_asked(&lifting, ABANDON);
    assert_eq!(
        (abandon.batch.as_str(), abandon.bead.as_str()),
        ("B7", NO_DRIVER)
    );
    let mut carry = lifting.carry;
    for _ in 0..2 {
        let mut repo = red_listed(red_round(), None);
        repo.in_flight = Some(vec![ABANDON.to_string()]);
        let d = observed(&carry, repo);
        for refused in [CORPUS, PAUSE, ABANDON] {
            assert!(!names(&d).contains(&refused.to_string()), "{:?}", names(&d));
        }
        carry = d.carry;
    }
}

#[test_id(thrsev4)]
#[test]
fn a_round_this_task_cut_whose_attribution_ended_with_no_outcome_is_refused_once_adopted() {
    let attributing = round_attributing(&["b1"]);
    let unit = rc(&attributing).leg.clone().expect("an attribution leg");
    let store = facts(&super::listed("CI_RUNNING"), "[]");
    let ended = turn(ran_heard(&unit, Exit::Code(0), ""), &attributing, &store);
    assert_eq!(pauses(&ended), 1);
    let as_listed = Round {
        id: "B1".into(),
        head: "head0".into(),
        ..red_round()
    };
    let mut carry = ended.carry;
    for _ in 0..3 {
        let d = observed(&carry, red_listed(as_listed.clone(), Some(NOW / 1000)));
        assert!(!names(&d).contains(&CORPUS.to_string()), "{:?}", names(&d));
        assert_eq!(pauses(&d), 0);
        carry = d.carry;
    }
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

fn mended_land() -> String {
    Attribution::Land {
        members: members(&["b1"]),
        attribution_secs: Some(3),
        mended: true,
        head: "h-mended".into(),
    }
    .line()
}

fn assert_recertifies_at_the_mended_head(d: &Decision<Kept>) {
    assert_eq!(state_of(&d.carry), State::Certifying);
    assert!(!names(d).contains(&PAUSE.to_string()), "{:?}", names(d));
    assert!(!names(d).contains(&PAUSE_ALARM.to_string()), "{:?}", names(d));
    let rc = rc(&d.carry);
    assert_eq!(rc.certify_head, "h-mended");
    assert!(rc.no_outcome.is_empty(), "{:?}", rc.no_outcome);
    let next = observed(&d.carry, pooled(&["b1"]));
    assert!(names(&next).contains(&CERTIFY.to_string()), "{:?}", names(&next));
    assert_eq!(leg_asked(&next, CERTIFY).head, "h-mended");
    assert_eq!(pauses(&next), 0);
}

#[test_id(tajjyht)]
#[test]
fn a_mended_attribution_whose_unit_ran_arrives_first_certifies_at_the_mended_head() {
    let carry = round_attributing(&["b1", "b2"]);
    let d = leg_ran(&carry, Exit::Code(0), &mended_land());
    assert_recertifies_at_the_mended_head(&d);
}

#[test_id(tff3708)]
#[test]
fn a_mended_attribution_whose_unit_facts_arrive_first_certifies_at_the_mended_head() {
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
    let d = turn(
        ran_heard(&unit, Exit::Code(0), &mended_land()),
        &probed.carry,
        &quiet(),
    );
    assert_recertifies_at_the_mended_head(&d);
}

fn recorded(record: RedRecord, ids: &[&str]) -> Round {
    Round {
        members: ids.iter().map(|i| i.to_string()).collect(),
        tips: ids.iter().map(|i| format!("tip-{i}")).collect(),
        red_record: Some(record),
        ..red_round()
    }
}

fn attributed_with_no_outcome(round: Round) -> Decision<Kept> {
    let adopted = observed(&Kept::default(), red_listed(round.clone(), None));
    assert_eq!(leg_asked(&adopted, CORPUS).why, ATTRIBUTE);
    let ended = leg_ran(&adopted.carry, Exit::Code(0), "");
    observed(&ended.carry, red_listed(round, None))
}

fn e0061(tied: &[(&str, &str)]) -> BuildTie {
    BuildTie {
        error: "error[E0061]: this function takes 3 arguments but 2 were supplied at deciders/intake-filings/src/lib.rs:180".into(),
        note: "task-kernel/src/decide.rs:42".into(),
        tied: tied.iter().map(|(m, l)| (m.to_string(), l.to_string())).collect(),
    }
}

const MIN_GAP: &str = "+pub fn min_gap_ms(a: u64, b: u64) -> u64 {";

#[test_id(tntgi70)]
#[test]
fn a_one_member_red_round_whose_attribution_ended_with_no_outcome_ejects_its_member_and_pauses_nothing() {
    let record = RedRecord {
        evidence: "unit-tests failed: tm688r1, tkpcut1".into(),
        suites: vec!["unit-tests".into()],
        build: vec![],
        reruns: vec![],
    };
    let d = attributed_with_no_outcome(recorded(record, &["b1"]));
    let eject = leg_asked(&d, EJECT);
    let held = eject.held.expect("the eject carries its reason");
    assert_eq!(held.id, "b1");
    assert!(held.reason.contains("tm688r1") && held.reason.contains("only change"), "{}", held.reason);
    assert_eq!(held.csv, "unit-tests");
    assert_eq!(asked(&d, PAUSE), 0);
}

#[test_id(tqxn4su)]
#[test]
fn a_build_red_tied_to_one_members_changed_definition_ejects_that_member_and_certifies_the_rest() {
    let record = RedRecord {
        evidence: "error[E0061]".into(),
        suites: vec!["workspace-build".into()],
        build: vec![e0061(&[("b2", MIN_GAP)]); 3],
        reruns: vec![],
    };
    let round = recorded(record, &["b1", "b2", "b3"]);
    let d = attributed_with_no_outcome(round.clone());
    let held = leg_asked(&d, EJECT).held.expect("held");
    assert_eq!(held.id, "b2");
    for quoted in ["E0061", "task-kernel/src/decide.rs:42", MIN_GAP] {
        assert!(held.reason.contains(quoted), "{}", held.reason);
    }
    assert_eq!(asked(&d, PAUSE), 0);
    let gone = reply(&d, EJECT, Outcome::Succeeded("{}".into()));
    assert_eq!(state_of(&gone.carry), State::Certifying);
    assert_eq!(rc(&gone.carry).members, members(&["b1", "b3"]));
}

#[test_id(tf654ji)]
#[test]
fn a_build_red_tied_to_two_members_or_to_none_still_pauses_with_no_outcome() {
    for ties in [
        vec![e0061(&[("b1", MIN_GAP), ("b2", MIN_GAP)])],
        vec![e0061(&[("b1", MIN_GAP)]), e0061(&[("b2", MIN_GAP)])],
        vec![e0061(&[])],
    ] {
        let record = RedRecord {
            evidence: "error[E0061]".into(),
            suites: vec!["workspace-build".into()],
            build: ties,
            reruns: vec![],
        };
        let round = recorded(record, &["b1", "b2", "b3"]);
        let adopted = observed(&Kept::default(), red_listed(round, None));
        let ended = leg_ran(&adopted.carry, Exit::Code(0), "");
        assert_eq!(asked(&ended, EJECT), 0);
        assert!(leg_asked(&ended, PAUSE).why.contains("with no outcome"));
    }
}

fn rerun_without(answer: RerunAnswer) -> RedRecord {
    RedRecord {
        evidence: "unit-tests failed: tct5vdc".into(),
        suites: vec!["unit-tests".into()],
        build: vec![],
        reruns: vec![Rerun {
            suite: "unit-tests".into(),
            without: vec!["b1".into()],
            answer,
        }],
    }
}

#[test_id(twfohu8)]
#[test]
fn a_one_member_round_whose_rerun_without_it_stayed_red_abandons_uncharged_and_ejects_nothing() {
    let red = RerunAnswer::Red { failed: vec!["tct5vdc".into()] };
    let adopted = observed(&Kept::default(), red_listed(recorded(rerun_without(red), &["b1"]), None));
    let d = leg_ran(&adopted.carry, Exit::Code(0), "");
    assert_eq!(asked(&d, EJECT), 0, "{:?}", names(&d));
    assert_eq!(asked(&d, PAUSE), 0);
    let abandon = leg_asked(&d, ABANDON);
    assert_eq!(abandon.bead, ROUND_UNJUDGED);
    for named in ["b1", "unit-tests", "tct5vdc"] {
        assert!(abandon.why.contains(named), "{}", abandon.why);
    }
}

#[test_id(tg3awhs)]
#[test]
fn a_one_member_round_whose_rerun_without_it_was_green_or_gave_no_verdict_still_ejects_it() {
    for answer in [RerunAnswer::Green, RerunAnswer::NoVerdict] {
        let d = attributed_with_no_outcome(recorded(rerun_without(answer), &["b1"]));
        assert_eq!(leg_asked(&d, EJECT).held.expect("held").id, "b1");
        assert_eq!(asked(&d, ABANDON), 0);
    }
}

#[test_id(tytxo9e)]
#[test]
fn a_red_rerun_that_does_not_clear_the_round_leaves_the_eject_or_the_pause_as_before() {
    let red = || RerunAnswer::Red { failed: vec!["tct5vdc".into()] };
    let mut other_suite = rerun_without(red());
    other_suite.reruns[0].suite = "integration".into();
    let mut other_member = rerun_without(red());
    other_member.reruns[0].without = vec!["b9".into()];
    for record in [other_suite, other_member] {
        let d = attributed_with_no_outcome(recorded(record, &["b1"]));
        assert_eq!(leg_asked(&d, EJECT).held.expect("held").id, "b1");
    }
    let adopted = observed(&Kept::default(), red_listed(recorded(rerun_without(red()), &["b1", "b2"]), None));
    let ended = leg_ran(&adopted.carry, Exit::Code(0), "");
    assert_eq!(asked(&ended, ABANDON), 0);
    assert!(leg_asked(&ended, PAUSE).why.contains("with no outcome"));
}

#[test_id(t79jfgn)]
#[test]
fn a_held_eject_refused_on_reissue_pauses_naming_the_member_the_round_and_the_refusal() {
    let record = RedRecord {
        evidence: "unit-tests failed: tm688r1".into(),
        suites: vec!["unit-tests".into()],
        build: vec![],
        reruns: vec![],
    };
    let asked_eject = attributed_with_no_outcome(recorded(record, &["b1"]));
    let refused = reply(&asked_eject, EJECT, failed("queue round eject exited 1: no"));
    let why = leg_asked(&refused, PAUSE).why;
    let batch = rc(&asked_eject.carry).batch.clone().expect("a round");
    let refusal = format!("eject of b1 from {batch} refused: queue round eject exited 1: no");
    assert!(why.starts_with(&refusal), "{why}");
    assert!(!why.contains("local corpus red"), "{why}");
}
