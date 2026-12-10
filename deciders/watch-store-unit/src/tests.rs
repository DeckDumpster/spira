use decider::{Facts, Request};

use super::*;

fn unit(up: bool, state: &str) -> Snapshot {
    Snapshot::Unit {
        unit: "store.service".into(),
        up,
        state: state.into(),
    }
}

fn turn(event: Event, carried: &Stored, now_ms: u64) -> Decision<Stored> {
    let facts = Facts::default();
    Decide.decide(&Input {
        event: &event,
        now_ms,
        facts: Ok(&facts),
        delivered: &[],
        carried,
        config: &(),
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

fn observed(snap: &Snapshot, carried: &Stored, now_ms: u64) -> Decision<Stored> {
    let body = serde_json::to_string(snap).unwrap();
    turn(answered(OBSERVE, Outcome::Succeeded(body)), carried, now_ms)
}

fn mails(d: &Decision<Stored>) -> Vec<(Alert, String, u64)> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(Request {
                name,
                key,
                input,
                deadline_ms,
            }) if name == MAIL => Some((
                serde_json::from_str(input).unwrap(),
                key.clone(),
                *deadline_ms,
            )),
            _ => None,
        })
        .collect()
}

fn changes(d: &Decision<Stored>) -> Vec<&Change> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Publish(c) => Some(c),
            _ => None,
        })
        .collect()
}

#[test_id(tx4yhgh)]
#[test]
fn a_wake_asks_one_observe_carrying_what_is_published_and_arms_no_wake() {
    let held = observed(&unit(false, "failed"), &Stored::default(), 1_000).carry;
    let d = turn(Event::Woke, &held, 5_000);
    let [Effect::Probe(r)] = &d.effects[..] else {
        panic!("{:?}", d.effects);
    };
    assert_eq!(
        (r.name.as_str(), r.deadline_ms),
        (OBSERVE, OBSERVE_DEADLINE_MS)
    );
    assert_eq!(r.input, carried(ROW, &held.watch.published));
    assert!(r.input.contains("watch/store-unit"), "{}", r.input);
    assert_eq!(d.carry, held);
    assert_eq!(d.next_wake_ms, None);
    assert_eq!(Decide::UNIT_KEYS, [UNIT_KEY]);
    assert!(KEYS.contains(&UNIT_KEY));
    assert!(Decide.declares().is_empty());
}

#[test_id(t1fv6tu)]
#[test]
fn a_unit_going_down_is_mailed_once_urgently_and_held_and_coming_back_up_mails_a_note_and_withdraws_it(
) {
    let down = observed(&unit(false, "failed"), &Stored::default(), 7_000);
    let [(alert, key, deadline)] = &mails(&down)[..] else {
        panic!("{:?}", down.effects);
    };
    assert!(alert.urgent);
    assert_eq!(
        (
            alert.mailbox.as_str(),
            alert.from.as_str(),
            alert.kind.as_str()
        ),
        (MAILBOX, FROM, "note")
    );
    assert!(alert.subject.starts_with("bead store not running: "));
    assert!(alert.body.contains("systemctl --user start store.service"));
    assert_eq!(
        (key.as_str(), *deadline),
        ("watch.store_unit:mail:7000", SEND_DEADLINE_MS)
    );
    assert_eq!(down.carry.unit, Carry::Down);
    let [held] = &changes(&down)[..] else {
        panic!("{:?}", down.effects);
    };
    assert_eq!(held.prefix, "watch/store-unit");
    assert!(held.set["all"].text.contains("'failed'"));
    assert_eq!(down.next_wake_ms, None);

    let still = observed(&unit(false, "inactive"), &down.carry, 8_000);
    assert!(still.effects.is_empty(), "{:?}", still.effects);
    assert_eq!(still.carry, down.carry);

    let back = observed(&unit(true, "active"), &still.carry, 9_000);
    let [(note, ..)] = &mails(&back)[..] else {
        panic!("{:?}", back.effects);
    };
    assert!(!note.urgent);
    assert!(note.subject.starts_with("bead store running: "));
    assert!(note.subject.ends_with("the bead store is back"));
    let [cleared] = &changes(&back)[..] else {
        panic!("{:?}", back.effects);
    };
    assert_eq!(cleared.clear, ["all"]);
    assert_eq!(back.carry.unit, Carry::Ok);
    assert!(back.carry.watch.held.is_empty());
    assert_eq!(back.next_wake_ms, None);
}

#[test_id(trd3iqk)]
#[test]
fn a_unit_up_with_nothing_held_down_is_silent_and_settles_on_ok() {
    for before in [Carry::Unseen, Carry::Ok] {
        let carried = Stored {
            unit: before,
            ..Stored::default()
        };
        let d = observed(&unit(true, "active"), &carried, 1);
        assert!(d.effects.is_empty(), "{:?}", d.effects);
        assert_eq!(d.carry.unit, Carry::Ok);
    }
}

#[test_id(th8990b)]
#[test]
fn no_installed_store_sends_nothing_and_keeps_what_was_held() {
    let held = observed(&unit(false, "failed"), &Stored::default(), 1_000).carry;
    assert_eq!(held.watch.held.len(), 1);
    let d = observed(&Snapshot::NotInstalled, &held, 2_000);
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!(d.carry, held);
}

#[test_id(tvjxvws)]
#[test]
fn the_down_line_is_held_as_first_worded_while_the_unit_stays_down() {
    let held = observed(&unit(false, "failed"), &Stored::default(), 1_000).carry;
    let d = observed(&unit(false, "inactive"), &held, 2_000);
    assert_eq!(d.carry.watch.held, held.watch.held);
    assert!(held.watch.held[0].line.contains("'failed'"));
}

#[test_id(ts5w5fp)]
#[test]
fn an_observe_that_fails_times_out_or_is_unreadable_and_a_mail_answer_act_on_nothing() {
    let held = Stored::default();
    for event in [
        answered(OBSERVE, Outcome::Failed("no bus".into())),
        answered(
            OBSERVE,
            Outcome::TimedOut {
                lost_at_restart: false,
            },
        ),
        answered(OBSERVE, Outcome::Succeeded("not a snapshot".into())),
        answered(MAIL, Outcome::Failed("mail refused".into())),
        answered(MAIL, Outcome::Succeeded("sent".into())),
    ] {
        let d = turn(event.clone(), &held, 2_000);
        assert!(d.effects.is_empty(), "{event:?}: {:?}", d.effects);
        assert_eq!((d.carry, d.next_wake_ms), (held.clone(), None), "{event:?}");
    }
    let read = observed(&unit(false, "failed"), &held, 2_000);
    assert_eq!(mails(&read).len(), 1, "{:?}", read.effects);
}

#[test_id(t65qeih)]
#[test]
fn a_publish_lost_at_a_restart_is_said_again_less_what_has_moved_on() {
    let down = observed(&unit(false, "failed"), &Stored::default(), 1_000);
    let lost = changes(&down)[0].clone();
    let event = Event::Answered {
        asked: Asked {
            name: PUBLISH.into(),
            input: serde_json::to_string(&lost).unwrap(),
        },
        outcome: Outcome::TimedOut {
            lost_at_restart: true,
        },
    };
    let d = turn(event.clone(), &down.carry, 2_000);
    assert_eq!(d.effects, [Effect::Publish(lost)]);
    let moved_on = observed(&unit(true, "active"), &down.carry, 3_000).carry;
    assert!(turn(event, &moved_on, 4_000).effects.is_empty());
}

#[test_id(t3904hs)]
#[test]
fn a_state_written_as_the_bare_carry_reads_as_a_whole_with_nothing_held() {
    let old: Stored = serde_json::from_str("\"Down\"").unwrap();
    assert_eq!(old.unit, Carry::Down);
    assert_eq!(old.watch, Watching::default());
    let held = observed(&unit(false, "failed"), &Stored::default(), 1_000).carry;
    assert_eq!(held.unit, Carry::Down);
    let back: Stored = serde_json::from_str(&serde_json::to_string(&held).unwrap()).unwrap();
    assert_eq!(back, held);
}
