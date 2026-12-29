use super::kit::*;
use super::*;

fn landed_with(body: &str) -> Decision<Kept> {
    reply(
        &round_landing(&["b1"]),
        LAND,
        Outcome::Succeeded(body.into()),
    )
}

#[test_id(ta1b201)]
#[test]
fn a_landed_round_supersedes_its_reds_and_wakes_publish() {
    let d = landed_with("{}");
    assert_eq!(names(&d), [SUPERSEDE_REDS, task_names::PUBLISH_WANTED]);
    assert_eq!(key_of(&d, SUPERSEDE_REDS), "supersede:B1");
    assert_eq!(leg_asked(&d, SUPERSEDE_REDS).members, members(&["b1"]));
    let Effect::Emit { stream, body, .. } = &d.effects[1] else {
        panic!("{:?}", d.effects[1])
    };
    assert_eq!(stream, PUBLISH_STREAM);
    let wake: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(
        (wake["repo"].as_str(), wake["mode"].as_str()),
        (Some(R), Some("queue.local"))
    );
    assert_eq!(state_of(&d.carry), State::Idle);
    assert!(no_batch(&d.carry));
}

#[test_id(t77v2et)]
#[test]
fn a_landing_that_staged_a_promotion_promotes_it_and_certifies_the_promoted_round() {
    let staged = landed_with(r#"{"staged":"B2"}"#);
    assert_eq!(state_of(&staged.carry), State::Promoting);
    assert_eq!(key_of(&staged, PROMOTE), "B2");
    let promoted = reply(
        &staged,
        PROMOTE,
        ok(&Promoted {
            batch: "B2".into(),
            members: members(&["b3"]),
            attested: false,
        }),
    );
    assert_eq!(state_of(&promoted.carry), State::Certifying);
    assert_eq!(names(&promoted), [CERTIFY]);
    assert_eq!(rc(&promoted.carry).batch.as_deref(), Some("B2"));
    assert_eq!(rc(&promoted.carry).members, members(&["b3"]));
}

#[test_id(txi4ek2)]
#[test]
fn a_promotion_that_names_no_round_ends_quietly() {
    let staged = landed_with(r#"{"staged":"B2"}"#);
    let d = reply(&staged, PROMOTE, failed("gone"));
    assert!(d.effects.is_empty(), "{:?}", names(&d));
    assert_eq!(state_of(&d.carry), State::Idle);
}

#[test_id(tqhu8md)]
#[test]
fn a_landing_refused_for_a_moved_base_certifies_again_once_per_base() {
    let moved = r#"{"base_moved":"base7"}"#;
    let recertify = landed_with(moved);
    assert_eq!(state_of(&recertify.carry), State::Certifying);
    assert_eq!(names(&recertify), [CERTIFY]);
    assert_eq!(
        rc(&recertify.carry).recertified_on.as_deref(),
        Some("base7")
    );
    assert_eq!(rc(&recertify.carry).base, "base7");
    let landing = leg_ran(&recertify.carry, Exit::Code(0), "");
    let again = reply(&landing, LAND, Outcome::Succeeded(moved.into()));
    assert!(
        names(&again).contains(&ABANDON.to_string()),
        "{:?}",
        names(&again)
    );
    assert_eq!(state_of(&again.carry), State::Idle);
}

#[test_id(tq1vz8c)]
#[test]
fn a_landing_refused_keeps_the_output_and_ends_with_a_page() {
    let d = reply(&round_landing(&["b1"]), LAND, failed("refused: dirty"));
    assert_eq!(leg_asked(&d, KEEP_CERTIFY_OUTPUT).why, "refused: dirty");
    assert_eq!(state_of(&d.carry), State::Idle);
}

#[test_id(tnf6elw)]
#[test]
fn a_release_refused_naming_members_ejects_them_and_never_lands_that_head_again() {
    let landing = round_landing(&["b1"]);
    let mut carry = landing.carry.clone();
    carry.carry.repos.get_mut(R).unwrap().head = "h-bad".into();
    let body = serde_json::json!({
        "release_refused": {"line": "release failed", "implicated": ["b1"]}
    });
    let d = answer(
        &carry,
        LAND,
        &input_of(&landing, LAND),
        Outcome::Succeeded(body.to_string()),
    );
    let eject = leg_asked(&d, EJECT);
    assert_eq!(
        (eject.bead.as_str(), eject.why.as_str()),
        ("b1", "release failed")
    );
    assert_eq!(rc(&d.carry).release_refused, ["h-bad"]);
    assert_eq!(state_of(&d.carry), State::Idle);
}

#[test_id(tzj3stq)]
#[test]
fn a_land_whose_outcome_was_lost_at_a_restart_is_asked_again_on_the_next_observe() {
    let lost = reply(&round_landing(&["b1"]), LAND, lost());
    assert!(lost.effects.is_empty(), "{:?}", names(&lost));
    assert_eq!(state_of(&lost.carry), State::Landing);
    let next = observed(&lost.carry, pooled(&[]));
    assert_eq!(key_of(&next, LAND), "B1");
}

const LATE: u64 = NOW + 24 * 3_600_000;

fn unanswered() -> Outcome {
    let body = serde_json::json!({
        "release_refused": {"line": "worker-host: no answer", "implicated": [], "unanswered": true}
    });
    Outcome::Succeeded(body.to_string())
}

/// `b1`'s green round at head `h1`, its land asked and answered `outcome`.
fn land_at_h1(outcome: Outcome) -> Decision<Kept> {
    let landing = round_landing(&["b1"]);
    let mut carry = landing.carry.clone();
    carry.carry.repos.get_mut(R).unwrap().head = "h1".into();
    answer(&carry, LAND, &input_of(&landing, LAND), outcome)
}

fn green_b1() -> Repo {
    Repo {
        open_round: Some(Round {
            id: "B1".into(),
            members: vec!["b1".into()],
            tips: vec!["tip-b1".into()],
            head: "h1".into(),
            base: "base0".into(),
            phase: "green".into(),
            ..Round::default()
        }),
        ..pooled(&[])
    }
}

fn asks(d: &Decision<Kept>, name: &str) -> bool {
    names(d).iter().any(|n| n == name)
}

#[test_id(t0mczad)]
#[test]
fn a_land_refused_for_a_cause_outside_the_tree_is_asked_again_and_charges_nobody() {
    let d = land_at_h1(unanswered());
    assert!(rc(&d.carry).release_refused.is_empty());
    assert!(!asks(&d, EJECT) && !asks(&d, ABANDON), "{:?}", names(&d));
    assert_eq!(state_of(&d.carry), State::Landing);
    let at_once = observed(&d.carry, green_b1());
    assert!(!asks(&at_once, LAND), "nothing changed yet");
    let later = observed_at(&Policy::default(), &d.carry, green_b1(), LATE);
    assert_eq!(key_of(&later, LAND), "B1");
}

#[test_id(tiowjkf)]
#[test]
fn a_round_waiting_on_the_host_is_asked_to_land_until_it_does() {
    let mut d = land_at_h1(unanswered());
    let mut asked = 1;
    for day in 1..20 {
        let next = observed_at(&Policy::default(), &d.carry, green_b1(), NOW + day * LATE);
        assert!(!asks(&next, ABANDON) && !asks(&next, EJECT));
        d = next;
        if asks(&d, LAND) {
            asked += 1;
            d = reply(&d, LAND, unanswered());
        }
    }
    assert_eq!(asked, 20);
    assert_eq!(state_of(&d.carry), State::Landing);
    assert_eq!(rc(&d.carry).batch.as_deref(), Some("B1"));
    let attempts = &rc(&d.carry).land_attempts;
    let last = attempts.last().unwrap().at_ms;
    assert_eq!(
        land_due_ms(attempts, "B1", "h1"),
        last + LAND_RETRY_CAP_MS,
        "the wait stops growing"
    );
    let fixed = observed_at(&Policy::default(), &d.carry, green_b1(), NOW + 30 * LATE);
    let landed = reply(&fixed, LAND, Outcome::Succeeded("{}".into()));
    assert_eq!(state_of(&landed.carry), State::Idle);
    assert!(!asks(&landed, CERTIFY), "no new pass: {:?}", names(&landed));
}

#[test_id(tyc7wgm)]
#[test]
fn a_green_round_whose_abandon_failed_is_abandoned_again_and_is_not_landed() {
    let refused = serde_json::json!({"release_refused": {"line": "release failed"}});
    let d = land_at_h1(Outcome::Succeeded(refused.to_string()));
    let mut lost = reply(&d, ABANDON, failed("systemd: auth: os error 11"));
    // With the head off the never-land list, only the owed abandon keeps the round unlanded.
    lost.carry
        .carry
        .repos
        .get_mut(R)
        .unwrap()
        .release_refused
        .clear();
    let later = observed_at(&Policy::default(), &lost.carry, green_b1(), LATE);
    assert_eq!(key_of(&later, ABANDON), key_of(&d, ABANDON));
    assert!(!asks(&later, LAND), "{:?}", names(&later));
    let done = reply(&later, ABANDON, Outcome::Succeeded("{}".into()));
    assert!(rc(&done.carry).owed_abandons.is_empty());
}

#[test_id(ttguxaj)]
#[test]
fn a_refused_abandon_is_asked_a_bounded_number_of_times() {
    let refused = serde_json::json!({"release_refused": {"line": "release failed"}});
    let landed = land_at_h1(Outcome::Succeeded(refused.to_string()));
    let mut d = reply(&landed, ABANDON, failed("os error 11"));
    let mut asked = 1;
    for day in 1..20 {
        let next = observed_at(&Policy::default(), &d.carry, green_b1(), NOW + day * LATE);
        assert!(!asks(&next, LAND));
        d = next;
        if asks(&d, ABANDON) {
            asked += 1;
            d = reply(&d, ABANDON, failed("os error 11"));
        }
    }
    assert_eq!(asked, LAND_ATTEMPTS);
}

#[test_id(tvgludr)]
#[test]
fn a_waiting_round_whose_head_moved_or_that_is_no_longer_green_is_let_go() {
    let waiting = land_at_h1(unanswered());
    for changed in [("h2", "green"), ("h1", "attributing")] {
        let mut repo = green_b1();
        let open = repo.open_round.as_mut().unwrap();
        (open.head, open.phase) = (changed.0.into(), changed.1.into());
        let next = observed_at(&Policy::default(), &waiting.carry, repo, LATE);
        assert!(!asks(&next, LAND), "{changed:?}");
        assert!(no_batch(&next.carry), "{changed:?}");
    }
}

#[test_id(txy9xiy)]
#[test]
fn a_waiting_round_landed_by_hand_is_forgotten() {
    let waiting = land_at_h1(unanswered());
    let repo = Repo {
        settled: vec!["B1".into()],
        landed: vec!["B1".into()],
        live_legs: Some(vec![]),
        ..pooled(&[])
    };
    let next = observed(&waiting.carry, repo);
    assert!(asks(&next, SUPERSEDE_REDS), "{:?}", names(&next));
    assert_eq!(state_of(&next.carry), State::Idle);
}

fn woke_the_watch(d: &Decision<Kept>) -> bool {
    d.effects.iter().any(|e| {
        matches!(e, Effect::Emit { stream, tag, .. }
            if stream == task_names::WATCH_THROUGHPUT_STREAM
                && tag == task_names::ROUND_LAND_REFUSED)
    })
}

#[test_id(t5m9tyo)]
#[test]
fn every_refused_land_wakes_the_watch() {
    for outcome in [
        failed("refused: dirty"),
        unanswered(),
        ok(&serde_json::json!({"release_refused": {"line": "release failed", "implicated": []}})),
    ] {
        let d = land_at_h1(outcome);
        assert!(woke_the_watch(&d), "{:?}", d.effects);
    }
}

#[test_id(tvu8ivc)]
#[test]
fn a_land_that_was_not_refused_does_not_wake_the_watch() {
    for outcome in [ok(&Landed::default()), lost()] {
        let d = land_at_h1(outcome);
        assert!(!woke_the_watch(&d), "{:?}", d.effects);
    }
}
