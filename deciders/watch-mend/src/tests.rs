use decider::Asked;

use super::*;

fn overdue_line(batch: &str, late: u64) -> String {
    format!("MEND-WATCH OVERDUE {batch}#3#unit is MENDING {late}s past its deadline; the sweep did not return it")
}

fn stop(repo: &str, since: u64, reached: Result<bool, String>) -> Stop {
    Stop {
        repo: repo.into(),
        bead: "b-1".into(),
        state: "done".into(),
        since,
        reached,
    }
}

fn store(out: &str) -> Facts {
    Facts {
        reads: [(MEND_WATCH.to_string(), out.to_string())].into(),
        ..Facts::default()
    }
}

fn turn(
    carried: &Carry,
    event: &Event,
    facts: Result<&Facts, &str>,
    now_ms: u64,
) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event,
        now_ms,
        facts,
        delivered: &[],
        carried,
        config: &(),
    })
}

fn observe_answer(outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: OBSERVE.into(),
            input: String::new(),
        },
        outcome,
    }
}

/// The history the store prints for a bead that entered `done` at `since + 1`, or never did.
fn history(reached: bool, since: u64) -> String {
    let rows = if reached {
        serde_json::json!([{"to_state": "done", "applied": 1, "at": since + 1}])
    } else {
        serde_json::json!([{"to_state": "done", "applied": 1, "at": since.saturating_sub(1)}])
    };
    rows.to_string()
}

fn with_history(out: &str, history: &str) -> Facts {
    let mut facts = store(out);
    facts.reads.insert(HISTORY.into(), history.into());
    facts
}

/// The pass on the observe's answer of `stops`: the turn on the answer, then a turn for each bead
/// the cursor names, the store printing `out` and each bead's history, to the turn that decides.
fn answered(carried: &Carry, out: &str, stops: Vec<Stop>, now_ms: u64) -> Decision<Carry> {
    let listed = Standings {
        stops: stops
            .iter()
            .map(|s| Standing {
                repo: s.repo.clone(),
                bead: s.bead.clone(),
                state: s.state.clone(),
                since: s.since,
                unreadable: s
                    .reached
                    .clone()
                    .err()
                    .filter(|why| !why.starts_with("cannot tell")),
            })
            .collect(),
    };
    let body = serde_json::to_string(&listed).unwrap();
    let mut d = turn(
        carried,
        &observe_answer(Outcome::Succeeded(body)),
        Ok(&store(out)),
        now_ms,
    );
    for _ in 0..=stops.len() {
        if d.carry.pass.is_none() {
            return d;
        }
        let read = stops.iter().find(|s| s.bead == d.carry.cursor);
        let facts = match read.map(|s| &s.reached) {
            Some(Ok(reached)) => with_history(out, &history(*reached, read.unwrap().since)),
            Some(Err(_)) => with_history(out, "not json"),
            None => with_history(out, "[]"),
        };
        d = turn(&d.carry, &Event::Woke, Ok(&facts), now_ms);
    }
    d
}

fn requests(d: &Decision<Carry>) -> Vec<&Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) => Some(r),
            _ => None,
        })
        .collect()
}

fn names(d: &Decision<Carry>) -> Vec<&str> {
    requests(d).iter().map(|r| r.name.as_str()).collect()
}

fn carry_of(keys: &[&str]) -> Carry {
    Carry {
        seeded: true,
        seen: keys.iter().map(|k| k.to_string()).collect(),
        ..Carry::default()
    }
}

#[test_id(tcuqujv)]
#[test]
fn an_overdue_mending_row_logs_how_late_it_is_under_a_key_naming_the_turn_time() {
    assert_eq!(
        Decide::default().declares()[0],
        Ask::read(
            MEND_WATCH,
            vec![Arg::text("mend-watch"), Arg::text("--times")]
        )
    );
    let d = answered(
        &Carry::default(),
        &overdue_line("bat", 60),
        vec![],
        1_000_000,
    );
    let asked = requests(&d);
    assert_eq!(asked.len(), 1, "{:?}", d.effects);
    assert_eq!(asked[0].name, LOG_APPEND);
    assert_eq!(asked[0].key, "watch.mend:overdue:bat#3#unit:1000000");
    assert_eq!(asked[0].input, overdue_line("bat", 60));
    assert_eq!(asked[0].deadline_ms, ACT_DEADLINE_MS);
    assert!(d.carry.seeded);
    assert!(d.carry.seen.contains("overdue:bat#3#unit"));
}

#[test_id(tmeabui)]
#[test]
fn an_overdue_row_already_seen_is_silent_and_the_carry_is_unchanged() {
    let before = carry_of(&["overdue:bat#3#unit"]);
    let d = answered(&before, &overdue_line("bat", 60), vec![], 2_000_000);
    assert!(d.effects.is_empty());
    assert_eq!(d.carry, before);
    let unseen = answered(&carry_of(&[]), &overdue_line("bat", 60), vec![], 2_000_000);
    assert_eq!(names(&unseen), [LOG_APPEND]);
}

#[test_id(t4miycx)]
#[test]
fn a_breach_that_clears_leaves_the_seen_set_so_its_return_is_announced_again() {
    let breach = overdue_line("bat", 60);
    let seen = answered(&Carry::default(), &breach, vec![], 0).carry;
    let cleared = answered(&seen, "", vec![], 1_000);
    assert!(cleared.effects.is_empty());
    assert!(cleared.carry.seen.is_empty());
    assert_eq!(
        names(&answered(&cleared.carry, &breach, vec![], 2_000)),
        [LOG_APPEND]
    );
}

#[test_id(ta8kcdq)]
#[test]
fn a_new_breach_beside_a_seen_one_logs_only_the_new_one() {
    let out = format!("{}\n{}", overdue_line("old", 10), overdue_line("new", 10));
    let d = answered(&carry_of(&["overdue:old#3#unit"]), &out, vec![], 0);
    let asked = requests(&d);
    assert_eq!(asked.len(), 1);
    assert!(asked[0].input.contains("new#3#unit"));
    assert_eq!(d.carry.seen.len(), 2);
}

#[test_id(tg9ol2l)]
#[test]
fn a_bead_mended_over_the_daily_limit_logs_and_one_at_the_limit_does_not() {
    assert_eq!(MAX_MENDS_PER_DAY, 2);
    let at_limit = "MEND-WATCH MENDS bd-1 was mended 2 times in 24h (limit 2)";
    assert!(answered(&Carry::default(), at_limit, vec![], 0)
        .effects
        .is_empty());
    let over = "MEND-WATCH MENDS bd-1 was mended 3 times in 24h (limit 2)";
    let d = answered(&Carry::default(), over, vec![], 5);
    assert_eq!(requests(&d)[0].key, "watch.mend:mends:bd-1:5");
    assert_eq!(requests(&d)[0].input, over);
    assert!(d.carry.seen.contains("mends:bd-1"));
}

#[test_id(td6hge6)]
#[test]
fn a_stop_whose_bead_reached_its_state_is_lifted_each_turn_and_logged_once() {
    let stops = || vec![stop("repo-a", 77, Ok(true))];
    let d = answered(&Carry::default(), "", stops(), 9);
    assert_eq!(names(&d), [LOG_APPEND, LIFT_STOP]);
    let asked = requests(&d);
    assert_eq!(
        asked[0].input,
        "pause-sweep: lifted the stop on repo-a: its bead condition was met"
    );
    assert_eq!(asked[1].key, "watch.mend:lift:repo-a:77");
    let lift: Lift = serde_json::from_str(&asked[1].input).unwrap();
    assert_eq!(
        lift,
        Lift {
            repo: "repo-a".into(),
            since: 77
        }
    );
    assert_eq!(names(&answered(&d.carry, "", stops(), 10)), [LIFT_STOP]);
}

#[test_id(t5yu2zn)]
#[test]
fn a_stop_whose_bead_has_not_reached_its_state_is_left_alone_silently() {
    let d = answered(
        &Carry::default(),
        "",
        vec![stop("repo-a", 77, Ok(false))],
        9,
    );
    assert!(d.effects.is_empty());
    assert_eq!(d.carry, carry_of(&[]));
}

#[test_id(tjknli5)]
#[test]
fn a_stop_whose_condition_cannot_be_read_is_kept_and_logged_once_without_a_lift() {
    let stops = || vec![stop("repo-b", 5, Err("until is not bead:ID=STATE".into()))];
    let d = answered(&Carry::default(), "", stops(), 9);
    assert_eq!(names(&d), [LOG_APPEND]);
    assert_eq!(
        requests(&d)[0].input,
        "pause-sweep: kept repo-b: until is not bead:ID=STATE"
    );
    assert!(answered(&d.carry, "", stops(), 10).effects.is_empty());
}

#[test_id(t639i10)]
#[test]
fn a_stop_set_again_with_a_later_since_is_a_new_finding() {
    let first = answered(
        &Carry::default(),
        "",
        vec![stop("repo-a", 1, Err("x".into()))],
        0,
    );
    let second = answered(
        &first.carry,
        "",
        vec![stop("repo-a", 2, Err("x".into()))],
        1,
    );
    assert_eq!(names(&second), [LOG_APPEND]);
}

#[test_id(tjtffw9)]
#[test]
fn an_idle_answer_decides_nothing_and_seeds_the_carry() {
    let d = answered(&Carry::default(), "", vec![], 0);
    assert!(d.effects.is_empty());
    assert!(d.carry.seeded);
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tzzu1ve)]
#[test]
fn the_store_lines_are_logged_as_the_store_printed_them_whatever_the_turn_time() {
    let mends = mends_breach("bd-9", 4).unwrap().line;
    let printed = format!(
        "{}\n{mends}\n{NEXT_DEADLINE}12\nnoise\n{NEXT_AGE_OUT}13\n",
        overdue_line("bat", 60),
    );
    for now_ms in [10_000_000, 99_000_000] {
        let d = answered(&Carry::default(), &printed, vec![], now_ms);
        let lines: Vec<&str> = requests(&d).iter().map(|r| r.input.as_str()).collect();
        assert_eq!(lines, [overdue_line("bat", 60), mends.clone()]);
    }
}

#[test_id(t1v9a2h)]
#[test]
fn malformed_store_lines_log_nothing() {
    let d = answered(
        &Carry::default(),
        "MEND-WATCH OVERDUE nonsense\nMEND-WATCH OVERDUE a#b is MENDING 5s past\nMEND-WATCH MENDS x\n",
        vec![],
        100,
    );
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!(d.carry, carry_of(&[]));
}

#[test_id(tl1f51y)]
#[test]
fn the_next_wake_is_the_earlier_of_the_two_times_the_store_names_in_milliseconds() {
    let wake = |d: Option<u64>, a: Option<u64>| {
        let out: String = [(NEXT_DEADLINE, d), (NEXT_AGE_OUT, a)]
            .iter()
            .filter_map(|(p, t)| t.map(|t| format!("{p}{t}\n")))
            .collect();
        answered(&Carry::default(), &out, vec![], 0).next_wake_ms
    };
    assert_eq!(wake(Some(50), Some(40)), Some(40_000));
    assert_eq!(wake(None, Some(40)), Some(40_000));
    assert_eq!(wake(Some(50), None), Some(50_000));
    assert_eq!(wake(None, None), None);
}

#[test_id(ti368pc)]
#[test]
fn a_wake_asks_the_observe_of_the_stops_and_nothing_else() {
    let carry = carry_of(&["overdue:bat#3#unit"]);
    let d = turn(&carry, &Event::Woke, Ok(&store(&overdue_line("new", 1))), 0);
    assert_eq!(
        d.effects,
        [Effect::Probe(Request {
            name: OBSERVE.into(),
            key: OBSERVE.into(),
            input: String::new(),
            deadline_ms: OBSERVE_DEADLINE_MS,
        })]
    );
    assert_eq!(d.carry, carry);
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(t7v0npy)]
#[test]
fn a_failed_or_lost_observe_or_an_unreadable_store_answer_asks_no_write() {
    let carry = carry_of(&["x"]);
    let breach = overdue_line("bat", 60);
    let stops = serde_json::to_string(&Standings::default()).unwrap();
    for (event, facts) in [
        (
            observe_answer(Outcome::Failed("cannot tell".into())),
            Ok(store(&breach)),
        ),
        (
            observe_answer(Outcome::TimedOut {
                lost_at_restart: false,
            }),
            Ok(store(&breach)),
        ),
        (
            observe_answer(Outcome::Succeeded("not json".into())),
            Ok(store(&breach)),
        ),
        (
            observe_answer(Outcome::Succeeded(stops.clone())),
            Err("store down"),
        ),
        (
            observe_answer(Outcome::Succeeded(stops.clone())),
            Ok(Facts::default()),
        ),
    ] {
        let d = turn(&carry, &event, facts.as_ref().map_err(|e| *e), 0);
        assert!(d.effects.is_empty(), "{event:?}: {:?}", d.effects);
        assert_eq!(d.carry, carry);
        assert_eq!(d.next_wake_ms, None);
    }
    let read = turn(
        &carry,
        &observe_answer(Outcome::Succeeded(stops)),
        Ok(&store(&breach)),
        0,
    );
    assert_eq!(names(&read), [LOG_APPEND]);
}

#[test_id(tv2catk)]
#[test]
fn the_answer_to_a_log_append_or_a_lift_changes_nothing() {
    let carry = carry_of(&["overdue:bat#3#unit"]);
    let out = overdue_line("new", 1);
    for name in [LOG_APPEND, LIFT_STOP] {
        let event = Event::Answered {
            asked: Asked {
                name: name.into(),
                input: "line".into(),
            },
            outcome: Outcome::Failed("disk full".into()),
        };
        let d = turn(&carry, &event, Ok(&store(&out)), 0);
        assert!(d.effects.is_empty());
        assert_eq!(d.carry, carry);
        assert_eq!(d.next_wake_ms, None);
    }
    assert_eq!(names(&answered(&carry, &out, vec![], 0)), [LOG_APPEND]);
}

#[test_id(t741172)]
#[test]
fn each_stops_history_is_read_one_bead_a_turn_the_cursor_naming_it_and_nothing_is_asked_until_all_are_read(
) {
    let observed = Standings {
        stops: vec![
            Standing {
                repo: "a".into(),
                bead: "b-1".into(),
                state: "done".into(),
                since: 5,
                unreadable: None,
            },
            Standing {
                repo: "b".into(),
                bead: "b-2".into(),
                state: "done".into(),
                since: 5,
                unreadable: None,
            },
        ],
    };
    let first = turn(
        &carry_of(&[]),
        &observe_answer(Outcome::Succeeded(
            serde_json::to_string(&observed).unwrap(),
        )),
        Ok(&store("")),
        1_000,
    );
    assert_eq!(first.effects, [Effect::CarryUnjournaled]);
    assert_eq!(
        (first.carry.cursor.as_str(), first.next_wake_ms),
        ("b-1", Some(1_000))
    );
    let second = turn(
        &first.carry,
        &Event::Woke,
        Ok(&with_history("", &history(true, 5))),
        1_000,
    );
    assert_eq!(second.effects, [Effect::CarryUnjournaled]);
    assert_eq!(second.carry.cursor, "b-2");
    let third = turn(
        &second.carry,
        &Event::Woke,
        Ok(&with_history("", &history(false, 5))),
        1_000,
    );
    assert_eq!(third.effects, [Effect::CarryUnjournaled]);
    assert_eq!(
        third.carry.cursor, NO_BEAD,
        "no history is asked for once all are read"
    );
    let judged = turn(&third.carry, &Event::Woke, Ok(&store("")), 1_000);
    assert_eq!(names(&judged), [LOG_APPEND, LIFT_STOP]);
    assert!(judged.carry.pass.is_none());
    assert_eq!(judged.carry.cursor, NO_BEAD);
    let asked = Decide::default().declares()[1].clone();
    assert_eq!(
        asked,
        Ask::read(
            HISTORY,
            vec![
                Arg::text("history"),
                Arg::carried("/cursor", "none"), // not a path: a JSON pointer into the carry
                Arg::text("--machine"),
                Arg::text("bead"),
            ]
        )
    );
}

#[test_id(tifetpf)]
#[test]
fn a_history_the_store_could_not_give_or_printed_unreadably_keeps_the_stop_and_logs_it_cannot_tell()
{
    let observed = Standings {
        stops: vec![Standing {
            repo: "repo-a".into(),
            bead: "b-1".into(),
            state: "done".into(),
            since: 5,
            unreadable: None,
        }],
    };
    let first = turn(
        &carry_of(&[]),
        &observe_answer(Outcome::Succeeded(
            serde_json::to_string(&observed).unwrap(),
        )),
        Ok(&store("")),
        0,
    );
    let down = turn(&first.carry, &Event::Woke, Err("the store is down"), 0);
    assert_eq!(down.carry.cursor, NO_BEAD);
    let judged = turn(&down.carry, &Event::Woke, Ok(&store("")), 0);
    assert_eq!(names(&judged), [LOG_APPEND]);
    assert_eq!(
        requests(&judged)[0].input,
        "pause-sweep: kept repo-a: cannot tell: the store is down"
    );
    let garbled = turn(
        &first.carry,
        &Event::Woke,
        Ok(&with_history("", "not json")),
        0,
    );
    let judged = turn(&garbled.carry, &Event::Woke, Ok(&store("")), 0);
    assert!(requests(&judged)[0]
        .input
        .starts_with("pause-sweep: kept repo-a: cannot tell: history"));
}

#[test_id(t8rkb6r)]
#[test]
fn the_carry_the_earlier_release_journaled_reads_back_with_no_pass_and_no_cursor() {
    let legacy: Carry =
        serde_json::from_str(r#"{"seeded":true,"seen":["overdue:bat#3#unit"]}"#).unwrap();
    assert_eq!(legacy, carry_of(&["overdue:bat#3#unit"]));
    assert_eq!(legacy.cursor, NO_BEAD);
}

#[test_id(th9ehvy)]
#[test]
fn a_stop_is_lifted_only_by_an_applied_entry_into_its_state_since_it_was_set() {
    let h = |to: &str, applied: u64, at: u64| serde_json::json!({"to_state": to, "applied": applied, "at": at.to_string()});
    let rows = vec![h("REWORK", 1, 100), h("CERTIFIED", 1, 200)];
    assert!(entered_state(&rows, "REWORK", 100));
    assert!(!entered_state(&rows, "REWORK", 101));
    assert!(!entered_state(&[h("REWORK", 0, 150)], "REWORK", 100));
}
