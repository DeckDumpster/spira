//! When the decider asks to be woken: every clock the carry and the snapshot hold.

use super::kit::*;
use super::undriven::undriven_round;
use super::*;

fn walled(wall_ms: u64) -> Policy {
    Policy {
        wall_ms,
        ..Policy::default()
    }
}

fn leg_round(state: State, ids: &[&str]) -> RepoCarry {
    RepoCarry {
        state,
        leg: Some("u".into()),
        leg_at_ms: NOW,
        members: members(ids),
        ..RepoCarry::default()
    }
}

#[test_id(tiiud8n)]
#[test]
fn a_carry_with_no_clock_asks_for_no_wake() {
    let p = Policy::default();
    assert_eq!(woke_at(&p, &Kept::default(), NOW), None);
    assert_eq!(woke_at(&p, &kept(&[(R, RepoCarry::default())]), NOW), None);
    assert_eq!(observed(&Kept::default(), pooled(&[])).next_wake_ms, None);
    assert!(
        woke_at(
            &p,
            &kept(&[(R, leg_round(State::Certifying, &["b1"]))]),
            NOW
        )
        .is_some(),
        "a carried leg has a clock"
    );
}

#[test_id(tk7d5t1)]
#[test]
fn a_running_leg_is_looked_at_for_its_start_grace_then_its_deadline() {
    let p = walled(1_000);
    let c = kept(&[(R, leg_round(State::Certifying, &["b1"]))]);
    assert_eq!(woke_at(&p, &c, NOW), Some(NOW + LEG_START_GRACE_MS));
    let deadline = NOW + 1_000 + LEG_GRACE_MS + 1;
    assert_eq!(woke_at(&p, &c, NOW + LEG_START_GRACE_MS), Some(deadline));
    assert_eq!(woke_at(&p, &c, deadline), None);
    let certifying = round_certifying(&["b1"]);
    assert_eq!(
        certifying.next_wake_ms,
        Some(rc(&certifying.carry).leg_at_ms + LEG_START_GRACE_MS),
        "the leg a decision starts is looked at for its start"
    );
}

#[test_id(tkpbaof)]
#[test]
fn an_attribution_leg_gets_a_wall_for_each_corpus_run_it_may_make() {
    let c = kept(&[(R, leg_round(State::Attributing, &["b1", "b2"]))]);
    assert_eq!(
        woke_at(&walled(1_000), &c, NOW + LEG_START_GRACE_MS),
        Some(NOW + 4 * 1_000 + LEG_GRACE_MS + 1)
    );
}

#[test_id(tglm8uq)]
#[test]
fn a_leg_missed_once_is_looked_at_again_a_cadence_later() {
    let (carry, _) = certifying_b1();
    let at = rc(&carry).leg_at_ms + LEG_START_GRACE_MS;
    let unlisted = Repo {
        live_legs: Some(vec![]),
        ..pooled(&[])
    };
    let missed = observed_at(&Policy::default(), &carry, unlisted, at);
    assert_eq!(rc(&missed.carry).leg_missing, 1);
    assert_eq!(missed.next_wake_ms, Some(at + CADENCE_MS));
}

#[test_id(tpkyeb5)]
#[test]
fn a_state_with_no_leg_in_it_wakes_for_no_leg_clock() {
    let landing = RepoCarry {
        state: State::Landing,
        ..leg_round(State::Landing, &[])
    };
    assert_eq!(woke_at(&Policy::default(), &kept(&[(R, landing)]), 0), None);
    let certifying = leg_round(State::Certifying, &[]);
    assert!(woke_at(&Policy::default(), &kept(&[(R, certifying)]), 0).is_some());
}

#[test_id(tagq48z)]
#[test]
fn a_waiting_round_is_looked_at_for_its_void_grace_then_its_outcome_bound() {
    let p = Policy::default();
    let waited = observed(&round_cut(&["b1"]).carry, pooled(&[]));
    assert_eq!(waited.next_wake_ms, Some(NOW + VOID_GRACE_MS + 1));
    assert_eq!(
        woke_at(&p, &waited.carry, NOW + VOID_GRACE_MS + 1),
        Some(NOW + OUTCOME_WAIT_MS + 1)
    );
    let moved_on = RepoCarry {
        state: State::Landing,
        waiting: Some(Waiting {
            state: State::Assembling,
            since_ms: NOW,
        }),
        ..RepoCarry::default()
    };
    assert_eq!(woke_at(&p, &kept(&[(R, moved_on)]), NOW), None);
}

#[test_id(tqi6pmm)]
#[test]
fn a_stacked_round_is_looked_at_when_its_void_grace_runs_out() {
    let stacked = RepoCarry {
        stacked: true,
        leg_at_ms: 7_000,
        state: State::Certified,
        ..RepoCarry::default()
    };
    assert_eq!(
        woke_at(&Policy::default(), &kept(&[(R, stacked)]), 0),
        Some(7_000 + VOID_GRACE_MS + 1)
    );
}

#[test_id(tcft93z)]
#[test]
fn an_orphan_is_looked_at_when_its_wait_is_over() {
    let p = Policy {
        orphan_wait_s: 30,
        ..Policy::default()
    };
    let certifying = Round {
        phase: "certifying".into(),
        ..undriven_round(500)
    };
    let repo = Repo {
        open_round: Some(certifying),
        ..pooled(&[])
    };
    let orphaned = observed_with(&p, &Kept::default(), repo);
    assert!(!rc(&orphaned.carry).pace.orphan.is_empty());
    assert_eq!(orphaned.next_wake_ms, Some(NOW + 30_000));
}

#[test_id(tr9bkel)]
#[test]
fn the_earliest_clock_across_repos_wins() {
    let at = |look_at_ms| RepoCarry {
        look_at_ms,
        ..RepoCarry::default()
    };
    let c = kept(&[("a", at(9_000)), ("b", at(6_000))]);
    assert_eq!(woke_at(&Policy::default(), &c, 100), Some(6_000));
    assert_eq!(woke_at(&Policy::default(), &c, 6_000), Some(9_000));
}

#[test_id(t23vlla)]
#[test]
fn the_snapshots_own_clocks_are_the_undriven_grace_the_pause_lift_and_the_cut_hold() {
    let p = Policy {
        pause_lift_s: 100,
        ..Policy::default()
    };
    let secs = NOW / 1000;
    let look = |repo: Repo| observed_with(&p, &Kept::default(), repo).next_wake_ms;
    let undriven = Repo {
        open_round: Some(undriven_round(5)),
        ..pooled(&["b1"])
    };
    let grace_out = NOW + (UNDRIVEN_GRACE_S - 5) * 1000;
    assert_eq!(look(undriven.clone()), Some(grace_out));
    let aged = Repo {
        open_round: Some(undriven_round(UNDRIVEN_GRACE_S)),
        ..pooled(&["b1"])
    };
    assert_eq!(
        look(aged),
        Some(NOW + LEG_START_GRACE_MS),
        "adopted: only its leg's clock"
    );
    let paused = Repo {
        paused: Some("red".into()),
        paused_since: Some(secs - 50),
        ..pooled(&["b1"])
    };
    assert_eq!(look(paused.clone()), Some(NOW + 50_000));
    let spent = kept(&[(
        R,
        RepoCarry {
            pace: Pace {
                pause_lifts: pace::PAUSE_LIFTS_MAX,
                ..Pace::default()
            },
            ..RepoCarry::default()
        },
    )]);
    assert_eq!(
        observed_with(&p, &spent, paused).next_wake_ms,
        None,
        "a pause past its own lifts waits for no lift"
    );
    let held = Repo {
        paused: Some("hold: x".into()),
        paused_since: Some(secs - 50),
        ..pooled(&["b1"])
    };
    assert_eq!(look(held), None);
    let cut_held = Repo {
        cut_hold_until: Some(secs + 90),
        ..pooled(&["b1"])
    };
    assert_eq!(look(cut_held), Some(NOW + 90_000));
    let both = Repo {
        cut_hold_until: Some(secs + 90),
        ..undriven
    };
    assert_eq!(look(both), Some((NOW + 90_000).min(grace_out)));
    let past = Repo {
        cut_hold_until: Some(secs - 10),
        ..pooled(&[])
    };
    assert_eq!(look(past), None);
}
