use super::kit::*;
use super::*;

pub(super) fn undriven_round(age: u64) -> Round {
    Round {
        id: "B7".into(),
        members: vec!["b1".into()],
        tips: vec!["tip-b1".into()],
        head: "h7".into(),
        base: "base0".into(),
        worktree: "wt7".into(),
        phase: "opened".into(),
        age_secs: age,
        ..Round::default()
    }
}

fn holding(round: Round, pool: &[&str]) -> Repo {
    Repo {
        open_round: Some(round),
        ..pooled(pool)
    }
}

#[test_id(tt393pd)]
#[test]
fn an_open_round_no_pass_drives_is_adopted_and_certified_once_past_the_grace() {
    let d = observed(
        &Kept::default(),
        holding(undriven_round(UNDRIVEN_GRACE_S), &["b1"]),
    );
    assert_eq!(names(&d), [CERTIFY]);
    assert_eq!(state_of(&d.carry), State::Certifying);
    assert_eq!(rc(&d.carry).batch.as_deref(), Some("B7"));
    assert_eq!(rc(&d.carry).members, members(&["b1"]));
    assert_eq!(rc(&d.carry).adopted, ["B7"]);
}

#[test_id(ta0t4zz)]
#[test]
fn an_open_round_inside_the_undriven_grace_is_left_to_its_driver() {
    let d = observed(
        &Kept::default(),
        holding(undriven_round(UNDRIVEN_GRACE_S - 1), &["b1"]),
    );
    assert!(!names(&d).contains(&CERTIFY.to_string()), "{:?}", names(&d));
    assert_eq!(state_of(&d.carry), State::Idle);
    assert_eq!(
        names(&observed(
            &Kept::default(),
            holding(undriven_round(UNDRIVEN_GRACE_S), &["b1"])
        )),
        [CERTIFY],
        "a second later it is adopted"
    );
}

#[test_id(ty4wmud)]
#[test]
fn a_driven_open_round_of_another_actor_is_left_alone_and_nothing_is_cut() {
    let driven = Round {
        driven: true,
        ..undriven_round(500)
    };
    let d = observed(&Kept::default(), holding(driven, &["b2"]));
    assert!(d.effects.is_empty(), "{:?}", names(&d));
    assert_eq!(state_of(&d.carry), State::Idle);
    assert!(
        !observed(&Kept::default(), pooled(&["b2"]))
            .effects
            .is_empty(),
        "the same pool with no round open is cut"
    );
}

#[test_id(tl9pwkk)]
#[test]
fn a_green_round_no_pass_drives_is_landed_on_its_pass() {
    let green = Round {
        phase: "green".into(),
        ..undriven_round(500)
    };
    let d = observed(&Kept::default(), holding(green, &[]));
    assert_eq!(names(&d), [LC_CERTIFY, LAND]);
    assert_eq!(state_of(&d.carry), State::Landing);
}

#[test_id(te2qnbt)]
#[test]
fn a_green_round_whose_evidence_is_no_longer_in_force_is_certified_again_not_landed() {
    let green = Round {
        phase: "green".into(),
        evidence_stale: Some("round check full is not the one the pass ran".into()),
        ..undriven_round(500)
    };
    let d = observed(&Kept::default(), holding(green, &[]));
    assert_eq!(names(&d), [CERTIFY], "{:?}", names(&d));
    assert_eq!(state_of(&d.carry), State::Certifying);
    assert_eq!(rc(&d.carry).batch.as_deref(), Some("B7"));
}

#[test_id(thsqp2o)]
#[test]
fn a_red_round_no_pass_drives_is_attributed_from_its_kept_results() {
    let red = Round {
        phase: "attributing".into(),
        red: true,
        ..undriven_round(500)
    };
    let d = observed(&Kept::default(), holding(red, &[]));
    let leg = leg_asked(&d, CORPUS);
    assert_eq!(leg.why, ATTRIBUTE);
    assert!(!leg.after_pass.is_empty());
    assert_eq!(state_of(&d.carry), State::Attributing);
}

#[test_id(ttgev59)]
#[test]
fn a_round_with_no_driver_that_cannot_be_adopted_is_waited_on_then_redriven() {
    let certifying = Round {
        phase: "certifying".into(),
        ..undriven_round(500)
    };
    let repo = holding(certifying, &[]);
    let waiting = observed(&Kept::default(), repo.clone());
    assert!(waiting.effects.is_empty(), "{:?}", names(&waiting));
    assert!(!rc(&waiting.carry).pace.orphan.is_empty());
    let later = NOW + Policy::default().orphan_wait_s * 1000;
    let d = observed_at(&Policy::default(), &waiting.carry, repo, later);
    assert_eq!(names(&d), [REDRIVE]);
}

#[test_id(tm6xw2a)]
#[test]
fn a_request_is_in_flight_under_its_key_until_any_answer_to_that_key() {
    let d = observed(&Kept::default(), holding(undriven_round(500), &[]));
    let key = key_of(&d, CERTIFY);
    assert_eq!(d.carry.asked.keys().collect::<Vec<_>>(), [&key]);
    // The scheduler refuses a second request under a live key and never answers it.
    let mut again: Leg = serde_json::from_str(&input_of(&d, CERTIFY)).unwrap();
    again.why = "asked again with another input".into();
    let answered = answer(
        &d.carry,
        CERTIFY,
        &serde_json::to_string(&again).unwrap(),
        ok(&()),
    );
    assert!(
        !answered.carry.asked.contains_key(&key),
        "{:?}",
        answered.carry.asked
    );
}
