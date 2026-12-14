use super::*;
use decider::{Asked, Facts};

const GAP: u64 = 60_000;

fn row() -> Config {
    Config {
        look_gap_ms: GAP,
        baseline_hours: 24.0,
    }
}

fn calm(now: u64) -> FlowSnapshot {
    FlowSnapshot {
        now,
        halted: false,
        export: Ok(()),
        backlog: Ok(0),
        next_change: None,
    }
}

fn turn(cfg: &Config, event: Event, now_ms: u64) -> Decision<()> {
    Decide.decide(&Input {
        event: &event,
        now_ms,
        facts: Ok(&Facts::default()),
        delivered: &[],
        carried: &(),
        config: cfg,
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

/// The turn that hears the look answered with `snap` at `at_ms`.
fn look(snap: &FlowSnapshot, at_ms: u64) -> Decision<()> {
    let body = serde_json::to_string(snap).unwrap();
    turn(
        &row(),
        answered(OBSERVE, Outcome::Succeeded(body)),
        at_ms,
    )
}

fn quiet(next_wake_ms: Option<u64>) -> Decision<()> {
    Decision {
        effects: vec![],
        carry: (),
        next_wake_ms,
    }
}

fn params_asked(d: &Decision<()>) -> Params {
    match &d.effects[..] {
        [Effect::Probe(r)] if r.name == OBSERVE && r.key == OBSERVE => {
            serde_json::from_str(&r.input).unwrap()
        }
        other => panic!("one look is asked: {other:?}"),
    }
}

#[test_id(terjbe1)]
#[test]
fn a_wake_asks_the_world_with_the_windows_and_the_instant_in_seconds() {
    let d = turn(&row(), Event::Woke, 90_500);
    assert_eq!(
        params_asked(&d),
        Params {
            now: 90,
            baseline_hours: 24.0
        }
    );
    assert_eq!(d.next_wake_ms, None, "the row keeps no period");
}

#[test_id(tkwnyqi)]
#[test]
fn a_look_that_failed_or_timed_out_is_asked_again_after_the_gap() {
    let lost = [
        Outcome::Failed("boom".into()),
        Outcome::TimedOut {
            lost_at_restart: false,
        },
        Outcome::TimedOut {
            lost_at_restart: true,
        },
    ];
    for outcome in lost {
        let d = turn(&row(), answered(OBSERVE, outcome.clone()), 5_000);
        assert_eq!(d, quiet(Some(5_000 + GAP)), "{outcome:?}");
    }
}

#[test_id(tpqbwsm)]
#[test]
fn a_halted_world_or_an_unreadable_snapshot_changes_nothing() {
    let halted = FlowSnapshot {
        next_change: Some(1_000),
        ..FlowSnapshot::halted(10)
    };
    assert_eq!(look(&halted, 10_000), quiet(None));
    let junk = answered(OBSERVE, Outcome::Succeeded("junk".into()));
    assert_eq!(turn(&row(), junk, 10_000), quiet(None));
}

#[test_id(twzoqcr)]
#[test]
fn an_answer_to_anything_but_the_look_decides_nothing() {
    let other = answered("something.else", Outcome::Failed("down".into()));
    assert_eq!(turn(&row(), other, 5_000), quiet(None));
}

#[test_id(t2agh5r)]
#[test]
fn the_next_age_change_is_a_wake_no_sooner_than_a_look_gap_after_the_answer() {
    let soon = FlowSnapshot {
        next_change: Some(1_001),
        ..calm(1_000)
    };
    assert_eq!(look(&soon, 1_000_000), quiet(Some(1_000_000 + GAP)));
    let later = FlowSnapshot {
        next_change: Some(2_000),
        ..calm(1_000)
    };
    assert_eq!(look(&later, 1_000_000), quiet(Some(2_000_000)));
    assert_eq!(look(&calm(1_000), 1_000_000), quiet(None));
}

#[test_id(te38jic)]
#[test]
fn the_config_is_read_from_the_declared_keys() {
    let values = Values::of([(LOOK_GAP_KEY, "45"), (BASELINE_KEY, "12")]);
    let cfg = Decide::configure(&values).unwrap();
    assert_eq!(
        cfg,
        Config {
            look_gap_ms: 45_000,
            baseline_hours: 12.0,
        }
    );
    let refused = Values::of([(LOOK_GAP_KEY, "45"), (BASELINE_KEY, "-1")]);
    assert!(Decide::configure(&refused).is_err());
    let woke = turn(&cfg, Event::Woke, 7_000);
    assert_eq!(
        params_asked(&woke),
        Params {
            now: 7,
            baseline_hours: 12.0
        }
    );
}
