use super::*;

const NOW: u64 = 1_000_000;
const CADENCE_MS: u64 = 60_000;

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

fn answer(outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: PUBLISH.into(),
            input: String::new(),
        },
        outcome,
    }
}

fn snapshot(published: bool, reason: &str) -> Event {
    let body = serde_json::to_string(&Snapshot {
        published,
        reason: reason.into(),
    })
    .unwrap();
    answer(Outcome::Succeeded(body))
}

fn published_carry() -> Carry {
    Carry {
        phase: Phase::Published,
        published_at: Some(5),
    }
}

#[test_id(ttxqors)]
#[test]
fn a_wake_asks_the_store_to_publish_as_a_probe() {
    let d = turn(&Carry::default(), &Event::Woke);
    let [Effect::Probe(p)] = &d.effects[..] else {
        panic!("{:?}", d.effects)
    };
    assert_eq!((p.name.as_str(), p.deadline_ms), (PUBLISH, 5_000));
    assert_eq!(d.carry, Carry::default());
}

#[test_id(tuptn1t)]
#[test]
fn the_first_published_answer_is_recorded() {
    let d = turn(&Carry::default(), &snapshot(true, ""));
    assert_eq!(
        d.carry,
        Carry {
            phase: Phase::Published,
            published_at: None
        }
    );
    assert!(d.effects.is_empty());
}

#[test_id(tkk2qmp)]
#[test]
fn a_steady_store_changes_nothing_after_the_first_publish() {
    let c = published_carry();
    for event in [snapshot(true, ""), snapshot(false, "unchanged, 3s old")] {
        assert_eq!(turn(&c, &event).carry, c);
    }
}

#[test_id(ttaiinu)]
#[test]
fn a_skip_does_not_record_a_publish() {
    let d = turn(&Carry::default(), &snapshot(false, "below floor"));
    assert_eq!(d.carry, Carry::default());
}

#[test_id(tpzbtst)]
#[test]
fn the_next_wake_is_a_republish_period_after_a_publish() {
    let d = turn(&Carry::default(), &snapshot(true, ""));
    assert_eq!(d.next_wake_ms, Some(NOW + REPUBLISH_MS));
    assert_eq!(REPUBLISH_MS, 14 * 60_000);
}

#[test_id(talljv1)]
#[test]
fn a_skip_naming_its_age_is_due_when_the_section_is_republish_old() {
    let d = turn(&published_carry(), &snapshot(false, "unchanged, 300s old"));
    assert_eq!(d.next_wake_ms, Some(NOW + REPUBLISH_MS - 300_000));
}

#[test_id(tywdvez)]
#[test]
fn a_skip_older_than_the_republish_period_is_due_a_cadence_on() {
    let d = turn(&published_carry(), &snapshot(false, "9999s"));
    assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS));
}

#[test_id(tuedjq0)]
#[test]
fn a_skip_that_names_no_age_is_asked_again_a_cadence_on() {
    let d = turn(&Carry::default(), &snapshot(false, "below floor"));
    assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS));
}

#[test_id(t2m0qdm)]
#[test]
fn a_failed_or_lost_publish_is_retried_a_cadence_on_and_changes_nothing() {
    let c = published_carry();
    for outcome in [
        Outcome::Failed("socket".into()),
        Outcome::TimedOut {
            lost_at_restart: false,
        },
        Outcome::TimedOut {
            lost_at_restart: true,
        },
        Outcome::Succeeded("not json".into()),
    ] {
        let d = turn(&c, &answer(outcome.clone()));
        assert_eq!(
            (d.carry, d.next_wake_ms, d.effects.is_empty()),
            (c.clone(), Some(NOW + CADENCE_MS), true),
            "{outcome:?}"
        );
    }
}

#[test_id(tvahygr)]
#[test]
fn a_cadence_is_read_from_the_declared_key_in_seconds_and_a_zero_one_is_refused() {
    let at = |v: &str| Decide::configure(&Values::of([(CADENCE_KEY, v)]));
    assert_eq!(at("45").unwrap().cadence_ms, 45_000);
    assert_eq!(Decide::min_gap_ms(&at("45").unwrap()), 45_000);
    assert!(at("0").unwrap_err().contains(CADENCE_KEY));
}
