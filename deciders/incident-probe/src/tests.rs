use super::*;
use decider::{Asked, Facts};

fn config() -> Config {
    Config::new("nowhere/run", MAILBOX).expect("the probe's own mailbox")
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

fn answered(name: &str, input: &str, outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: name.into(),
            input: input.into(),
        },
        outcome,
    }
}

fn looked(tick: &str, snapshot: &Snapshot) -> Decision<()> {
    let body = serde_json::to_string(snapshot).unwrap();
    turn(answered(OBSERVE, tick, Outcome::Succeeded(body)), 9)
}

fn requests(d: &Decision<()>) -> Vec<&Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) => Some(r),
            _ => None,
        })
        .collect()
}

#[test_id(tkzx9n5)]
#[test]
fn a_wake_probes_the_last_attempt_under_the_tick_and_asks_to_be_woken_an_hour_on() {
    let d = turn(Event::Woke, 7_000);
    let [Effect::Probe(p)] = &d.effects[..] else {
        panic!("expected one probe: {:?}", d.effects)
    };
    assert_eq!((p.name.as_str(), p.input.as_str()), (OBSERVE, "7000"));
    assert_eq!(p.deadline_ms, OBSERVE_DEADLINE_MS);
    assert_eq!(d.next_wake_ms, Some(7_000 + CADENCE_MS));
}

#[test_id(tq6m1ey)]
#[test]
fn an_answered_look_decides_one_send_of_the_probe_note_keyed_by_the_tick() {
    let d = looked("7000", &Snapshot::default());
    let [r] = &requests(&d)[..] else {
        panic!("expected one send: {:?}", d.effects)
    };
    assert_eq!((r.name.as_str(), r.key.as_str()), (SEND, "incident_probe/7000"));
    assert_eq!(r.deadline_ms, SEND_DEADLINE_MS);
    let s: Send = serde_json::from_str(&r.input).unwrap();
    assert_eq!(s.key, r.key);
    assert_eq!(
        (s.mailbox.as_str(), s.subject.as_str(), s.body.as_str()),
        (MAILBOX, SUBJECT, BODY)
    );
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tw3p8vd)]
#[test]
fn the_send_does_not_depend_on_what_the_last_attempt_was() {
    let attempt = |outcome| Snapshot {
        last_probe: Some(Probe { at: 5, outcome }),
    };
    let base = looked("t", &Snapshot::default());
    let failed = looked("t", &attempt(Attempt::Failed { reason: "bd down".into() }));
    let delivered = looked("t", &attempt(Attempt::Delivered { id: "m1".into() }));
    assert_eq!(failed, base);
    assert_eq!(delivered, base);
}

#[test_id(tb5n2cr)]
#[test]
fn a_failed_send_is_not_retried_before_the_next_hour() {
    for outcome in [
        Outcome::Failed("probe FAILED: bd down".into()),
        Outcome::TimedOut { lost_at_restart: false },
        Outcome::Succeeded("probe delivered as m1".into()),
    ] {
        let d = turn(answered(SEND, "{}", outcome), 8_000);
        assert!(d.effects.is_empty(), "{:?}", d.effects);
        assert_eq!(d.next_wake_ms, None);
    }
}

#[test_id(tj8d4ha)]
#[test]
fn a_look_that_failed_timed_out_or_is_not_a_snapshot_sends_nothing_that_hour() {
    for outcome in [
        Outcome::Failed("no record".into()),
        Outcome::TimedOut { lost_at_restart: true },
        Outcome::Succeeded("not json".into()),
    ] {
        let d = turn(answered(OBSERVE, "7000", outcome), 8_000);
        assert!(d.effects.is_empty(), "{:?}", d.effects);
        assert_eq!(d.next_wake_ms, None);
    }
}

#[test_id(tp1y7sg)]
#[test]
fn a_mailbox_other_than_the_probes_own_is_refused_and_the_reason_names_both() {
    let why = Config::new("nowhere/run", "inbox").unwrap_err();
    assert!(why.contains("inbox") && why.contains(MAILBOX), "{why}");
    assert!(Config::new("nowhere/run", MAILBOX).is_ok());
}

#[test_id(tu4e0zk)]
#[test]
fn a_run_directory_the_settings_lack_refuses_the_decider_naming_the_key() {
    let why = Decide::configure(&Values::of([])).unwrap_err();
    assert!(why.contains("SPIRA_RUN"), "{why}");
    let ok = Decide::configure(&Values::of([("SPIRA_RUN", "r")])).unwrap();
    assert_eq!((ok.run.as_str(), ok.mailbox.as_str()), ("r", MAILBOX));
}

#[test_id(tx9a3rf)]
#[test]
fn the_same_tick_asked_twice_keys_the_same_send_and_the_next_hour_another() {
    let key = |tick: &str| requests(&looked(tick, &Snapshot::default()))[0].key.clone();
    assert_eq!(key("7000"), key("7000"));
    assert_ne!(key("7000"), key(&(7_000 + CADENCE_MS).to_string()));
}
