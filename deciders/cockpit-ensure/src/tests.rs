use decider::{Asked, Decider, Effect, Event, Facts, Input, Outcome};

use super::*;

fn obs(socket: &str) -> Observation {
    Observation {
        socket: Some(socket.into()),
        ..Observation::default()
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
        config: &(),
    })
}

fn observed(o: &Observation) -> Event {
    Event::Answered {
        asked: Asked {
            name: OBSERVE.into(),
            input: String::new(),
        },
        outcome: Outcome::Succeeded(serde_json::to_string(o).unwrap()),
    }
}

fn held(o: Observation) -> Carry {
    Carry {
        held: Some(o),
        started_ms: 1,
        first_look_ms: None,
    }
}

fn starts(d: &decider::Decision<Carry>) -> Vec<&Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) if r.name == UNIT_START_INSTALLED => Some(r),
            _ => None,
        })
        .collect()
}

#[test_id(twe70jj)]
#[test]
fn a_cockpit_never_seen_before_is_started_under_a_key_naming_the_time() {
    let d = turn(&Carry::default(), &observed(&obs("s1")), 5_000);
    assert_eq!(d.carry.held, Some(obs("s1")));
    assert_eq!(d.carry.started_ms, 5_000);
    let s = starts(&d);
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].key, "cockpit.ensure:5000");
    assert_eq!(s[0].deadline_ms, START_DEADLINE_MS);
    assert!(s[0].input.contains(UNIT));
}

#[test_id(t4m4aam)]
#[test]
fn an_observation_equal_to_the_one_held_starts_nothing_and_changes_nothing() {
    let carry = held(obs("s1"));
    let d = turn(&carry, &observed(&obs("s1")), 9_000);
    assert_eq!(d.carry, carry);
    assert!(d.effects.is_empty());
}

#[test_id(teig6pc)]
#[test]
fn any_difference_in_the_observation_starts_the_unit_again_and_not_again_until_another_moves() {
    let carry = held(obs("s1"));
    let mut moved = obs("s1");
    moved.conf.mouse = true;
    let d = turn(&carry, &observed(&moved), 9_000);
    assert_eq!(starts(&d).len(), 1);
    assert_eq!(d.carry.held, Some(moved.clone()));
    assert_eq!(d.carry.started_ms, 9_000);
    assert!(turn(&d.carry, &observed(&moved), 10_000).effects.is_empty());
    assert_eq!(
        starts(&turn(&d.carry, &observed(&obs("s2")), 10_000)).len(),
        1
    );
}

#[test_id(td2my5h)]
#[test]
fn the_first_wake_of_a_task_that_never_looked_waits_out_the_boot_delay_and_asks_nothing() {
    let d = turn(&Carry::default(), &Event::Woke, 1_000);
    assert!(d.effects.is_empty());
    assert_eq!(d.next_wake_ms, Some(1_000 + BOOT_DELAY_MS));
    assert_eq!(d.carry.first_look_ms, Some(1_000 + BOOT_DELAY_MS));
}

#[test_id(tfvdt54)]
#[test]
fn a_wake_after_the_first_asks_one_observe_and_arms_no_wake_of_its_own() {
    let waiting = turn(&Carry::default(), &Event::Woke, 1_000).carry;
    let d = turn(&waiting, &Event::Woke, 1_000 + BOOT_DELAY_MS);
    assert_eq!(d.next_wake_ms, None);
    assert_eq!(d.effects.len(), 1);
    match &d.effects[0] {
        Effect::Probe(r) => {
            assert_eq!(r.name, OBSERVE);
            assert_eq!(r.deadline_ms, OBSERVE_DEADLINE_MS);
        }
        other => panic!("{other:?}"),
    }
    let again = turn(&held(obs("s1")), &Event::Woke, 5);
    assert_eq!(again.effects.len(), 1, "a task that has looked asks at once");
}

#[test_id(tx9v5fv)]
#[test]
fn an_observe_that_failed_or_answered_garbage_starts_nothing() {
    let asked = Asked {
        name: OBSERVE.into(),
        input: String::new(),
    };
    for outcome in [
        Outcome::Failed("no layout conf".into()),
        Outcome::TimedOut {
            lost_at_restart: false,
        },
        Outcome::Succeeded("garbage".into()),
    ] {
        let d = turn(
            &Carry::default(),
            &Event::Answered {
                asked: asked.clone(),
                outcome,
            },
            3,
        );
        assert!(d.effects.is_empty());
        assert_eq!(d.carry, Carry::default());
    }
}

#[test_id(tkp9ll0)]
#[test]
fn a_carry_a_task_wrote_before_the_first_look_field_existed_still_reads() {
    let old = r#"{"held":null,"started_ms":0}"#;
    let carry: Carry = serde_json::from_str(old).unwrap();
    assert_eq!(carry, Carry::default());
    assert_eq!(serde_json::to_string(&carry).unwrap(), old);
}
