use super::kit::*;
use super::*;

#[test_id(tmhbs63)]
#[test]
fn a_merged_round_is_opened_in_the_queue_with_the_assembled_tree() {
    let d = round_assembled(&["b1", "b2"]);
    assert_eq!(state_of(&d.carry), State::Opened);
    assert_eq!(names(&d), [ROUND_OPEN]);
    let open = leg_asked(&d, ROUND_OPEN);
    assert_eq!((open.wt.as_str(), open.base.as_str()), ("wt0", "base0"));
    assert_eq!(open.members, members(&["b1", "b2"]));
    assert_eq!(rc(&d.carry).members, members(&["b1", "b2"]));
}

#[test_id(tyh0xvn)]
#[test]
fn an_assemble_that_merged_nothing_holds_its_key_and_goes_idle() {
    let cut = round_cut(&["b1"]);
    let key = leg_asked(&cut, ASSEMBLE).round_key;
    let d = reply(&cut, ASSEMBLE, ok(&assembled(&[])));
    assert!(d.effects.is_empty(), "{:?}", names(&d));
    assert_eq!(state_of(&d.carry), State::Idle);
    assert_eq!(rc(&d.carry).held_keys, [key]);
    assert!(rc(&d.carry).round_key.is_none());
}

#[test_id(ty9gtt1)]
#[test]
fn the_held_keys_kept_are_bounded() {
    let mut carry = Kept::default();
    for n in 0..HELD_KEYS + 3 {
        let cut = observed(&carry, pooled(&[&format!("b{n}")]));
        carry = reply(&cut, ASSEMBLE, ok(&assembled(&[]))).carry;
    }
    assert_eq!(rc(&carry).held_keys.len(), HELD_KEYS);
}

#[test_id(trd016n)]
#[test]
fn a_failed_assemble_goes_idle_naming_the_error_and_counting_the_repeats() {
    let first = reply(&round_cut(&["b1"]), ASSEMBLE, failed(" git broke "));
    assert!(first.effects.is_empty(), "{:?}", names(&first));
    assert_eq!(state_of(&first.carry), State::Idle);
    assert_eq!(
        rc(&first.carry).assemble_failed,
        Some(("git broke".into(), 1))
    );
    assert!(rc(&first.carry).held_keys.is_empty());
    let cut = observed(&first.carry, pooled(&["b1"]));
    let second = reply(&cut, ASSEMBLE, failed("git broke"));
    assert_eq!(
        rc(&second.carry).assemble_failed,
        Some(("git broke".into(), 2))
    );
    let cut = observed(&second.carry, pooled(&["b1"]));
    let merged = reply(&cut, ASSEMBLE, ok(&assembled(&["b1"])));
    assert!(rc(&merged.carry).assemble_failed.is_none());
}

#[test_id(tb6dziy)]
#[test]
fn an_assemble_lost_at_a_restart_forgets_the_round_so_it_is_cut_again() {
    let d = reply(&round_cut(&["b1"]), ASSEMBLE, lost());
    assert!(d.effects.is_empty(), "{:?}", names(&d));
    assert_eq!(state_of(&d.carry), State::Idle);
    assert!(d
        .carry
        .carry
        .repos
        .get(R)
        .is_none_or(|r| r.round_key.is_none() && r.assemble_failed.is_none()));
    let again = observed(&d.carry, pooled(&["b1"]));
    assert!(names(&again).contains(&ASSEMBLE.to_string()));
}

fn conflicting(merged: &[&str], tip: &str) -> Outcome {
    ok(&Assembled {
        conflicts: vec![("b2".into(), tip.into())],
        ..assembled(merged)
    })
}

fn versioned(ids: &[&str]) -> Repo {
    let mut repo = pooled(ids);
    for m in repo.pool.iter_mut().filter(|m| m.id == "b2") {
        m.version = 4;
    }
    repo
}

#[test_id(tl7vagm)]
#[test]
fn a_conflict_counts_a_streak_per_tip_and_withdraws_the_member_at_the_limit() {
    let once = reply(
        &observed(&Kept::default(), versioned(&["b2"])),
        ASSEMBLE,
        conflicting(&[], "tip-b2"),
    );
    assert_eq!(
        rc(&once.carry).conflict_streaks["b2"],
        ("tip-b2".to_string(), 1)
    );
    assert!(!names(&once).contains(&WITHDRAW.to_string()));
    let moved = reply(
        &observed(&once.carry, versioned(&["b2", "b3"])),
        ASSEMBLE,
        conflicting(&[], "tip-b2-moved"),
    );
    assert_eq!(
        rc(&moved.carry).conflict_streaks["b2"],
        ("tip-b2-moved".to_string(), 1),
        "a conflict at another tip starts the streak again"
    );
    assert!(!names(&moved).contains(&WITHDRAW.to_string()));
    let limit = reply(
        &observed(&moved.carry, versioned(&["b2", "b3", "b4"])),
        ASSEMBLE,
        conflicting(&["b4"], "tip-b2-moved"),
    );
    assert_eq!(key_of(&limit, WITHDRAW), "b2:4");
    assert_eq!(leg_asked(&limit, WITHDRAW).bead, "b2");
    assert!(!rc(&limit.carry).conflict_streaks.contains_key("b2"));
}

fn conflicting_with_b1(tip: &str) -> Outcome {
    ok(&Assembled {
        conflicts: vec![("b2".into(), tip.into())],
        details: [(
            "b2".to_string(),
            batcher_pure::cut::MergeConflict {
                tip: tip.into(),
                base: "base0".into(),
                landing_ref: "local/main".into(),
                round_files: vec!["worker-git/Cargo.toml".into()],
                ahead: vec!["b1".into()],
                ..batcher_pure::cut::MergeConflict::default()
            },
        )]
        .into(),
        ..assembled(&[])
    })
}

#[test_id(tvj421j)]
#[test]
fn a_member_that_merges_clears_its_conflict_streak() {
    let once = reply(
        &observed(&Kept::default(), versioned(&["b2"])),
        ASSEMBLE,
        conflicting(&[], "tip-b2"),
    );
    assert!(rc(&once.carry).conflict_streaks.contains_key("b2"));
    let merged = reply(
        &observed(&once.carry, versioned(&["b2", "b3"])),
        ASSEMBLE,
        ok(&assembled(&["b2", "b3"])),
    );
    assert!(rc(&merged.carry).conflict_streaks.is_empty());
}

#[test_id(twjo9gu)]
#[test]
fn a_member_conflicting_with_the_base_is_sent_to_rebase_on_it() {
    let d = reply(
        &round_cut(&["b1", "b2"]),
        ASSEMBLE,
        ok(&Assembled {
            base_conflicts: vec!["b2".into()],
            ..assembled(&["b1"])
        }),
    );
    assert_eq!(names(&d), [REBASE_STALE, ROUND_OPEN]);
    let rebase = leg_asked(&d, REBASE_STALE);
    assert_eq!(
        (rebase.bead.as_str(), rebase.base.as_str()),
        ("b2", "base0")
    );
    assert_eq!(rebase.key, rebase.unit);
}

#[test_id(tbv17pv)]
#[test]
fn a_moved_base_is_recorded_with_the_time_it_was_seen() {
    let d = round_assembled(&["b1"]);
    assert_eq!(rc(&d.carry).base_moved, Some(("base0".into(), NOW)));
}

#[test_id(t01revj)]
#[test]
fn a_named_round_starts_its_certify_leg_and_carries_the_leg_unit() {
    let d = round_certifying(&["b1"]);
    assert_eq!(state_of(&d.carry), State::Certifying);
    assert_eq!(names(&d), [CERTIFY]);
    let leg = leg_asked(&d, CERTIFY);
    assert_eq!(rc(&d.carry).batch.as_deref(), Some("B1"));
    assert_eq!(rc(&d.carry).leg.as_deref(), Some(leg.unit.as_str()));
    assert_eq!(key_of(&d, CERTIFY), leg.unit);
    assert_eq!(rc(&d.carry).leg_at_ms, NOW);
    assert_eq!(leg.batch, "B1");
}

#[test_id(tv0twty)]
#[test]
fn a_round_open_that_names_no_batch_and_refuses_none_ends_the_cut() {
    let d = reply(
        &round_assembled(&["b1"]),
        ROUND_OPEN,
        Outcome::Succeeded("{}".into()),
    );
    assert!(!names(&d).contains(&CERTIFY.to_string()));
    assert_eq!(state_of(&d.carry), State::Idle);
    assert!(no_batch(&d.carry));
}

#[test_id(trapso5)]
#[test]
fn a_round_open_that_fails_ends_the_cut_too() {
    let d = reply(
        &round_assembled(&["b1"]),
        ROUND_OPEN,
        failed("queue refused"),
    );
    assert!(!names(&d).contains(&CERTIFY.to_string()));
    assert_eq!(state_of(&d.carry), State::Idle);
}

#[test_id(t1qxg76)]
#[test]
fn a_round_open_lost_at_a_restart_changes_nothing() {
    let asked = round_assembled(&["b1"]);
    let d = reply(&asked, ROUND_OPEN, lost());
    assert!(d.effects.is_empty(), "{:?}", names(&d));
    assert_eq!(d.carry.carry, asked.carry.carry);
}

fn refusing(id: &str, kind: &str) -> Outcome {
    ok(&Opened {
        refused: vec![(id.into(), kind.into(), "why".into())],
        ..Opened::default()
    })
}

#[test_id(ty3z2db)]
#[test]
fn members_the_queue_refuses_are_set_aside_and_the_round_is_asked_for_again_with_the_rest() {
    let d = reply(
        &round_assembled(&["b1", "b2"]),
        ROUND_OPEN,
        refusing("b2", "round-conflict"),
    );
    assert_eq!(state_of(&d.carry), State::Opened);
    assert_eq!(rc(&d.carry).members, members(&["b1"]));
    assert_eq!(rc(&d.carry).refused["b2"].2, "round-conflict");
    assert_eq!(leg_asked(&d, ROUND_OPEN).members, members(&["b1"]));
}

#[test_id(tjwd6jy)]
#[test]
fn a_refusal_of_every_member_ends_the_cut_with_nothing_abandoned() {
    let d = reply(
        &round_assembled(&["b1"]),
        ROUND_OPEN,
        refusing("b1", "round-conflict"),
    );
    assert!(d.effects.is_empty(), "{:?}", names(&d));
    assert_eq!(state_of(&d.carry), State::Idle);
}

#[test_id(tpj2fum)]
#[test]
fn a_refused_pool_read_kind_leaves_only_this_leg_and_is_not_remembered() {
    let d = reply(
        &round_assembled(&["b1", "b2"]),
        ROUND_OPEN,
        refusing("b2", "held"),
    );
    assert!(rc(&d.carry).refused.is_empty());
    assert_eq!(rc(&d.carry).members, members(&["b1"]));
}

#[test_id(tnrvzfw)]
#[test]
fn a_member_refused_because_the_in_force_read_failed_is_asked_for_at_the_next_cut() {
    let refused = reply(
        &round_assembled(&["b1", "b2"]),
        ROUND_OPEN,
        refusing("b2", "in-force-unread"),
    );
    assert_eq!(leg_asked(&refused, ROUND_OPEN).members, members(&["b1"]));
    let certifying = reply(&refused, ROUND_OPEN, ok(&named("B1")));
    let landing = leg_ran(&certifying.carry, Exit::Code(0), "");
    let landed = reply(&landing, LAND, Outcome::Succeeded("{}".into()));
    assert_eq!(state_of(&landed.carry), State::Idle);

    let cut = observed(&landed.carry, pooled(&["b2"]));
    let assembled = reply(&cut, ASSEMBLE, ok(&assembled(&["b2"])));
    assert_eq!(leg_asked(&assembled, ROUND_OPEN).members, members(&["b2"]));
    let opened = reply(&assembled, ROUND_OPEN, ok(&named("B2")));
    assert_eq!(rc(&opened.carry).batch.as_deref(), Some("B2"));
    assert_eq!(rc(&opened.carry).members, members(&["b2"]));
}

#[test_id(tvc0md2)]
#[test]
fn an_assemble_or_a_round_open_shadowed_under_observe_ends_the_cut_and_is_not_asked_again() {
    let assemble = reply(&round_cut(&["b1"]), ASSEMBLE, Outcome::Shadowed);
    assert!(assemble.effects.is_empty(), "{:?}", names(&assemble));
    assert_eq!(state_of(&assemble.carry), State::Idle);
    let open = reply(&round_assembled(&["b1"]), ROUND_OPEN, Outcome::Shadowed);
    assert!(
        !names(&open).contains(&ROUND_OPEN.to_string()),
        "{:?}",
        names(&open)
    );
    assert_eq!(state_of(&open.carry), State::Idle);
}

#[test_id(tvav2wc)]
#[test]
fn a_conflict_is_noted_on_the_member_once_with_the_members_and_files_it_conflicts_over() {
    let first = reply(
        &observed(&Kept::default(), versioned(&["b1", "b2"])),
        ASSEMBLE,
        conflicting_with_b1("tip-b2"),
    );
    assert!(names(&first).contains(&NOTE_LEFT_OUT.to_string()), "{:?}", names(&first));
    let left: Vec<batcher_pure::cut::LeftOut> =
        serde_json::from_str(&leg_asked(&first, NOTE_LEFT_OUT).why).unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!((left[0].id.as_str(), left[0].tip.as_str()), ("b2", "tip-b2"));
    let line = left[0].line(R);
    assert!(line.contains("b1") && line.contains("worker-git/Cargo.toml"), "{line}");
    let again = reply(
        &observed(&first.carry, versioned(&["b1", "b2", "b3"])),
        ASSEMBLE,
        conflicting_with_b1("tip-b2"),
    );
    assert!(!names(&again).contains(&NOTE_LEFT_OUT.to_string()), "{:?}", names(&again));
}

#[test_id(tc5flg3)]
#[test]
fn the_cut_that_withdraws_a_member_sends_no_conflict_note_even_over_other_members() {
    let first = reply(
        &observed(&Kept::default(), versioned(&["b1", "b2"])),
        ASSEMBLE,
        conflicting_with_b1("tip-b2"),
    );
    let Outcome::Succeeded(body) = conflicting_with_b1("tip-b2") else {
        unreachable!()
    };
    let mut other: Assembled = serde_json::from_str(&body).unwrap();
    other.details.get_mut("b2").unwrap().ahead = vec!["b3".into()];
    let second = reply(
        &observed(&first.carry, versioned(&["b1", "b2", "b3"])),
        ASSEMBLE,
        ok(&other),
    );
    assert!(names(&second).contains(&WITHDRAW.to_string()), "{:?}", names(&second));
    assert!(!names(&second).contains(&NOTE_LEFT_OUT.to_string()), "{:?}", names(&second));
}

#[test_id(t1o151n)]
#[test]
fn a_failed_conflict_note_is_forgotten_and_one_noted_earlier_is_not() {
    let mut kept = Kept::default();
    kept.carry
        .repos
        .entry(R.into())
        .or_default()
        .conflict_noted
        .insert("b9".into(), ("key".into(), "tip-b9".into()));
    let first = reply(
        &observed(&kept, versioned(&["b1", "b2"])),
        ASSEMBLE,
        conflicting_with_b1("tip-b2"),
    );
    let lost = reply(&first, NOTE_LEFT_OUT, failed("no"));
    assert_eq!(
        rc(&lost.carry).conflict_noted.keys().collect::<Vec<_>>(),
        ["b9"]
    );
}

fn unchanged(landed: &str, merged: &[&str]) -> Outcome {
    ok(&Assembled {
        unchanged: vec![Unchanged {
            id: "b2".into(),
            tip: "tip-b2".into(),
            landed: landed.into(),
        }],
        ..assembled(merged)
    })
}

#[test_id(tfa9n8h)]
#[test]
fn a_member_with_nothing_to_merge_is_settled_and_the_rest_are_cut_without_it() {
    let alone = reply(
        &observed(&Kept::default(), versioned(&["b2"])),
        ASSEMBLE,
        unchanged("sha0", &[]),
    );
    assert_eq!(names(&alone), [SETTLE_UNCHANGED]);
    assert_eq!(key_of(&alone, SETTLE_UNCHANGED), "b2:4:unchanged");
    let leg = leg_asked(&alone, SETTLE_UNCHANGED);
    assert_eq!((leg.bead.as_str(), leg.head.as_str(), leg.why.as_str()), ("b2", "tip-b2", "sha0"));
    let beside = reply(
        &observed(&Kept::default(), versioned(&["b1", "b2"])),
        ASSEMBLE,
        unchanged("", &["b1"]),
    );
    assert_eq!(names(&beside), [SETTLE_UNCHANGED, ROUND_OPEN]);
}

#[test_id(t4hyk1k)]
#[test]
fn a_settle_that_failed_is_asked_again_and_one_that_worked_is_not() {
    let asked = reply(
        &observed(&Kept::default(), versioned(&["b2"])),
        ASSEMBLE,
        unchanged("", &[]),
    );
    let failed_once = reply(&asked, SETTLE_UNCHANGED, failed("store away"));
    let again = observed(&failed_once.carry, versioned(&["b2"]));
    assert!(names(&again).contains(&ASSEMBLE.to_string()), "{:?}", names(&again));
    let done = reply(&asked, SETTLE_UNCHANGED, Outcome::Succeeded("{}".into()));
    let quiet = observed(&done.carry, versioned(&["b2"]));
    assert!(!names(&quiet).contains(&ASSEMBLE.to_string()), "{:?}", names(&quiet));
}
