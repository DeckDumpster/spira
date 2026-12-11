use decider::Facts;

use super::*;

const NOW: u64 = 1_234;

fn config() -> Config {
    Config { gap_ms: 600_000 }
}

fn turn(carried: &Carry, event: &Event, facts: Result<&Facts, &str>) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event,
        now_ms: NOW,
        facts,
        delivered: &[],
        carried,
        config: &config(),
    })
}

fn head_facts(seq: Option<u64>) -> Facts {
    let body = match seq {
        Some(n) => format!(r#"{{"seq":{n}}}"#),
        None => "{}".into(),
    };
    Facts {
        reads: [(HEAD.to_string(), body)].into(),
        ..Facts::default()
    }
}

fn woke(carried: &Carry, head: Option<u64>) -> Decision<Carry> {
    turn(carried, &Event::Woke, Ok(&head_facts(head)))
}

fn answer(name: &str, input: &str, outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: name.into(),
            input: input.into(),
        },
        outcome,
    }
}

fn observed(carried: &Carry, snap: &Snapshot) -> Decision<Carry> {
    let body = serde_json::to_string(snap).unwrap();
    turn(
        carried,
        &answer(OBSERVE, "", Outcome::Succeeded(body)),
        Ok(&Facts::default()),
    )
}

fn close(id: &str) -> Close {
    Close {
        id: id.into(),
        why: "landed".into(),
        reason: "landed".into(),
    }
}

fn carry(seq: Option<u64>, beads: &[(&str, Phase)]) -> Carry {
    Carry {
        through_seq: seq,
        beads: beads.iter().map(|(i, p)| (i.to_string(), *p)).collect(),
        pending: vec![],
    }
}

fn since(seq: u64, work: Vec<Close>) -> Snapshot {
    Snapshot {
        pass: Pass::Since,
        through_seq: Some(seq),
        work,
        ..Snapshot::default()
    }
}

fn scan(input: &str) -> Effect {
    Effect::Probe(Request {
        name: OBSERVE.into(),
        key: "content.close:scan".into(),
        input: input.into(),
        deadline_ms: OBSERVE_DEADLINE_MS,
    })
}

fn skew_check() -> Effect {
    Effect::Request(Request::store_call(
        &format!("content.close:skew-check:{NOW}"),
        &["skew-check"],
        SKEW_CHECK_DEADLINE_MS,
    ))
}

fn close_request(id: &str) -> Effect {
    Effect::Request(Request {
        name: CLOSE.into(),
        key: format!("content-close/{id}"),
        input: serde_json::to_string(&close(id)).unwrap(),
        deadline_ms: CLOSE_DEADLINE_MS,
    })
}

fn close_answer(id: &str, outcome: Outcome) -> Event {
    answer(CLOSE, &serde_json::to_string(&close(id)).unwrap(), outcome)
}

fn pending(seq: Option<u64>, beads: &[(&str, Phase)], held: &[&str]) -> Carry {
    Carry {
        pending: held.iter().map(|i| close(i)).collect(),
        ..carry(seq, beads)
    }
}

#[test_id(tpp4927)]
#[test]
fn a_decider_built_from_its_cadence_reads_the_declared_head_and_asks_the_observe_to_start_the_cursor_there(
) {
    let values = |v: &str| Values::of([(CADENCE_KEY, v), ("SPIRA_DB", "db"), ("SPIRA_RUN", "run")]);
    let built = Decide::configure(&values("600")).unwrap();
    assert_eq!(Decide::min_gap_ms(&built), 600_000);
    assert!(Decide::configure(&values("0"))
        .unwrap_err()
        .contains(CADENCE_KEY));
    let decide = Decide::default();
    assert_eq!(
        decide.declares(),
        [Ask::read(
            HEAD,
            vec![Arg::text("event-seq"), Arg::text("--head")]
        )]
    );
    let d = decide.decide(&Input {
        event: &Event::Woke,
        now_ms: NOW,
        facts: Ok(&head_facts(Some(7))),
        delivered: &[],
        carried: &Carry::default(),
        config: &built,
    });
    assert_eq!(
        (d.carry, d.effects, d.next_wake_ms),
        (Carry::default(), vec![scan("head:7")], None)
    );
}

#[test_id(t7ong0g)]
#[test]
fn a_head_the_world_is_not_halted_for_starts_the_cursor_and_a_halted_one_does_not() {
    let start = Snapshot {
        through_seq: Some(7),
        ..Snapshot::default()
    };
    let d = observed(&Carry::default(), &start);
    assert_eq!((d.carry.through_seq, d.effects), (Some(7), vec![]));
    let halted = Snapshot {
        world_halted: true,
        ..start
    };
    assert_eq!(observed(&Carry::default(), &halted).carry, Carry::default());
}

#[test_id(tymd44i)]
#[test]
fn a_halted_world_makes_a_scan_a_no_op() {
    let c = carry(Some(5), &[]);
    let listing = since(9, vec![close("x")]);
    assert_eq!(observed(&c, &listing).effects, [skew_check()]);
    let halted = Snapshot {
        world_halted: true,
        ..listing
    };
    let d = observed(&c, &halted);
    assert_eq!((d.carry, d.effects), (c, vec![]));
}

#[test_id(tdavgmp)]
#[test]
fn a_wake_whose_head_stands_at_the_carried_seq_asks_nothing_and_a_moved_one_scans() {
    let c = carry(Some(5), &[]);
    let d = woke(&c, Some(5));
    assert_eq!((&d.carry, d.effects.len()), (&c, 0));
    assert_eq!(woke(&c, Some(6)).effects, [scan("since:5")]);
}

#[test_id(tlt4suu)]
#[test]
fn a_wake_with_no_head_read_or_none_named_asks_nothing() {
    let c = carry(Some(3), &[]);
    assert_eq!(woke(&c, Some(4)).effects, [scan("since:3")]);
    assert!(woke(&c, None).effects.is_empty());
    let unread = turn(&c, &Event::Woke, Err("the store is down"));
    assert_eq!((unread.carry, unread.effects), (c, vec![]));
}

#[test_id(tj55wtw)]
#[test]
fn a_moved_head_asks_for_a_scan_from_the_carried_seq_naming_the_owed_beads() {
    let c = carry(
        Some(5),
        &[
            ("a", Phase::Open),
            ("b", Phase::Failed),
            ("c", Phase::Closed),
            ("d", Phase::CloseRequested),
        ],
    );
    let d = woke(&c, Some(9));
    assert_eq!((d.carry, d.effects), (c, vec![scan("since:5 a b")]));
}

#[test_id(t2eyu4i)]
#[test]
fn a_scan_that_lists_a_close_holds_it_and_asks_the_skew_check_keyed_by_the_time() {
    let d = observed(&carry(Some(5), &[]), &since(9, vec![close("x")]));
    assert_eq!(d.carry.through_seq, Some(9));
    assert_eq!(d.carry.pending, [close("x")]);
    assert_eq!(d.effects, [skew_check()]);
}

#[test_id(twk6z4w)]
#[test]
fn a_scan_lists_work_asks_and_epics_alike() {
    let snap = Snapshot {
        asks: vec![close("ask")],
        epics: vec![close("epic")],
        ..since(9, vec![close("work")])
    };
    let d = observed(&carry(Some(5), &[]), &snap);
    let ids: Vec<&str> = d.carry.pending.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["work", "ask", "epic"]);
}

#[test_id(t3waeqi)]
#[test]
fn a_scan_that_lists_nothing_moves_the_cursor_and_asks_for_nothing() {
    let d = observed(&carry(Some(5), &[]), &since(9, vec![]));
    assert_eq!((d.carry, d.effects), (carry(Some(9), &[]), vec![]));
}

#[test_id(tw1sjnx)]
#[test]
fn a_scan_never_moves_the_cursor_backwards() {
    let d = observed(&carry(Some(9), &[]), &since(4, vec![close("x")]));
    assert_eq!(d.carry.through_seq, Some(9));
    assert_eq!(d.effects, [skew_check()]);
}

#[test_id(t9g6ava)]
#[test]
fn a_cannot_tell_scan_keeps_the_cursor_so_the_next_scan_names_the_same_ground() {
    let snap = Snapshot {
        cannot_tell: Some("asks unread".into()),
        ..since(9, vec![close("x")])
    };
    let d = observed(&carry(Some(5), &[]), &snap);
    assert_eq!(d.carry.through_seq, Some(5));
    assert_eq!(d.carry.pending, [close("x")]);
    assert_eq!(d.effects, [skew_check()]);
}

#[test_id(tii8s4g)]
#[test]
fn a_named_bead_the_store_no_longer_lists_is_owed_nothing() {
    let c = carry(
        Some(5),
        &[
            ("gone", Phase::Failed),
            ("kept", Phase::Open),
            ("unnamed", Phase::Open),
        ],
    );
    let snap = Snapshot {
        named: vec!["gone".into(), "kept".into()],
        ..since(9, vec![close("kept")])
    };
    let d = observed(&c, &snap);
    assert!(!d.carry.beads.contains_key("gone"));
    assert!(d.carry.beads.contains_key("kept") && d.carry.beads.contains_key("unnamed"));
    assert_eq!(d.carry.pending, [close("kept")]);
}

#[test_id(thvrgh3)]
#[test]
fn a_listed_bead_already_closed_or_in_flight_is_not_closed_again() {
    let c = carry(
        Some(5),
        &[("done", Phase::Closed), ("busy", Phase::CloseRequested)],
    );
    let d = observed(
        &c,
        &since(9, vec![close("done"), close("busy"), close("new")]),
    );
    assert_eq!(d.carry.pending, [close("new")]);
    assert_eq!(d.effects, [skew_check()]);
}

#[test_id(t1g6t9q)]
#[test]
fn a_failed_bead_listed_again_is_held_for_another_close() {
    let d = observed(
        &carry(Some(5), &[("x", Phase::Failed)]),
        &since(9, vec![close("x")]),
    );
    assert_eq!(d.carry.pending, [close("x")]);
    assert_eq!(d.effects, [skew_check()]);
}

#[test_id(tz9v4do)]
#[test]
fn a_fresh_listing_replaces_a_held_close_of_the_same_id() {
    let c = pending(Some(5), &[], &["x", "y"]);
    let mut fresh = close("x");
    fresh.why = "dropped".into();
    let d = observed(&c, &since(9, vec![fresh.clone()]));
    assert_eq!(d.carry.pending, [close("y"), fresh]);
}

#[test_id(tikldz9)]
#[test]
fn closed_ids_are_pruned_past_the_keep_bound_unless_still_listed() {
    let mut c = carry(Some(5), &[]);
    for n in 0..=CLOSED_KEEP {
        c.beads.insert(format!("c{n}"), Phase::Closed);
    }
    c.beads.insert("owed".into(), Phase::Open);
    let d = observed(&c, &since(9, vec![close("c0")]));
    assert_eq!(
        d.carry.beads.keys().collect::<Vec<_>>(),
        ["c0", "owed"],
        "only a closed id still listed, and every owed one, is kept"
    );
}

#[test_id(tsp64px)]
#[test]
fn closed_ids_are_kept_while_the_carry_is_within_the_bound() {
    let c = carry(Some(5), &[("c", Phase::Closed)]);
    let d = observed(&c, &since(9, vec![]));
    assert_eq!(d.carry, carry(Some(9), &[("c", Phase::Closed)]));
}

#[test_id(tggmxys)]
#[test]
fn a_green_skew_check_asks_one_close_per_held_bead_keyed_by_its_id() {
    let c = pending(Some(9), &[("b", Phase::Failed)], &["a", "b"]);
    let d = turn(
        &c,
        &answer(SKEW_CHECK, "", Outcome::Succeeded("ok".into())),
        Ok(&Facts::default()),
    );
    assert_eq!(d.effects, [close_request("a"), close_request("b")]);
    assert_eq!(
        d.carry,
        carry(
            Some(9),
            &[("a", Phase::CloseRequested), ("b", Phase::CloseRequested)]
        )
    );
}

#[test_id(t22yl65)]
#[test]
fn a_red_skew_check_closes_nothing_and_leaves_the_batch_owed_to_the_next_scan() {
    let c = pending(Some(9), &[], &["a"]);
    for red in [
        Outcome::Failed("exit 3".into()),
        Outcome::TimedOut {
            lost_at_restart: false,
        },
    ] {
        let d = turn(&c, &answer(SKEW_CHECK, "", red), Ok(&Facts::default()));
        assert_eq!(
            (d.carry, d.effects),
            (carry(Some(9), &[("a", Phase::Open)]), vec![])
        );
    }
}

#[test_id(tauc05m)]
#[test]
fn a_green_skew_check_over_a_bead_already_closed_is_refused_by_name_and_changes_nothing() {
    let green = answer(SKEW_CHECK, "", Outcome::Succeeded("ok".into()));
    let c = pending(Some(9), &[("a", Phase::Closed)], &["a"]);
    let d = turn(&c, &green, Ok(&Facts::default()));
    assert_eq!((d.carry, d.effects), (c, vec![]));
    let owed = pending(Some(9), &[("a", Phase::Failed)], &["a"]);
    assert_eq!(
        turn(&owed, &green, Ok(&Facts::default())).effects,
        [close_request("a")]
    );
}

#[test_id(tbyyk5s)]
#[test]
fn a_close_answer_settles_the_bead_its_request_named_as_closed_or_failed() {
    let c = carry(Some(9), &[("a", Phase::CloseRequested)]);
    let ok = turn(
        &c,
        &close_answer("a", Outcome::Succeeded("a".into())),
        Ok(&Facts::default()),
    );
    assert_eq!(ok.carry.beads["a"], Phase::Closed);
    for failed in [
        Outcome::Failed("exit 1".into()),
        Outcome::TimedOut {
            lost_at_restart: false,
        },
    ] {
        let d = turn(&c, &close_answer("a", failed), Ok(&Facts::default()));
        assert_eq!(d.carry.beads["a"], Phase::Failed);
    }
}

#[test_id(ts73q2c)]
#[test]
fn a_close_answer_for_a_bead_not_awaiting_one_changes_nothing() {
    let c = carry(
        Some(9),
        &[("a", Phase::Closed), ("b", Phase::CloseRequested)],
    );
    let stray = turn(
        &c,
        &close_answer("a", Outcome::Failed("late".into())),
        Ok(&Facts::default()),
    );
    assert_eq!(stray.carry, c);
    let awaited = turn(
        &c,
        &close_answer("b", Outcome::Failed("x".into())),
        Ok(&Facts::default()),
    );
    assert_eq!(awaited.carry.beads["b"], Phase::Failed);
}

#[test_id(ty4h58v)]
#[test]
fn an_answer_to_a_request_the_task_does_not_make_changes_nothing() {
    let c = pending(Some(9), &[], &["a"]);
    let stray = turn(
        &c,
        &answer("content.close.other", "", Outcome::Succeeded("x".into())),
        Ok(&Facts::default()),
    );
    assert_eq!((&stray.carry, stray.effects.len()), (&c, 0));
    let heard = turn(
        &c,
        &Event::Heard {
            tag: "x".into(),
            body: String::new(),
        },
        Ok(&Facts::default()),
    );
    assert_eq!((&heard.carry, heard.effects.len()), (&c, 0));
    let green = answer(SKEW_CHECK, "", Outcome::Succeeded("ok".into()));
    assert_eq!(
        turn(&c, &green, Ok(&Facts::default())).effects,
        [close_request("a")]
    );
}

#[test_id(t5knm7x)]
#[test]
fn a_failed_or_unreadable_observe_changes_nothing() {
    let c = carry(Some(5), &[]);
    for o in [
        Outcome::Failed("socket".into()),
        Outcome::TimedOut {
            lost_at_restart: true,
        },
        Outcome::Succeeded("not json".into()),
    ] {
        let d = turn(&c, &answer(OBSERVE, "since:5", o), Ok(&Facts::default()));
        assert_eq!((&d.carry, d.effects.len()), (&c, 0));
    }
    assert_eq!(observed(&c, &since(9, vec![])).carry.through_seq, Some(9));
}

#[test_id(t29inxq)]
#[test]
fn a_skew_check_lost_at_a_restart_is_asked_again() {
    let c = pending(Some(9), &[], &["a"]);
    let lost = Outcome::TimedOut {
        lost_at_restart: true,
    };
    let Effect::Request(asked) = skew_check() else { unreachable!() };
    let d = turn(&c, &answer(SKEW_CHECK, &asked.input, lost), Ok(&Facts::default()));
    assert_eq!((d.carry, d.effects), (c, vec![skew_check()]));
}

#[test_id(toq62zo)]
#[test]
fn a_close_lost_at_a_restart_returns_its_bead_to_open_for_the_next_scan() {
    let lost = || Outcome::TimedOut {
        lost_at_restart: true,
    };
    let c = carry(
        Some(9),
        &[("a", Phase::CloseRequested), ("b", Phase::Closed)],
    );
    let d = turn(&c, &close_answer("a", lost()), Ok(&Facts::default()));
    assert_eq!(d.carry.beads["a"], Phase::Open);
    let settled = turn(&c, &close_answer("b", lost()), Ok(&Facts::default()));
    assert_eq!(settled.carry.beads["b"], Phase::Closed);
}

#[test_id(tlr66oc)]
#[test]
fn a_close_shadowed_under_observe_returns_its_bead_to_open_and_asks_nothing() {
    let c = carry(Some(9), &[("a", Phase::CloseRequested)]);
    let d = turn(
        &c,
        &close_answer("a", Outcome::Shadowed),
        Ok(&Facts::default()),
    );
    assert_eq!(d.carry.beads["a"], Phase::Open);
    assert!(d.effects.is_empty(), "{:?}", d.effects);
}

#[test_id(tgruij3)]
#[test]
fn a_close_answer_whose_input_does_not_decode_changes_nothing() {
    let c = carry(Some(9), &[("a", Phase::CloseRequested)]);
    let d = turn(
        &c,
        &answer(CLOSE, "not json", Outcome::Succeeded("a".into())),
        Ok(&Facts::default()),
    );
    assert_eq!(d.carry, c);
    let decoded = turn(
        &c,
        &close_answer("a", Outcome::Succeeded("a".into())),
        Ok(&Facts::default()),
    );
    assert_eq!(decoded.carry.beads["a"], Phase::Closed);
}
