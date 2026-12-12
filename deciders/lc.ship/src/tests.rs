use super::*;

const NOW: u64 = 10_000_000;
const CADENCE_MS: u64 = 30_000;

fn turn(carried: &Carry, event: &Event) -> Decision<Carry> {
    Decide.decide(&Input {
        event,
        now_ms: NOW,
        facts: Ok(&decider::Facts::default()),
        delivered: &[],
        carried,
        config: &Config {
            cadence_ms: CADENCE_MS,
        },
    })
}

fn answer(name: &str, outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: name.into(),
            input: String::new(),
        },
        outcome,
    }
}

fn queue(queued: u64, oldest: &str) -> Queue {
    Queue {
        queued,
        oldest: oldest.into(),
    }
}

fn observed(carry: &Carry, revlog: Queue, snapshot: Queue) -> Decision<Carry> {
    let snap = Snapshot {
        dir: "ship-dir".into(),
        revlog,
        snapshot,
    };
    turn(carry, &answer(OBSERVE, Outcome::Succeeded(serde_json::to_string(&snap).unwrap())))
}

fn drains(d: &Decision<Carry>) -> Vec<(&str, &str, &str, u64)> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Probe(r) => Some((r.name.as_str(), r.key.as_str(), r.input.as_str(), r.deadline_ms)),
            _ => None,
        })
        .collect()
}

#[test_id(t55ih5j)]
#[test]
fn a_wake_asks_the_program_what_the_queues_hold_as_a_probe() {
    let d = turn(&Carry::default(), &Event::Woke);
    let [Effect::Probe(p)] = &d.effects[..] else {
        panic!("{:?}", d.effects)
    };
    assert_eq!((p.name.as_str(), p.deadline_ms), (OBSERVE, 10_000));
    assert_eq!((d.carry, d.next_wake_ms), (Carry::default(), None));
}

#[test_id(tnzcuvq)]
#[test]
fn a_kind_with_objects_queued_is_drained_by_its_own_request_with_the_oldest_in_the_key() {
    let d = observed(&Carry::default(), queue(2, "r-1"), queue(1, "s-1"));
    assert_eq!(d.carry, Carry { revlog: Some(NOW), snapshot: Some(NOW), ..Default::default() });
    assert_eq!(
        drains(&d),
        [
            (DRAIN, format!("lc.ship/revlog/r-1/{NOW}").as_str(), "ship-dir", 3_600_000),
            (DRAIN_SNAPSHOT, format!("lc.ship/snapshot/s-1/{NOW}").as_str(), "ship-dir", 3_600_000),
        ]
    );
}

#[test_id(tz7vjld)]
#[test]
fn the_carry_is_kept_in_memory_only_so_a_restart_starts_idle() {
    let d = observed(&Carry::default(), queue(1, "r"), queue(0, ""));
    assert_eq!(d.effects.last(), Some(&Effect::CarryUnjournaled));
    let idle = observed(&Carry::default(), queue(0, ""), queue(0, ""));
    assert!(idle.effects.is_empty(), "an unchanged carry says nothing: {:?}", idle.effects);
}

#[test_id(tynlaoi)]
#[test]
fn an_empty_queue_asks_for_nothing_and_stays_idle() {
    let d = observed(&Carry::default(), queue(0, ""), queue(0, ""));
    assert_eq!((drains(&d).len(), d.next_wake_ms), (0, None));
    assert_eq!(d.carry, Carry::default());
}

#[test_id(tvyr6wb)]
#[test]
fn a_kind_with_a_drain_in_flight_is_left_alone_while_the_other_is_still_asked() {
    let carry = Carry {
        revlog: Some(NOW - 1_000),
        snapshot: None,
        ..Default::default()
    };
    let d = observed(&carry, queue(5, "r"), queue(1, "s"));
    assert_eq!(d.carry, Carry { revlog: Some(NOW - 1_000), snapshot: Some(NOW), ..Default::default() });
    assert_eq!(drains(&d).iter().map(|d| d.0).collect::<Vec<_>>(), [DRAIN_SNAPSHOT]);
}

#[test_id(tjqnz8a)]
#[test]
fn a_drain_asked_longer_ago_than_its_deadline_counts_as_idle_and_is_asked_again() {
    let carry = Carry {
        revlog: Some(NOW - DRAIN_DEADLINE_MS),
        snapshot: None,
        ..Default::default()
    };
    let d = observed(&carry, queue(1, "r"), queue(0, ""));
    assert_eq!(d.carry.revlog, Some(NOW));
    assert_eq!(drains(&d).len(), 1);
    let d = observed(&carry, queue(0, ""), queue(0, ""));
    assert_eq!((d.carry.revlog, drains(&d).len()), (None, 0));
}

#[test_id(t5ca69j)]
#[test]
fn an_answer_returns_only_its_own_kind_to_idle_whether_it_succeeded_failed_or_timed_out() {
    let busy = Carry {
        revlog: Some(1),
        snapshot: Some(2),
        ..Default::default()
    };
    for outcome in [
        Outcome::Succeeded("1 object(s) uploaded".into()),
        Outcome::Failed("refused".into()),
        Outcome::TimedOut { lost_at_restart: false },
        Outcome::TimedOut { lost_at_restart: true },
    ] {
        let d = turn(&busy, &answer(DRAIN, outcome.clone()));
        assert_eq!(d.carry, Carry { revlog: None, snapshot: Some(2), failures: u32::from(outcome.failed()) }, "{outcome:?}");
        let d = turn(&busy, &answer(DRAIN_SNAPSHOT, outcome.clone()));
        assert_eq!(d.carry, Carry { revlog: Some(1), snapshot: None, failures: u32::from(outcome.failed()) }, "{outcome:?}");
    }
}

#[test_id(tsvjhqy)]
#[test]
fn a_failed_or_timed_out_drain_is_asked_again_a_minute_later_and_a_successful_or_lost_one_is_not() {
    let busy = Carry {
        revlog: Some(1),
        snapshot: None,
        ..Default::default()
    };
    let wake = |outcome| turn(&busy, &answer(DRAIN, outcome)).next_wake_ms;
    assert_eq!(wake(Outcome::Failed("no".into())), decider::retry_at_ms(1, NOW));
    assert_eq!(wake(Outcome::TimedOut { lost_at_restart: false }), decider::retry_at_ms(1, NOW));
    assert_eq!(wake(Outcome::Succeeded("0 object(s) uploaded".into())), None);
    assert_eq!(wake(Outcome::TimedOut { lost_at_restart: true }), None);
}

#[test_id(tj016n8)]
#[test]
fn a_shadowed_drain_changes_nothing_and_an_answer_to_the_observe_that_is_not_a_snapshot_asks_nothing() {
    let busy = Carry {
        revlog: Some(1),
        snapshot: None,
        ..Default::default()
    };
    let d = turn(&busy, &answer(DRAIN, Outcome::Shadowed));
    assert_eq!((d.carry, d.effects, d.next_wake_ms), (busy.clone(), vec![], None));
    for event in [
        answer(OBSERVE, Outcome::Succeeded("not json".into())),
        answer(OBSERVE, Outcome::Failed("no store".into())),
        answer(OBSERVE, Outcome::TimedOut { lost_at_restart: true }),
    ] {
        let d = turn(&busy, &event);
        assert_eq!((d.carry, d.effects, d.next_wake_ms), (busy.clone(), vec![], None));
    }
}

#[test_id(t7ntpnk)]
#[test]
fn the_cadence_is_a_positive_number_of_seconds_and_the_ship_directory_a_declared_key() {
    let ok = Values::of([(CADENCE_KEY, "2"), (DIR_KEY, "")]);
    assert_eq!(Decide::configure(&ok), Ok(Config { cadence_ms: 2_000 }));
    for bad in [Values::of([(CADENCE_KEY, "0"), (DIR_KEY, "")]), Values::of([(CADENCE_KEY, "2")])] {
        assert!(Decide::configure(&bad).is_err());
    }
    assert_eq!(Decide::min_gap_ms(&Config { cadence_ms: 2_000 }), 2_000);
}
