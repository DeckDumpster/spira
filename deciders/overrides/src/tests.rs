use super::*;

const NOW: u64 = 5_000_000;
const INTERVAL_MS: u64 = 61_000;

fn turn(carried: &Carry, event: &Event, delivered: &[String]) -> Decision<Carry> {
    Decide.decide(&Input {
        event,
        now_ms: NOW,
        facts: Err("no facts"),
        delivered,
        carried,
        config: &Config {
            interval_ms: INTERVAL_MS,
        },
    })
}

fn applied(outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: APPLY.into(),
            input: String::new(),
        },
        outcome,
    }
}

fn landing_ended() -> String {
    format!(
        "topic:{}",
        serde_json::json!({"topic": format!("unit/{LANDING_RUN_UNIT}/ran"), "payload": "x"})
    )
}

fn published(d: &Decision<Carry>) -> Vec<Change> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Publish(c) => Some(c.clone()),
            _ => None,
        })
        .collect()
}

fn held(why: &str) -> Carry {
    let mut carry = Carry::default();
    let after = turn(&carry, &applied(Outcome::Failed(why.into())), &[]);
    carry.watch = after.carry.watch;
    carry
}

#[test_id(tptie6r)]
#[test]
fn a_wake_probes_one_pass_and_asks_again_after_the_interval() {
    let d = turn(&Carry::default(), &Event::Woke, &[]);
    let [Effect::Probe(r), Effect::CarryUnjournaled] = &d.effects[..] else {
        panic!("{:?}", d.effects);
    };
    assert_eq!((r.name.as_str(), r.deadline_ms), (APPLY, 120_000));
    assert_eq!(r.key, format!("overrides:apply:{NOW}"));
    assert_eq!(d.next_wake_ms, Some(NOW + INTERVAL_MS));
}

#[test_id(toszu79)]
#[test]
fn the_wake_the_land_leg_ends_in_journals_its_pass_under_a_key_of_its_own() {
    let d = turn(&Carry::default(), &Event::Woke, &[landing_ended()]);
    let [Effect::Request(r)] = &d.effects[..] else {
        panic!("{:?}", d.effects);
    };
    assert_eq!((r.name.as_str(), r.key.as_str()), (APPLY, "overrides:land:5000000"));
}

#[test_id(t4lv7jo)]
#[test]
fn only_the_landing_units_end_is_a_land_leg_ending() {
    let other = format!(
        "topic:{}",
        serde_json::json!({"topic": "unit/other/ran", "payload": ""})
    );
    assert!(land_leg_ended(&[other.clone(), landing_ended()]));
    assert!(!land_leg_ended(&[other, "junk".into(), "topic:{".into()]));
    assert!(!land_leg_ended(&[]));
}

#[test_id(t3a1hm1)]
#[test]
fn a_pass_that_succeeds_with_nothing_held_publishes_nothing_and_carries_nothing() {
    let d = turn(&Carry::default(), &applied(Outcome::Succeeded(String::new())), &[]);
    assert!(d.effects.is_empty());
    assert_eq!(d.carry, Carry::default());
}

#[test_id(tv8mejd)]
#[test]
fn a_failed_pass_holds_a_condition_naming_why() {
    let d = turn(
        &Carry::default(),
        &applied(Outcome::Failed("override x dirty\n".into())),
        &[],
    );
    let [change] = &published(&d)[..] else {
        panic!("{:?}", d.effects);
    };
    assert_eq!(change.prefix, "watch/overrides");
    let text = &change.set["all"].text;
    assert_eq!(text, "overrides: apply pass failed: override x dirty");
    assert_eq!(d.carry.watch.held.len(), 1);
}

#[test_id(t6l6k80)]
#[test]
fn a_timed_out_pass_holds_a_timed_out_condition() {
    let d = turn(
        &Carry::default(),
        &applied(Outcome::TimedOut {
            lost_at_restart: false,
        }),
        &[],
    );
    assert!(published(&d)[0].set["all"].text.contains("timed out"));
}

#[test_id(t4hjl3s)]
#[test]
fn a_pass_that_succeeds_after_failing_clears_the_condition() {
    let d = turn(
        &held("bad"),
        &applied(Outcome::Succeeded(String::new())),
        &[],
    );
    let [change] = &published(&d)[..] else {
        panic!("{:?}", d.effects);
    };
    assert!(change.set.is_empty());
    assert_eq!(change.clear, ["all"]);
    assert!(d.carry.watch.held.is_empty());
}

#[test_id(ts6udcb)]
#[test]
fn a_pass_a_stopped_process_lost_or_a_shadowed_one_changes_nothing_either_way() {
    for outcome in [
        Outcome::TimedOut {
            lost_at_restart: true,
        },
        Outcome::Shadowed,
    ] {
        let before = held("bad");
        let d = turn(&before, &applied(outcome), &[]);
        assert!(d.effects.is_empty());
        assert_eq!(d.carry, before);
        let nothing = turn(&Carry::default(), &applied(Outcome::Shadowed), &[]);
        assert!(nothing.effects.is_empty());
    }
}

#[test_id(tyvxjpj)]
#[test]
fn a_wake_says_again_what_is_held_and_a_wake_with_nothing_held_says_nothing() {
    let d = turn(&held("bad"), &Event::Woke, &[]);
    let [_, _, Effect::Request(again)] = &d.effects[..] else {
        panic!("{:?}", d.effects);
    };
    assert_eq!(again.name, PUBLISH);
    assert_eq!(again.key, held_key(NAME, NOW));
    assert!(again.input.contains("apply pass failed: bad"));
    assert_eq!(turn(&Carry::default(), &Event::Woke, &[]).effects.len(), 2);
}

#[test_id(tbnzz2y)]
#[test]
fn a_publish_lost_at_restart_is_said_again_only_while_it_is_still_held() {
    let before = held("bad");
    let lost = published(&turn(
        &Carry::default(),
        &applied(Outcome::Failed("bad".into())),
        &[],
    ))
    .remove(0);
    let event = Event::Answered {
        asked: Asked {
            name: PUBLISH.into(),
            input: serde_json::to_string(&lost).unwrap(),
        },
        outcome: Outcome::TimedOut {
            lost_at_restart: true,
        },
    };
    assert_eq!(published(&turn(&before, &event, &[])).len(), 1);
    assert!(turn(&Carry::default(), &event, &[]).effects.is_empty());
}

#[test_id(tuf1yn3)]
#[test]
fn a_wake_inside_the_deadline_of_the_pass_it_asked_for_probes_again_only_after_it_and_a_land_leg_always_asks() {
    let first = turn(&Carry::default(), &Event::Woke, &[]);
    assert_eq!(first.carry.probing_until, NOW + 120_000);
    let inside = turn(&first.carry, &Event::Woke, &[]);
    assert!(inside.effects.is_empty(), "{:?}", inside.effects);
    assert_eq!(inside.next_wake_ms, Some(NOW + INTERVAL_MS));
    let landed = turn(&first.carry, &Event::Woke, &[landing_ended()]);
    assert!(matches!(&landed.effects[..], [Effect::Request(_)]), "{:?}", landed.effects);
    let past = Carry {
        probing_until: NOW,
        ..Carry::default()
    };
    assert!(matches!(&turn(&past, &Event::Woke, &[]).effects[0], Effect::Probe(_)));
    let answered = turn(&first.carry, &applied(Outcome::Succeeded(String::new())), &[]);
    assert_eq!(answered.carry.probing_until, 0);
    assert_eq!(answered.effects, [Effect::CarryUnjournaled]);
}

#[test_id(t7k19cl)]
#[test]
fn the_wait_on_a_pass_is_never_journaled_with_the_state() {
    let held = Carry {
        probing_until: 9,
        ..Carry::default()
    };
    let rows = |c: &Carry| task_kernel::decide::split::<Decide>(&serde_json::to_string(c).unwrap());
    assert_eq!(rows(&held), rows(&Carry::default()));
}
