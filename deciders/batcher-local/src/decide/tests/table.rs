use super::kit::*;
use super::*;

#[test_id(tt67ki9)]
#[test]
fn the_step_table_allows_each_of_its_rows_and_refuses_the_others() {
    for (from, on, to) in TABLE {
        assert_eq!(step(*from, *on), Ok(*to), "{from:?} on {on:?}");
    }
    let refused = step(State::Done, Trigger::Landed).unwrap_err();
    assert!(refused.contains("Done"), "{refused}");
    assert!(step(State::Assembling, Trigger::Opened).is_err());
    let cut = round_cut(&["b1"]);
    let assembled = round_assembled(&["b1"]);
    let open = |carried: &Decision<Kept>, input: &str| {
        answer(&carried.carry, ROUND_OPEN, input, ok(&named("B1")))
    };
    let moved = open(&assembled, &input_of(&assembled, ROUND_OPEN));
    assert_eq!(
        (state_of(&assembled.carry), state_of(&moved.carry)),
        (State::Opened, State::Certifying),
        "Opened on Opened is a row"
    );
    let refused = open(&cut, &input_of(&cut, ASSEMBLE));
    assert_eq!(
        state_of(&refused.carry),
        State::Assembling,
        "Assembling on Opened is none"
    );
    assert_eq!(refused.carry.carry, cut.carry.carry);
    assert!(refused.effects.is_empty(), "{:?}", names(&refused));
}

#[test_id(tkxa7tu)]
#[test]
fn only_the_states_that_run_a_round_drive_one() {
    let driving_after = |d: &Decision<Kept>| driving(&serde_json::to_string(&d.carry).unwrap());
    assert!(driving_after(&round_certifying(&["b1"])));
    assert!(!driving_after(&observed(&Kept::default(), pooled(&[]))));
    let stopped = Repo {
        stopped: true,
        ..pooled(&["b1"])
    };
    let held = observed(&Kept::default(), stopped);
    assert_eq!(state_of(&held.carry), State::Held);
    assert!(!driving_after(&held));
}

#[test_id(tn62fxg)]
#[test]
fn the_policy_reads_its_pinned_keys_and_keeps_the_default_for_the_rest() {
    let configured = |pins: &[(&str, &str)]| {
        let values = Values::of(KEYS.iter().map(|k| {
            let v = pins.iter().find(|(p, _)| p == k).map_or("", |(_, v)| *v);
            (*k, v)
        }));
        Decide::configure(&values).unwrap()
    };
    let c = configured(&[
        ("SPIRA_BATCHER_ORPHAN_REDRIVE_SECS", " 11 "),
        ("SPIRA_BATCHER_WALL_SECS", "7"),
        ("SPIRA_ROUND_MAX_OPEN", "0"),
        ("SPIRA_BATCHER_PAUSE_LIFT_SECS", "13"),
    ]);
    let p = &c.policy;
    assert_eq!(
        (p.orphan_wait_s, p.wall_ms, p.max_open, p.pause_lift_s),
        (11, 7_000, 1, 13)
    );
    assert_eq!(p.max_members, Policy::default().max_members);
    assert_eq!(
        configured(&[("SPIRA_ROUND_MAX_OPEN", "3")]).policy.max_open,
        3
    );
    assert_eq!(
        configured(&[("SPIRA_BATCHER_WALL_SECS", "soon")]).policy,
        Policy::default()
    );
    let carry = round_certifying(&["b1"]).carry;
    let at = rc(&carry).leg_at_ms + LEG_START_GRACE_MS;
    assert_eq!(
        turn_at(&c, at, Event::Woke, &carry, &quiet()).next_wake_ms,
        Some(rc(&carry).leg_at_ms + 7_000 + LEG_GRACE_MS + 1),
        "the pinned wall is the leg's deadline"
    );
}
