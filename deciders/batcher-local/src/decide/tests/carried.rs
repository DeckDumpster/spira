use super::kit::*;
use super::*;

/// The repo as the observe reads it with no unit of this task listed by the manager.
pub(super) fn unlisted() -> Repo {
    Repo {
        live_legs: Some(vec![]),
        ..pooled(&[])
    }
}

#[test_id(tbam4fn)]
#[test]
fn a_leg_past_its_deadline_with_no_unit_ran_is_judged_lost_and_attributed() {
    let (carry, _) = certifying_b1();
    let deadline = rc(&carry).leg_at_ms + leg_deadline_ms(&Policy::default(), false, 1);
    let at = observed_at(&Policy::default(), &carry, unlisted(), deadline);
    assert!(
        !names(&at).contains(&CORPUS.to_string()),
        "{:?}",
        names(&at)
    );
    assert_eq!(state_of(&at.carry), State::Certifying);
    let past = observed_at(&Policy::default(), &carry, unlisted(), deadline + 1);
    assert_eq!(state_of(&past.carry), State::Attributing);
    assert!(
        names(&past).contains(&CORPUS.to_string()),
        "{:?}",
        names(&past)
    );
}

#[test_id(tnt9hlx)]
#[test]
fn a_certify_unit_the_manager_lists_is_never_judged_lost_on_the_batchers_wall() {
    let (carry, unit) = certifying_b1();
    let late = rc(&carry).leg_at_ms + leg_deadline_ms(&Policy::default(), false, 1) + 1;
    let listed = Repo {
        live_legs: Some(vec![unit]),
        ..pooled(&[])
    };
    let d = observed_at(&Policy::default(), &carry, listed, late);
    assert!(d.effects.is_empty(), "{:?}", names(&d));
    assert_eq!(state_of(&d.carry), State::Certifying);
    let lost = observed_at(&Policy::default(), &carry, unlisted(), late);
    assert_eq!(
        state_of(&lost.carry),
        State::Attributing,
        "the same leg unlisted is lost"
    );
}

#[test_id(tk2l4lt)]
#[test]
fn a_leg_the_manager_never_lists_is_started_once_more_after_two_misses_then_abandoned() {
    let (carry, _) = certifying_b1();
    let at = rc(&carry).leg_at_ms;
    let tick = |carried: &Kept, now: u64| observed_at(&Policy::default(), carried, unlisted(), now);
    let early = tick(&carry, at + LEG_START_GRACE_MS - 1);
    assert!(early.effects.is_empty(), "{:?}", names(&early));
    assert_eq!(rc(&early.carry).leg_missing, 0);
    let first = tick(&carry, at + LEG_START_GRACE_MS);
    assert!(first.effects.is_empty(), "{:?}", names(&first));
    assert_eq!(rc(&first.carry).leg_missing, 1);
    let second = tick(&first.carry, at + LEG_START_GRACE_MS + CADENCE_MS);
    assert_eq!(names(&second), [CERTIFY]);
    assert_eq!(rc(&second.carry).leg_restarts, 1);
    let restarted_at = rc(&second.carry).leg_at_ms;
    let miss = tick(&second.carry, restarted_at + LEG_START_GRACE_MS);
    assert!(miss.effects.is_empty(), "{:?}", names(&miss));
    let third = tick(&miss.carry, restarted_at + LEG_START_GRACE_MS + CADENCE_MS);
    assert_eq!(leg_asked(&third, ABANDON).bead, NO_DRIVER);
    assert_eq!(state_of(&third.carry), State::Idle);
}

#[test_id(t6hte5q)]
#[test]
fn a_round_waiting_past_the_outcome_bound_in_a_state_only_an_outcome_moves_is_forgotten() {
    let cut = round_cut(&["b1"]).carry;
    let first = observed(&cut, pooled(&[]));
    assert_eq!(
        rc(&first.carry).waiting,
        Some(Waiting {
            state: State::Assembling,
            since_ms: NOW
        })
    );
    let at_bound = observed_at(
        &Policy::default(),
        &first.carry,
        pooled(&[]),
        NOW + OUTCOME_WAIT_MS,
    );
    assert_eq!(state_of(&at_bound.carry), State::Assembling);
    let past = observed_at(
        &Policy::default(),
        &first.carry,
        pooled(&[]),
        NOW + OUTCOME_WAIT_MS + 1,
    );
    assert_eq!(state_of(&past.carry), State::Idle);
}

#[test_id(tzjo99w)]
#[test]
fn a_round_the_lifecycle_settled_landed_is_superseded_and_forgotten_once_nothing_drives_it() {
    let (carry, _) = certifying_b1();
    let settled = Repo {
        settled: vec!["B1".into()],
        landed: vec!["B1".into()],
        ..unlisted()
    };
    let d = observed(&carry, settled);
    assert_eq!(names(&d), [SUPERSEDE_REDS, task_names::PUBLISH_WANTED]);
    assert_eq!(rc(&d.carry).reconciled.as_deref(), Some("B1"));
    assert!(no_batch(&d.carry));
}

#[test_id(tnttbjt)]
#[test]
fn a_round_the_lifecycle_settled_abandoned_is_forgotten_without_a_landing() {
    let (carry, unit) = certifying_b1();
    let settled = Repo {
        settled: vec!["B1".into()],
        ..unlisted()
    };
    let d = observed(&carry, settled.clone());
    assert!(d.effects.is_empty(), "{:?}", names(&d));
    assert!(no_batch(&d.carry));
    let running = Repo {
        live_legs: Some(vec![unit]),
        ..settled
    };
    assert!(
        !no_batch(&observed(&carry, running).carry),
        "a round whose leg still runs is kept"
    );
}

#[test_id(tdb5f9r)]
#[test]
fn a_stacked_round_the_queue_voided_is_forgotten_after_the_grace_and_its_members_cut_again() {
    let (mut carry, _) = certifying_b1();
    carry.carry.repos.get_mut(R).unwrap().stacked = true;
    let grace = rc(&carry).leg_at_ms + VOID_GRACE_MS;
    let kept = observed_at(&Policy::default(), &carry, pooled(&["b1"]), grace);
    assert_eq!(state_of(&kept.carry), State::Certifying);
    let gone = observed_at(&Policy::default(), &carry, pooled(&["b1"]), grace + 1);
    assert!(
        !names(&gone).contains(&ABANDON.to_string()),
        "{:?}",
        names(&gone)
    );
    assert_eq!(leg_asked(&gone, ASSEMBLE).members, members(&["b1"]));
    assert_ne!(rc(&gone.carry).batch.as_deref(), Some("B1"));
}
