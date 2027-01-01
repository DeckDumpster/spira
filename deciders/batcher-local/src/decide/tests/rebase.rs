use super::kit::*;
use super::*;

const FILE: &str = "crates/page/connect.js";

/// `b1` alone in the pool, found not to merge with the base.
fn conflicting_with_base() -> Decision<Kept> {
    reply(
        &round_cut(&["b1"]),
        ASSEMBLE,
        ok(&Assembled {
            conflicts: vec![("b1".into(), "tip-b1".into())],
            base_conflicts: vec!["b1".into()],
            details: [(
                "b1".to_string(),
                batcher_pure::cut::MergeConflict {
                    tip: "tip-b1".into(),
                    base: "base0".into(),
                    landing_ref: "local/main".into(),
                    base_files: vec![FILE.into()],
                    ..batcher_pure::cut::MergeConflict::default()
                },
            )]
            .into(),
            ..assembled(&[])
        }),
    )
}

fn ended(asked: &Decision<Kept>, exit: i32) -> Decision<Kept> {
    let unit = leg_asked(asked, REBASE_STALE).unit;
    turn(ran_heard(&unit, Exit::Code(exit), ""), &asked.carry, &quiet())
}

fn looked(carried: &Kept, repo: Repo, after_ms: u64) -> Decision<Kept> {
    observed_at(&Policy::default(), carried, repo, NOW + after_ms)
}

/// `asked`'s withdrawal refused while the store shows its member still waiting.
fn withdrawal_refused(asked: &Decision<Kept>) -> Decision<Kept> {
    let mut waiting = quiet();
    waiting
        .reads
        .insert(POOL.into(), r#"[{"bead_id":"b1"}]"#.into());
    let input = input_of(asked, WITHDRAW);
    turn(
        answered(WITHDRAW, &input, failed("store down")),
        &asked.carry,
        &waiting,
    )
}

fn lone() -> Repo {
    pooled(&["b1"])
}

#[test_id(tj1q75x)]
#[test]
fn a_rebase_still_running_keeps_the_member_however_many_cuts_find_the_conflict() {
    let first = conflicting_with_base();
    assert!(names(&first).contains(&REBASE_STALE.to_string()));
    assert!(!names(&first).contains(&WITHDRAW.to_string()));
    let joined = observed(&first.carry, pooled(&["b1", "b2"]));
    let second = reply(
        &joined,
        ASSEMBLE,
        ok(&Assembled {
            conflicts: vec![("b1".into(), "tip-b1".into())],
            base_conflicts: vec!["b1".into()],
            ..assembled(&["b2"])
        }),
    );
    for asked in [REBASE_STALE, WITHDRAW] {
        assert!(!names(&second).contains(&asked.to_string()), "{:?}", names(&second));
    }
}

#[test_id(ta5k3v0)]
#[test]
fn a_rebase_that_found_the_branch_busy_is_asked_for_again_later() {
    let first = conflicting_with_base();
    let busy = ended(&first, REBASE_BUSY_EXIT);
    let early = looked(&busy.carry, lone(), REBASE_RETRY_MS - 1);
    assert!(!names(&early).contains(&REBASE_STALE.to_string()));
    assert!(!names(&early).contains(&WITHDRAW.to_string()));
    let due = looked(&early.carry, lone(), REBASE_RETRY_MS);
    assert_ne!(
        leg_asked(&due, REBASE_STALE).unit,
        leg_asked(&first, REBASE_STALE).unit
    );
    assert!(!names(&due).contains(&WITHDRAW.to_string()));
}

#[test_id(tssgzr3)]
#[test]
fn a_rebase_that_cannot_run_sees_the_member_returned_with_the_files_named() {
    let first = conflicting_with_base();
    let cannot = looked(&ended(&first, 3).carry, lone(), 0);
    let unstarted = reply(&first, REBASE_STALE, failed("no unit manager"));
    let unstarted = looked(&unstarted.carry, lone(), 0);
    let unheard = Repo {
        live_legs: Some(vec![]),
        ..lone()
    };
    let missed = looked(&first.carry, unheard.clone(), LEG_START_GRACE_MS);
    let vanished = looked(&missed.carry, unheard, LEG_START_GRACE_MS + CADENCE_MS);
    for returned in [cannot, unstarted, vanished] {
        let leg = leg_asked(&returned, WITHDRAW);
        assert_eq!((leg.bead.as_str(), leg.conflict.tip.as_str()), ("b1", "tip-b1"));
        assert_eq!(leg.conflict.base_files, [FILE]);
    }
}

#[test_id(tzxqjfx)]
#[test]
fn a_rebase_that_returned_the_member_itself_gets_no_second_return() {
    let first = conflicting_with_base();
    for exit in [1, 2] {
        let after = looked(&ended(&first, exit).carry, pooled(&[]), 0);
        assert!(!names(&after).contains(&WITHDRAW.to_string()), "{exit}");
        assert!(rc(&after.carry).rebases.is_empty(), "{exit}");
        let failed_to = looked(&ended(&first, exit).carry, lone(), 0);
        assert_eq!(leg_asked(&failed_to, WITHDRAW).bead, "b1", "{exit}");
    }
}

#[test_id(t7z4nz2)]
#[test]
fn a_branch_that_moved_under_its_rebase_is_not_returned() {
    let over = ended(&conflicting_with_base(), 3);
    let unmoved = looked(&over.carry, lone(), 0);
    assert_eq!(leg_asked(&unmoved, WITHDRAW).bead, "b1");
    let mut moved = lone();
    moved.pool[0].tip = "tip-b1-new".into();
    moved.pool[0].sifted_tip = Some("tip-b1-new".into());
    let after = looked(&over.carry, moved, 0);
    assert!(!names(&after).contains(&WITHDRAW.to_string()));
    assert!(names(&after).contains(&ASSEMBLE.to_string()), "{:?}", names(&after));
}

#[test_id(th9c9ez)]
#[test]
fn a_return_that_fails_is_asked_again_and_one_that_succeeds_is_not() {
    let returned = looked(&ended(&conflicting_with_base(), 3).carry, lone(), 0);
    let waiting = looked(&returned.carry, lone(), 0);
    assert!(!names(&waiting).contains(&WITHDRAW.to_string()));
    let refused = withdrawal_refused(&returned);
    assert_eq!(refused.next_wake_ms, Some(NOW + CADENCE_MS));
    let again = looked(&refused.carry, lone(), CADENCE_MS);
    assert_eq!(leg_asked(&again, WITHDRAW).bead, "b1");
    let done = reply(&again, WITHDRAW, ok(&()));
    let after = looked(&done.carry, lone(), 2 * CADENCE_MS);
    assert!(!names(&after).contains(&WITHDRAW.to_string()));
}

#[test_id(tanff5m)]
#[test]
fn a_failed_return_of_a_held_round_lets_it_be_cut_again() {
    let conflicted = ok(&Assembled {
        conflicts: vec![("b1".into(), "tip-b1".into())],
        ..assembled(&[])
    });
    let mut carried = reply(&round_cut(&["b1"]), ASSEMBLE, conflicted.clone()).carry;
    carried.carry.repos.get_mut(R).unwrap().held_keys.clear();
    let second = reply(&observed(&carried, lone()), ASSEMBLE, conflicted);
    assert!(!rc(&second.carry).held_keys.is_empty());
    let refused = withdrawal_refused(&second);
    assert!(rc(&refused.carry).held_keys.is_empty());
    assert_eq!(refused.next_wake_ms, Some(NOW + CADENCE_MS));
    assert!(names(&observed(&refused.carry, lone())).contains(&ASSEMBLE.to_string()));
}
