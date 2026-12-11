use super::*;

const NOW: u64 = 10_000;

fn reading(passes: u64, leaves: Option<u64>) -> Reading {
    Reading {
        passes,
        infra_incomplete_share: 0.0,
        over_cap_share: 0.0,
        slots_in_use: vec![],
        oldest_leaves_in: leaves,
    }
}

fn turn(carried: &Carry, event: &Event) -> Decision<Carry> {
    Decide.decide(&Input {
        event,
        now_ms: NOW,
        facts: Ok(&decider::Facts::default()),
        delivered: &[],
        carried,
        config: &(),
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

fn observed(r: &Reading) -> Event {
    answer(OBSERVE, Outcome::Succeeded(serde_json::to_string(r).unwrap()))
}

fn published(r: Reading) -> Carry {
    Carry { published: Some(r) }
}

#[test_id(t3cbh69)]
#[test]
fn a_wake_asks_the_program_for_the_reading_as_a_probe() {
    let d = turn(&Carry::default(), &Event::Woke);
    let [Effect::Probe(p)] = &d.effects[..] else {
        panic!("{:?}", d.effects)
    };
    assert_eq!((p.name.as_str(), p.deadline_ms), (OBSERVE, 10_000));
    assert_eq!((d.carry, d.next_wake_ms), (Carry::default(), None));
}

#[test_id(t3ayyiz)]
#[test]
fn a_reading_unlike_the_published_one_is_published_as_a_journaled_request() {
    let carry = published(reading(1, None));
    let d = turn(&carry, &observed(&reading(2, None)));
    let [Effect::Request(r)] = &d.effects[..] else {
        panic!("{:?}", d.effects)
    };
    assert_eq!(
        (r.name.as_str(), r.key.as_str(), r.deadline_ms),
        (PUBLISH, "VmPool/pool", 30_000)
    );
    assert_eq!(d.carry, carry);
}

#[test_id(tofv62y)]
#[test]
fn a_reading_equal_to_the_published_one_is_published_quietly() {
    let carry = published(reading(1, Some(5)));
    let d = turn(&carry, &observed(&reading(1, Some(5))));
    let [Effect::Quiet(r)] = &d.effects[..] else {
        panic!("{:?}", d.effects)
    };
    assert_eq!((r.name.as_str(), r.key.as_str()), (PUBLISH, "VmPool/pool"));
}

#[test_id(tc23s7q)]
#[test]
fn the_first_reading_after_a_start_is_a_journaled_publish() {
    let d = turn(&Carry::default(), &observed(&reading(0, None)));
    assert!(matches!(&d.effects[..], [Effect::Request(_)]), "{:?}", d.effects);
}

#[test_id(tuiswv5)]
#[test]
fn the_next_wake_is_when_the_oldest_pass_leaves_the_hour() {
    let at = |leaves| turn(&Carry::default(), &observed(&reading(1, leaves))).next_wake_ms;
    assert_eq!(at(Some(60)), Some(NOW + 60_000));
    assert_eq!(at(None), None);
}

#[test_id(t1mh3cr)]
#[test]
fn a_publish_that_succeeded_carries_the_reading_it_answered_and_is_refreshed_before_the_section_lapses() {
    let body = serde_json::to_string(&reading(3, Some(9))).unwrap();
    let d = turn(&Carry::default(), &answer(PUBLISH, Outcome::Succeeded(body)));
    assert_eq!(d.carry.published, Some(reading(3, Some(9))));
    assert!(d.effects.is_empty());
    assert_eq!(d.next_wake_ms, Some(NOW + REFRESH_MS));
    assert_eq!(REFRESH_MS, 1_500_000);
}

#[test_id(t0488rq)]
#[test]
fn a_failed_timed_out_or_lost_publish_leaves_the_carry_so_the_next_wake_asks_again() {
    let carry = published(reading(1, None));
    for outcome in [
        Outcome::Failed("refused".into()),
        Outcome::TimedOut {
            lost_at_restart: false,
        },
        Outcome::TimedOut {
            lost_at_restart: true,
        },
    ] {
        let d = turn(&carry, &answer(PUBLISH, outcome));
        assert_eq!((d.carry, d.effects, d.next_wake_ms), (carry.clone(), vec![], None));
    }
}

#[test_id(t1grjym)]
#[test]
fn a_shadowed_publish_changes_nothing_so_nothing_is_recorded_as_published() {
    let carry = published(reading(1, None));
    let d = turn(&carry, &answer(PUBLISH, Outcome::Shadowed));
    assert_eq!((d.carry, d.effects, d.next_wake_ms), (carry, vec![], None));
}

#[test_id(tc69elx)]
#[test]
fn an_answer_that_is_not_a_reading_or_a_failed_observe_asks_for_nothing() {
    let carry = published(reading(1, None));
    for event in [
        answer(PUBLISH, Outcome::Succeeded("not json".into())),
        answer(OBSERVE, Outcome::Succeeded("not json".into())),
        answer(
            OBSERVE,
            Outcome::TimedOut {
                lost_at_restart: true,
            },
        ),
        answer(OBSERVE, Outcome::Failed("no pool".into())),
    ] {
        let d = turn(&carry, &event);
        assert_eq!((d.carry, d.effects, d.next_wake_ms), (carry.clone(), vec![], None));
    }
}
