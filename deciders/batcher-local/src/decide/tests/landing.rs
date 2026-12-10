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
