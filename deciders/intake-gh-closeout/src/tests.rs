use super::*;
use decider::Facts;

const NOW: u64 = 1_000_000;
const CADENCE_MS: u64 = 30_000;

fn config() -> Config {
    let values = Values::of(KEYS.iter().map(|k| (*k, if *k == CADENCE_KEY { "30" } else { "pinned" })));
    Decide::configure(&values).unwrap()
}

fn pending(rows: &[(&str, u64)]) -> Facts {
    let rows: Vec<_> = rows
        .iter()
        .map(|(id, attempts)| serde_json::json!({ "bead_id": id, "attempts": attempts }))
        .collect();
    Facts {
        reads: [(PENDING.to_string(), serde_json::Value::Array(rows).to_string())].into(),
        ..Facts::default()
    }
}

fn turn(event: &Event, facts: Result<&Facts, &str>) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event,
        now_ms: NOW,
        facts,
        delivered: &[],
        carried: &Carry::default(),
        config: &config(),
    })
}

fn observed(halted: bool) -> Event {
    Event::Answered {
        asked: Asked {
            name: OBSERVE.into(),
            input: String::new(),
        },
        outcome: Outcome::Succeeded(serde_json::to_string(&Halt { halted }).unwrap()),
    }
}

fn drain_answered(outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: DRAIN.into(),
            input: String::new(),
        },
        outcome,
    }
}

fn requests(d: &Decision<Carry>) -> Vec<(&str, &str)> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) => Some((r.name.as_str(), r.key.as_str())),
            _ => None,
        })
        .collect()
}

#[test_id(tfxr3m7)]
#[test]
fn a_wake_asks_whether_the_world_is_halted_as_a_probe_and_wakes_a_cadence_on() {
    let d = turn(&Event::Woke, Ok(&Facts::default()));
    let [Effect::Probe(p)] = &d.effects[..] else {
        panic!("expected one probe: {:?}", d.effects)
    };
    assert_eq!((p.name.as_str(), p.deadline_ms), (OBSERVE, OBSERVE_DEADLINE_MS));
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tcdm5rv)]
#[test]
fn a_pending_closeout_is_drained_keyed_by_its_rows_and_attempts_with_the_pinned_config() {
    let facts = pending(&[("b", 1), ("a", 0)]);
    let d = turn(&observed(false), Ok(&facts));
    assert_eq!(requests(&d), [(DRAIN, "gh-closeout/a:0,b:1")]);
    let Effect::Request(r) = &d.effects[0] else { unreachable!() };
    assert_eq!(r.deadline_ms, DRAIN_DEADLINE_MS);
    let pinned: BTreeMap<String, String> = serde_json::from_str(&r.input).unwrap();
    assert_eq!(pinned, config().pinned);
    assert_eq!(pinned["SPIRA_SKULD_LABEL"], "pinned");
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(txw0nze)]
#[test]
fn a_halted_world_drains_nothing() {
    let facts = pending(&[("a", 0)]);
    assert_eq!(requests(&turn(&observed(false), Ok(&facts))).len(), 1);
    let d = turn(&observed(true), Ok(&facts));
    assert!(d.effects.is_empty());
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tjg7zd9)]
#[test]
fn nothing_pending_or_pending_unreadable_drains_nothing() {
    assert_eq!(requests(&turn(&observed(false), Ok(&pending(&[("a", 0)])))).len(), 1);
    assert!(turn(&observed(false), Ok(&pending(&[]))).effects.is_empty());
    let unreadable = Facts {
        reads: [(PENDING.to_string(), "not rows".to_string())].into(),
        ..Facts::default()
    };
    assert!(turn(&observed(false), Ok(&unreadable)).effects.is_empty());
    assert!(turn(&observed(false), Err("store down")).effects.is_empty());
    assert!(turn(&observed(false), Ok(&Facts::default())).effects.is_empty());
}

#[test_id(trbqj7p)]
#[test]
fn a_row_tried_again_moves_the_drain_key() {
    let key = |attempts| {
        let d = turn(&observed(false), Ok(&pending(&[("a", attempts)])));
        requests(&d)[0].1.to_string()
    };
    assert_ne!(key(0), key(1));
    assert_eq!(revision("[]"), Some(String::new()));
    assert_eq!(revision("{}"), None);
}

#[test_id(tl1a9lx)]
#[test]
fn a_drain_that_succeeded_wakes_nothing_and_one_that_did_not_is_retried_a_minute_on() {
    let d = turn(&drain_answered(Outcome::Succeeded("done".into())), Ok(&Facts::default()));
    assert!(d.effects.is_empty());
    assert_eq!(d.next_wake_ms, None);
    for outcome in [
        Outcome::Failed("github down".into()),
        Outcome::TimedOut { lost_at_restart: false },
    ] {
        let d = turn(&drain_answered(outcome), Ok(&Facts::default()));
        assert_eq!((d.effects.len(), d.next_wake_ms), (0, decider::retry_at_ms(1, NOW)));
    }
}

#[test_id(t89o2cf)]
#[test]
fn an_observe_that_failed_is_retried_and_one_that_answered_nothing_readable_asks_for_nothing() {
    let failed = Event::Answered {
        asked: Asked {
            name: OBSERVE.into(),
            input: String::new(),
        },
        outcome: Outcome::Failed("x".into()),
    };
    let garbled = Event::Answered {
        asked: Asked {
            name: OBSERVE.into(),
            input: String::new(),
        },
        outcome: Outcome::Succeeded("not json".into()),
    };
    assert_eq!(requests(&turn(&observed(false), Ok(&pending(&[("a", 0)])))).len(), 1);
    let d = turn(&failed, Ok(&pending(&[("a", 0)])));
    assert_eq!((d.effects.is_empty(), d.next_wake_ms), (true, decider::retry_at_ms(1, NOW)));
    let d = turn(&garbled, Ok(&pending(&[("a", 0)])));
    assert_eq!((d.effects.is_empty(), d.next_wake_ms), (true, None));
}

#[test_id(tml8wvm)]
#[test]
fn the_cadence_is_a_positive_number_of_seconds_and_every_pinned_key_must_be_declared() {
    let with = |cadence: &str| {
        Decide::configure(&Values::of(
            KEYS.iter().map(|k| (*k, if *k == CADENCE_KEY { cadence } else { "x" })),
        ))
    };
    assert_eq!(with("4242").unwrap().cadence_ms, 4_242_000);
    assert!(with("0").is_err());
    assert!(Decide::configure(&Values::of([(CADENCE_KEY, "30")])).is_err());
    assert_eq!(Decide::min_gap_ms(&config()), CADENCE_MS);
}
