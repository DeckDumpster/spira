use super::*;
use decider::Facts;

const MAP: &str = "map-pinned";
const BATCH: &str = "17";

fn config() -> Config {
    let values = Values::of(KEYS.iter().map(|k| (*k, if *k == MAP_KEY { MAP } else { BATCH })));
    Decide::configure(&values).expect("the keys are declared")
}

fn waiting(state: &str, retry_at: Option<i64>, claim_until: Option<i64>) -> Waiting {
    Waiting {
        state: state.into(),
        retry_at,
        claim_until,
        ..Waiting::default()
    }
}

fn snapshot(rows: Vec<Waiting>) -> String {
    serde_json::to_string(&Snapshot { rows }).unwrap()
}

fn turn(event: Event, now_ms: u64) -> Decision<()> {
    let facts = Facts::default();
    Decide.decide(&Input {
        event: &event,
        now_ms,
        facts: Ok(&facts),
        delivered: &[],
        carried: &(),
        config: &config(),
    })
}

fn answered(name: &str, outcome: Outcome) -> Event {
    Event::Answered {
        asked: decider::Asked {
            name: name.into(),
            input: String::new(),
        },
        outcome,
    }
}

fn looked(rows: Vec<Waiting>, now_ms: u64) -> Decision<()> {
    turn(
        answered(OBSERVE, Outcome::Succeeded(snapshot(rows))),
        now_ms,
    )
}

fn requested(d: &Decision<()>) -> Vec<(&str, &str, u64)> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) => Some((r.name.as_str(), r.key.as_str(), r.deadline_ms)),
            _ => None,
        })
        .collect()
}

#[test_id(tnghcdg)]
#[test]
fn a_wake_probes_the_rows_with_the_pinned_config_and_asks_for_no_wake() {
    let d = turn(Event::Woke, 7);
    let [Effect::Probe(p)] = &d.effects[..] else {
        panic!("expected one probe: {:?}", d.effects)
    };
    assert_eq!((p.name.as_str(), p.deadline_ms), (OBSERVE, OBSERVE_DEADLINE_MS));
    let pinned: BTreeMap<String, String> = serde_json::from_str(&p.input).unwrap();
    assert_eq!(pinned, config().pinned);
    assert_eq!(pinned[MAP_KEY], MAP);
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tmjvr75)]
#[test]
fn a_pending_row_is_filed_by_one_run_under_a_constant_key_and_nothing_waits() {
    let d = looked(vec![waiting("pending", None, None)], 5_000);
    assert_eq!(requested(&d), [(RUN, NAME, RUN_DEADLINE_MS)]);
    assert_eq!(d.next_wake_ms, None);
    let Effect::Request(r) = &d.effects[0] else { unreachable!() };
    assert_eq!(
        serde_json::from_str::<BTreeMap<String, String>>(&r.input).unwrap(),
        config().pinned
    );
}

#[test_id(tfqn8f9)]
#[test]
fn an_unread_row_is_filed_once_its_retry_time_has_come_and_woken_for_before() {
    let rows = || vec![waiting("unread", Some(100), None)];
    let before = looked(rows(), 99_000);
    assert!(before.effects.is_empty());
    assert_eq!(before.next_wake_ms, Some(100_000));
    assert_eq!(requested(&looked(rows(), 100_000)).len(), 1);
}

#[test_id(tlf86th)]
#[test]
fn a_row_under_a_live_claim_waits_for_the_claim_to_lapse() {
    let rows = || vec![waiting("filing", None, Some(50))];
    let live = looked(rows(), 49_999);
    assert!(live.effects.is_empty());
    assert_eq!(live.next_wake_ms, Some(50_000));
    assert_eq!(requested(&looked(rows(), 50_000)).len(), 1);
}

#[test_id(t6kw8dp)]
#[test]
fn the_earliest_of_several_causes_is_when_the_next_look_is_due() {
    let d = looked(
        vec![
            waiting("unread", Some(300), None),
            waiting("filing", None, Some(200)),
            waiting("unread", Some(400), None),
        ],
        0,
    );
    assert_eq!(d.next_wake_ms, Some(200_000));
    assert!(d.effects.is_empty());
}

#[test_id(tw9ikdh)]
#[test]
fn a_refused_row_waits_on_no_clock_and_is_filed_only_when_its_lanes_changed() {
    let refused = |now: &str| Waiting {
        state: "refused".into(),
        lanes: Some("a".into()),
        lanes_now: Some(now.into()),
        ..Waiting::default()
    };
    let same = looked(vec![refused("a")], 0);
    assert_eq!((same.effects.len(), same.next_wake_ms), (0, None));
    assert_eq!(requested(&looked(vec![refused("b")], 0)).len(), 1);
    assert_eq!(looked(vec![], 0).next_wake_ms, None);
}

#[test_id(t5w5xq7)]
#[test]
fn a_pass_that_claimed_rows_is_looked_at_again_in_a_second_and_one_that_only_failed_in_a_minute() {
    let pass = |claimed, failed| {
        turn(
            answered(
                RUN,
                Outcome::Succeeded(
                    serde_json::to_string(&Passed {
                        line: "l".into(),
                        claimed,
                        failed,
                    })
                    .unwrap(),
                ),
            ),
            10,
        )
    };
    assert_eq!(pass(2, 0).next_wake_ms, Some(10 + CADENCE_MS));
    assert_eq!(pass(1, 3).next_wake_ms, Some(10 + CADENCE_MS));
    assert_eq!(pass(0, 1).next_wake_ms, Some(10 + AFTER_FAILURE_MS));
    assert_eq!(pass(0, 0).next_wake_ms, None);
}

#[test_id(tzym7zn)]
#[test]
fn a_failed_look_or_pass_is_tried_again_a_minute_later() {
    for effect in [OBSERVE, RUN] {
        let d = turn(answered(effect, Outcome::Failed("no".into())), 1_000);
        assert_eq!(d.next_wake_ms, Some(1_000 + AFTER_FAILURE_MS), "{effect}");
        assert!(d.effects.is_empty());
    }
}

#[test_id(t95jyij)]
#[test]
fn an_unreadable_answer_an_unknown_request_and_a_heard_event_ask_for_nothing() {
    for event in [
        answered(OBSERVE, Outcome::Succeeded("not json".into())),
        answered(RUN, Outcome::Succeeded("not json".into())),
        answered("other.effect", Outcome::Succeeded("{}".into())),
        Event::Heard {
            tag: "x".into(),
            body: String::new(),
        },
    ] {
        let d = turn(event, 1);
        assert_eq!((d.effects.len(), d.next_wake_ms), (0, None));
    }
    assert_eq!(requested(&looked(vec![waiting("pending", None, None)], 1)).len(), 1);
}

#[test_id(t2msbgp)]
#[test]
fn a_row_in_a_state_the_decider_does_not_know_is_not_filed() {
    let d = looked(vec![waiting("mystery", None, None)], 1_000);
    assert_eq!((d.effects.len(), d.next_wake_ms), (0, None));
    let beside = looked(vec![waiting("mystery", None, None), waiting("pending", None, None)], 1_000);
    assert_eq!(requested(&beside).len(), 1);
}
