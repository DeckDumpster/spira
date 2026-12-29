use super::*;
use decider::{Asked, Facts};

fn turn(event: Event, carry: &Carry, now_ms: u64) -> Decision<Carry> {
    let facts = Facts::default();
    Decide.decide(&Input {
        event: &event,
        now_ms,
        facts: Ok(&facts),
        delivered: &[],
        carried: carry,
        config: &(),
    })
}

fn state(forwarding: bool, why: &str) -> Event {
    Event::Heard {
        tag: FUNNEL_STATE.into(),
        body: serde_json::to_string(&FunnelState {
            forwarding,
            unknown: false,
            why: why.into(),
            dormant: String::new(),
        })
        .unwrap(),
    }
}

fn changes(d: &Decision<Carry>) -> Vec<&Change> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Publish(c) => Some(c),
            _ => None,
        })
        .collect()
}

fn causes(d: &Decision<Carry>) -> Vec<&Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) if r.name == FUNNEL_RETURNED => Some(r),
            _ => None,
        })
        .collect()
}

#[test_id(tfnpmdd)]
#[test]
fn funnel_not_forwarding_is_held_with_the_sources_reason() {
    let d = turn(state(false, "no route"), &Carry::default(), 5_000);
    let held = changes(&d);
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].prefix, "watch/forge-hook");
    assert_eq!(held[0].set.keys().collect::<Vec<_>>(), [SUBJECT]);
    assert!(held[0].set[SUBJECT].text.contains("no route"));
    assert!(causes(&d).is_empty());
    assert_eq!(d.carry.forwarding, Some(false));
    assert_eq!(d.carry.rev, 1);
}

#[test_id(tnb05l8)]
#[test]
fn forwarding_from_the_start_says_nothing_and_carries_only_that_it_forwards() {
    let d = turn(state(true, ""), &Carry::default(), 5_000);
    assert!(d.effects.is_empty());
    assert_eq!(d.carry.forwarding, Some(true));
}

#[test_id(th4jjtt)]
#[test]
fn forwarding_again_clears_the_condition_and_gives_one_keyed_cause_for_the_return() {
    let down = turn(state(false, "down"), &Carry::default(), 1_000);
    let up = turn(state(true, ""), &down.carry, 2_000);
    assert_eq!(changes(&up)[0].clear, [SUBJECT]);
    let cause = causes(&up);
    assert_eq!(cause.len(), 1);
    assert_eq!(cause[0].key, "forge-hook:returned:1");
    let again = turn(state(true, ""), &up.carry, 3_000);
    assert!(again.effects.is_empty());
}

#[test_id(tyyjbqr)]
#[test]
fn each_return_is_keyed_apart() {
    let mut carry = Carry::default();
    let mut keys = vec![];
    for at in [1_000, 3_000] {
        carry = turn(state(false, "down"), &carry, at).carry;
        let up = turn(state(true, ""), &carry, at + 1_000);
        keys.extend(causes(&up).iter().map(|r| r.key.clone()));
        carry = up.carry;
    }
    assert_eq!(keys, ["forge-hook:returned:1", "forge-hook:returned:2"]);
}

#[test_id(teok3hp)]
#[test]
fn a_return_is_counted_only_after_a_not_forwarding_state() {
    let after_down = Carry {
        forwarding: Some(false),
        ..Carry::default()
    };
    let up = turn(state(true, ""), &after_down, 5_000);
    assert_eq!((up.carry.returns, causes(&up).len()), (1, 1));
    let first = turn(state(true, ""), &Carry::default(), 5_000);
    assert_eq!((first.carry.returns, causes(&first).len()), (0, 0));
}

#[test_id(tnliytb)]
#[test]
fn a_state_body_that_does_not_parse_is_ignored() {
    let heard = Event::Heard {
        tag: FUNNEL_STATE.into(),
        body: "nope".into(),
    };
    let d = turn(heard, &Carry::default(), 5_000);
    assert_eq!((d.effects.len(), d.carry), (0, Carry::default()));
    let parsed = turn(state(false, "down"), &Carry::default(), 5_000);
    assert_eq!(changes(&parsed).len(), 1);
}

#[test_id(t16lmhe)]
#[test]
fn a_wake_says_again_what_is_held_and_with_nothing_held_asks_for_nothing() {
    let down = turn(state(false, "down"), &Carry::default(), 1_000);
    let wake = turn(Event::Woke, &down.carry, 9_000);
    assert_eq!(wake.effects.len(), 1);
    match &wake.effects[0] {
        Effect::Request(r) => {
            assert_eq!(r.name, PUBLISH);
            assert!(r.input.contains("funnel"), "{}", r.input);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(wake.carry, down.carry);
    assert!(turn(Event::Woke, &Carry::default(), 9_000).effects.is_empty());
}

#[test_id(ts9p5wj)]
#[test]
fn a_publish_lost_with_a_stopping_process_is_said_again_while_still_held() {
    let down = turn(state(false, "down"), &Carry::default(), 1_000);
    let lost = changes(&down)[0].clone();
    let timed_out = |lost: &Change| Event::Answered {
        asked: Asked {
            name: PUBLISH.into(),
            input: serde_json::to_string(lost).unwrap(),
        },
        outcome: Outcome::TimedOut {
            lost_at_restart: true,
        },
    };
    let again = turn(timed_out(&lost), &down.carry, 9_000);
    assert_eq!(changes(&again).len(), 1);
    let up = turn(state(true, ""), &down.carry, 2_000);
    let moved = turn(timed_out(&lost), &up.carry, 9_000);
    assert!(changes(&moved).is_empty());
}

fn could_not_tell() -> Event {
    Event::Heard {
        tag: FUNNEL_STATE.into(),
        body: serde_json::to_string(&FunnelState {
            forwarding: false,
            unknown: true,
            why: "not read".into(),
            dormant: String::new(),
        })
        .unwrap(),
    }
}

#[test_id(tl6c2ru)]
#[test]
fn could_not_tell_leaves_the_held_condition_and_the_return_cause_to_the_next_observation() {
    let down = turn(state(false, "down"), &Carry::default(), 1_000);
    let unsure = turn(could_not_tell(), &down.carry, 2_000);
    assert!(unsure.effects.is_empty());
    assert_eq!(unsure.carry, down.carry);
    let up = turn(state(true, ""), &unsure.carry, 3_000);
    assert_eq!(changes(&up)[0].clear, [SUBJECT]);
    let cause = causes(&up);
    assert_eq!(cause.len(), 1);
    assert_eq!(cause[0].key, "forge-hook:returned:1");
}

#[test_id(tz1p8kd)]
#[test]
fn forwarding_then_could_not_tell_then_forwarding_says_nothing() {
    let up = turn(state(true, ""), &Carry::default(), 1_000);
    let unsure = turn(could_not_tell(), &up.carry, 2_000);
    let again = turn(state(true, ""), &unsure.carry, 3_000);
    assert!(unsure.effects.is_empty() && again.effects.is_empty());
}

#[test_id(tg3w9nf)]
#[test]
fn not_forwarding_then_could_not_tell_then_not_forwarding_does_not_publish_again() {
    let down = turn(state(false, "down"), &Carry::default(), 1_000);
    let unsure = turn(could_not_tell(), &down.carry, 2_000);
    let down_again = turn(state(false, "down"), &unsure.carry, 3_000);
    assert!(changes(&down_again).is_empty() && causes(&down_again).is_empty());
}
