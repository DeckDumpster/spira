//! What the cut takes from the pool, what it says of the rest, and the writes that only tell.

use super::kit::*;
use super::*;

fn unsifted(ids: &[&str]) -> Repo {
    let mut repo = pooled(ids);
    for m in &mut repo.pool {
        m.sifted_tip = Some("older".into());
    }
    repo
}

#[test_id(tyaw3e6)]
#[test]
fn an_express_member_ranks_first_in_the_cut_and_nothing_is_left_out() {
    let mut repo = pooled(&["b1", "b2"]);
    repo.pool[1].express = true;
    let d = observed(&Kept::default(), repo);
    assert_eq!(leg_asked(&d, ASSEMBLE).members, members(&["b2", "b1"]));
    assert_eq!(names(&d), [FETCH, ASSEMBLE]);
}

#[test_id(trovp95)]
#[test]
fn a_provisional_member_ranks_after_the_certified_ones() {
    let mut repo = pooled(&["b1", "b2"]);
    repo.pool[0].state = "SUBMITTED".into();
    let d = observed(&Kept::default(), repo);
    assert_eq!(leg_asked(&d, ASSEMBLE).members, members(&["b2", "b1"]));
}

#[test_id(t68imfl)]
#[test]
fn the_left_out_note_is_sent_once_for_a_set_and_once_more_when_it_empties() {
    let first = observed(&Kept::default(), unsifted(&["a", "b"]));
    assert_eq!(names(&first), [NOTE_LEFT_OUT]);
    assert_eq!(rc(&first.carry).left_noted.len(), 2);
    assert!(key_of(&first, NOTE_LEFT_OUT).starts_with("repo-a:left-out:"));
    let again = observed(&first.carry, unsifted(&["a", "b"]));
    assert!(again.effects.is_empty(), "{:?}", names(&again));
    let emptied = observed(&again.carry, pooled(&[]));
    assert_eq!(leg_asked(&emptied, NOTE_LEFT_OUT).why, "[]");
    let quiet_again = observed(&emptied.carry, pooled(&[]));
    assert!(quiet_again.effects.is_empty(), "{:?}", names(&quiet_again));
    let over = Repo {
        conditions_over: vec!["dep".into()],
        ..pooled(&[])
    };
    let d = observed(&quiet_again.carry, over);
    assert!(key_of(&d, NOTE_LEFT_OUT).contains("left-out"));
    assert_eq!(
        rc(&d.carry).left_noted,
        [(
            "dep".to_string(),
            "condition-over".to_string(),
            String::new()
        )]
    );
}

#[test_id(ti1odos)]
#[test]
fn a_failed_note_forgets_what_was_noted_so_it_is_sent_again() {
    let noted = observed(&Kept::default(), unsifted(&["a"]));
    let delivered = reply(&noted, NOTE_LEFT_OUT, Outcome::Succeeded("{}".into()));
    assert!(delivered.effects.is_empty(), "{:?}", names(&delivered));
    assert_eq!(delivered.carry.carry, noted.carry.carry);
    let mut waiting = quiet();
    waiting
        .reads
        .insert(POOL.into(), r#"[{"bead_id":"a"}]"#.into());
    let failed = turn(
        answered(NOTE_LEFT_OUT, &input_of(&noted, NOTE_LEFT_OUT), failed("x")),
        &noted.carry,
        &waiting,
    );
    assert_eq!(failed.next_wake_ms, Some(NOW + CADENCE_MS));
    assert!(failed
        .carry
        .carry
        .repos
        .get(R)
        .is_none_or(|r| r.left_noted.is_empty()));
    let resent = observed(&failed.carry, unsifted(&["a"]));
    assert_eq!(names(&resent), [NOTE_LEFT_OUT]);
}

#[test_id(txok6iv)]
#[test]
fn a_registry_bead_the_lifecycle_reports_landed_is_cleared() {
    let snap = |landed: Vec<String>| Snapshot {
        repos: [(R.to_string(), pooled(&[]))].into(),
        now_ms: NOW,
        registry_landed: landed,
        ..Snapshot::default()
    };
    let d = turn(
        snapshot_answer(snap(vec!["x1".into(), "x2".into()])),
        &Kept::default(),
        &quiet(),
    );
    assert_eq!(names(&d), [CLEAR_LANDED]);
    assert_eq!(key_of(&d, CLEAR_LANDED), "clear-landed:x1,x2");
    assert_eq!(leg_asked(&d, CLEAR_LANDED).members.len(), 2);
    let none = turn(snapshot_answer(snap(vec![])), &Kept::default(), &quiet());
    assert!(none.effects.is_empty(), "{:?}", names(&none));
}

#[test_id(th4y85e)]
#[test]
fn a_pause_alarm_that_failed_is_marked_undelivered_and_a_cleared_one_is_dropped() {
    let stopped = Repo {
        stopped: true,
        ..pooled(&[])
    };
    let raised = observed(&Kept::default(), stopped);
    let undelivered = reply(&raised, PAUSE_ALARM, failed("no"));
    assert!(undelivered.effects.is_empty(), "{:?}", names(&undelivered));
    assert!(
        rc(&undelivered.carry)
            .pause_alarm
            .as_ref()
            .unwrap()
            .undelivered
    );
    let delivered = reply(&raised, PAUSE_ALARM, Outcome::Succeeded(String::new()));
    let lifting = observed(&delivered.carry, pooled(&[]));
    let other = Leg {
        why: "other".into(),
        ..leg_asked(&lifting, PAUSE_CLEAR)
    };
    let kept = answer(
        &lifting.carry,
        PAUSE_CLEAR,
        &serde_json::to_string(&other).unwrap(),
        Outcome::Succeeded(String::new()),
    );
    assert!(
        rc(&kept.carry).pause_alarm.is_some(),
        "a clear of another alarm"
    );
    let cleared = reply(&lifting, PAUSE_CLEAR, Outcome::Succeeded(String::new()));
    assert!(cleared.carry.carry.repos.is_empty(), "{:?}", cleared.carry);
}

#[test_id(tunnlf2)]
#[test]
fn an_outcome_for_a_repo_with_no_round_changes_nothing() {
    let input = serde_json::to_string(&Leg::on(R)).unwrap();
    let d = answer(
        &Kept::default(),
        LAND,
        &input,
        Outcome::Succeeded("{}".into()),
    );
    assert!(d.effects.is_empty(), "{:?}", names(&d));
    assert_eq!(d.carry, Kept::default());
    let landing = round_landing(&["b1"]);
    assert!(
        !reply(&landing, LAND, Outcome::Succeeded("{}".into()))
            .effects
            .is_empty(),
        "the same answer to a landing round lands it"
    );
}
