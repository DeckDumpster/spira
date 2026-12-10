use decider::{Asked, Decider, Effect, Event, Facts, Input, Outcome};

use super::*;

fn held(id: &str) -> Observation {
    Observation {
        holder: Some(Holder {
            invocation: id.into(),
        }),
        ..Observation::default()
    }
}

fn snap(obs: Observation) -> Snapshot {
    Snapshot {
        obs,
        ..Snapshot::default()
    }
}

fn reading(state: ReadingState, last_ack_ms: Option<u64>) -> Reading {
    Reading {
        state,
        since_ms: 0,
        last_ack_ms,
        unacked: 3,
    }
}

fn with_reading(r: Reading, run_down: bool) -> Snapshot {
    Snapshot {
        obs: held("a"),
        reading: Some(r),
        run_down,
        ..Snapshot::default()
    }
}

fn config() -> Config {
    Config {
        look: Look {
            run: "r/run".into(),
            settings: "r/settings".into(),
            releases: "r/releases".into(),
            sub_socket: "r/sock".into(),
        },
    }
}

fn turn(carry: &Carry, event: &Event, now_ms: u64) -> decider::Decision<Carry> {
    let facts = Facts::default();
    Decide.decide(&Input {
        event,
        now_ms,
        facts: Ok(&facts),
        delivered: &[],
        carried: carry,
        config: &config(),
    })
}

fn answered(name: &str, outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: name.into(),
            input: String::new(),
        },
        outcome,
    }
}

fn look(carry: &Carry, s: &Snapshot, now_ms: u64) -> decider::Decision<Carry> {
    let body = serde_json::to_string(s).unwrap();
    turn(carry, &answered(OBSERVE, Outcome::Succeeded(body)), now_ms)
}

fn named<'a>(d: &'a decider::Decision<Carry>, name: &str) -> Vec<&'a Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) if r.name == name => Some(r),
            _ => None,
        })
        .collect()
}

fn after_first(s: &Snapshot) -> Carry {
    look(&Carry::default(), s, 0).carry
}

#[test_id(tulw52c)]
#[test]
fn a_session_with_no_holder_is_started_and_remembered_as_started() {
    let d = look(&Carry::default(), &snap(Observation::default()), 70_000);
    let start = named(&d, START);
    assert_eq!(start.len(), 1);
    assert_eq!(start[0].key, "concierge.ensure:70000");
    assert!(start[0].input.contains(SERVICE));
    assert!(named(&d, ALERT).is_empty());
    let started = d.carry.started.expect("started");
    assert!(!started.start_failed && !started.alerted);
    assert_eq!(d.carry.held, Some(Observation::default()));
}

#[test_id(tpra0xq)]
#[test]
fn a_session_held_the_same_way_as_last_time_is_left_alone() {
    let carry = after_first(&snap(held("a")));
    assert!(named(&look(&carry, &snap(held("a")), 9), START).is_empty());
}

#[test_id(t69m9ne)]
#[test]
fn a_moved_record_settings_or_release_restarts_the_session() {
    let carry = after_first(&snap(held("a")));
    for moved in [
        Observation {
            record: Some(Record {
                id: "x".into(),
                cwd: String::new(),
            }),
            ..held("a")
        },
        Observation {
            settings_mtime_ms: Some(5),
            ..held("a")
        },
        Observation {
            release_target: Some("r2".into()),
            ..held("a")
        },
    ] {
        assert_eq!(named(&look(&carry, &snap(moved), 9), START).len(), 1);
    }
}

#[test_id(t9bffks)]
#[test]
fn a_new_holder_restarts_only_when_a_holder_was_held_before() {
    let carry = after_first(&snap(held("a")));
    assert_eq!(named(&look(&carry, &snap(held("b")), 9), START).len(), 1);
    let was_empty = Carry {
        held: Some(Observation::default()),
        ..Carry::default()
    };
    assert!(named(&look(&was_empty, &snap(held("b")), 9), START).is_empty());
}

#[test_id(t6ln8ju)]
#[test]
fn a_refused_start_is_mailed_once_with_the_log_path_and_not_retried_against_the_same_observation() {
    let obs = Observation::default();
    let started = look(&Carry::default(), &snap(obs.clone()), 1).carry;
    let refused = turn(&started, &answered(START, Outcome::Failed("refused".into())), 2);
    assert!(refused.carry.started.as_ref().unwrap().start_failed);
    let d = look(&refused.carry, &snap(obs.clone()), 3);
    assert!(named(&d, START).is_empty());
    let alert = named(&d, ALERT);
    assert_eq!(alert.len(), 1);
    assert!(alert[0].input.contains("the start was refused"), "{}", alert[0].input);
    assert!(alert[0].input.contains("r/run/concierge.log"), "{}", alert[0].input);
    assert!(alert[0].key.starts_with("concierge.ensure:alert:"));
    let again = look(&d.carry, &snap(obs), 4);
    assert!(named(&again, START).is_empty() && named(&again, ALERT).is_empty());
}

#[test_id(thc6wya)]
#[test]
fn a_unit_whose_result_is_not_success_is_mailed_with_that_result_and_not_restarted() {
    let obs = Observation::default();
    let carry = after_first(&snap(obs.clone()));
    let red = Snapshot {
        obs,
        unit_result: Some("exit-code".into()),
        ..Snapshot::default()
    };
    let d = look(&carry, &red, 5);
    assert!(named(&d, START).is_empty());
    let alert = named(&d, ALERT);
    assert_eq!(alert.len(), 1);
    assert!(alert[0].input.contains("the unit's Result is exit-code"));
}

#[test_id(t4s1skl)]
#[test]
fn a_start_lost_at_a_restart_is_not_a_refusal_and_a_start_that_timed_out_is() {
    let started = look(&Carry::default(), &snap(Observation::default()), 1).carry;
    let lost = Outcome::TimedOut {
        lost_at_restart: true,
    };
    let d = turn(&started, &answered(START, lost), 2);
    assert!(!d.carry.started.as_ref().unwrap().start_failed);
    let slow = Outcome::TimedOut {
        lost_at_restart: false,
    };
    let d = turn(&started, &answered(START, slow), 2);
    assert!(d.carry.started.as_ref().unwrap().start_failed);
}

#[test_id(tcdh7qj)]
#[test]
fn a_start_shadowed_under_observe_is_not_a_refusal() {
    let started = look(&Carry::default(), &snap(Observation::default()), 1).carry;
    let d = turn(&started, &answered(START, Outcome::Shadowed), 2);
    assert!(!d.carry.started.as_ref().unwrap().start_failed);
    assert!(
        d.effects.iter().all(|e| !matches!(e, Effect::Request(_))),
        "{:?}",
        d.effects
    );
}

#[test_id(teazgoi)]
#[test]
fn an_unconfirmed_session_is_mailed_once_through_the_alert_effect_and_looked_at_again_a_cadence_on() {
    let mut s = snap(held("a"));
    s.reading = Some(reading(ReadingState::Unconfirmed, Some(5)));
    let d = look(&Carry::default(), &s, 100);
    let alert = named(&d, ALERT);
    assert_eq!(alert.len(), 1);
    assert!(alert[0].key.starts_with("concierge.ensure:reading:"));
    assert!(alert[0].input.contains("not reading its deliveries"));
    assert_eq!(d.next_wake_ms, Some(100 + CADENCE_MS));
    let again = look(&d.carry, &s, 200);
    assert!(named(&again, ALERT).is_empty(), "one mail for the episode");
    assert_eq!(again.next_wake_ms, Some(200 + CADENCE_MS));
}

#[test_id(t8m351c)]
#[test]
fn a_session_reading_is_never_mailed_and_clears_the_states_already_mailed() {
    let s = with_reading(reading(ReadingState::Unconfirmed, Some(1)), false);
    let d = look(&Carry::default(), &s, 1);
    assert_eq!(named(&d, ALERT).len(), 1);
    let ok = with_reading(reading(ReadingState::Reading, Some(2)), false);
    let d = look(&d.carry, &ok, 2);
    assert!(named(&d, ALERT).is_empty());
    assert_eq!(d.next_wake_ms, None);
    assert!(d.carry.reading_alerted.is_empty());
    assert_eq!(named(&look(&d.carry, &s, 3), ALERT).len(), 1, "a new episode is mailed again");
}

#[test_id(tltm4zd)]
#[test]
fn a_state_not_reading_is_mailed_with_its_unacked_count_and_last_ack_and_each_state_once() {
    let s = with_reading(reading(ReadingState::Unconfirmed, Some(40)), false);
    let d = look(&Carry::default(), &s, 1);
    let line = &named(&d, ALERT)[0].input;
    assert!(line.contains("unconfirmed, unacked 3, last_ack_ms 40"), "{line}");
    assert!(named(&look(&d.carry, &s, 2), ALERT).is_empty());
    let gone = with_reading(reading(ReadingState::Gone, Some(40)), false);
    assert_eq!(named(&look(&d.carry, &gone, 3), ALERT).len(), 1, "another state is its own mail");
}

#[test_id(tzp4yoy)]
#[test]
fn a_reader_that_never_acked_is_gone_by_design_and_neither_mailed_nor_looked_at_again() {
    let s = with_reading(reading(ReadingState::Gone, None), false);
    let d = look(&Carry::default(), &s, 1);
    assert!(named(&d, ALERT).is_empty());
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(t1wxwzx)]
#[test]
fn a_run_that_is_down_is_mailed_with_unknown_unacked_and_keeps_the_last_ack_it_knew() {
    let up = with_reading(reading(ReadingState::Reading, Some(90)), false);
    let carry = look(&Carry::default(), &up, 1).carry;
    assert_eq!(carry.reading_acked_ms, Some(90));
    let down = with_reading(reading(ReadingState::Gone, None), true);
    let d = look(&carry, &down, 2);
    let line = &named(&d, ALERT)[0].input;
    assert!(line.contains("unknown (run does not answer)"), "{line}");
    assert!(line.contains("last_ack_ms 90"), "{line}");
    assert_eq!(d.carry.reading_acked_ms, Some(90));
}

#[test_id(tm6esh8)]
#[test]
fn a_change_of_the_last_ack_alone_is_kept_off_the_journal_and_a_change_of_anything_else_is_not() {
    let up = |ack| with_reading(reading(ReadingState::Reading, Some(ack)), false);
    let carry = look(&Carry::default(), &up(1), 1).carry;
    let d = look(&carry, &up(2), 2);
    assert_eq!(d.carry.reading_acked_ms, Some(2));
    assert!(d.effects.contains(&Effect::CarryUnjournaled));
    let d = look(&carry, &snap(held("b")), 3);
    assert!(!d.effects.contains(&Effect::CarryUnjournaled));
}

#[test_id(t6dtks6)]
#[test]
fn the_first_wake_waits_a_minute_and_the_look_after_it_names_the_configured_paths() {
    let first = turn(&Carry::default(), &Event::Woke, 1_000);
    assert!(first.effects.is_empty());
    assert_eq!(first.next_wake_ms, Some(1_000 + FIRST_LOOK_MS));
    let d = turn(&first.carry, &Event::Woke, 1_000 + FIRST_LOOK_MS);
    let Effect::Probe(p) = &d.effects[0] else {
        panic!("{:?}", d.effects)
    };
    assert_eq!(p.name, OBSERVE);
    let asked: Look = serde_json::from_str(&p.input).unwrap();
    assert_eq!(asked, config().look);
}

#[test_id(tbx4ui8)]
#[test]
fn an_observe_that_failed_or_answered_garbage_asks_for_nothing() {
    for outcome in [
        Outcome::Failed("no manager".into()),
        Outcome::Succeeded("garbage".into()),
    ] {
        let d = turn(&Carry::default(), &answered(OBSERVE, outcome), 1);
        assert!(d.effects.is_empty());
        assert_eq!(d.carry, Carry::default());
    }
}
