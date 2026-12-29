use decider::Facts;

use super::*;

const MAX_AGE_S: u64 = 1000;

fn config() -> Config {
    Config { max_age_s: MAX_AGE_S }
}

fn dbs(rows: &[(&str, Db)]) -> Snapshot {
    Snapshot::Dbs(rows.iter().map(|(n, d)| (n.to_string(), d.clone())).collect())
}

fn told(names: &[&str]) -> Carry {
    Carry::Late(names.iter().map(|n| n.to_string()).collect())
}

fn turn(event: Event, carried: Carry, now_ms: u64) -> Decision<Carry> {
    Decide.decide(&Input {
        event: &event,
        now_ms,
        facts: Ok(&Facts::default()),
        delivered: &[],
        carried: &carried,
        config: &config(),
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

fn observed(snap: &Snapshot, carried: Carry, now_ms: u64) -> Decision<Carry> {
    let body = serde_json::to_string(snap).unwrap();
    turn(answered(OBSERVE, Outcome::Succeeded(body)), carried, now_ms)
}

fn mails(d: &Decision<Carry>) -> Vec<(Alert, Request)> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) if r.name == MAIL => {
                Some((serde_json::from_str(&r.input).unwrap(), r.clone()))
            }
            _ => None,
        })
        .collect()
}

#[test_id(t2qsqvm)]
#[test]
fn fresh_stores_on_an_ok_carry_stay_silent() {
    let snap = dbs(&[("a", Db::Ok { age: 1 }), ("drill:a", Db::Ok { age: 1 })]);
    let d = observed(&snap, Carry::Ok, 7);
    assert_eq!((d.carry, d.effects), (Carry::Ok, vec![]));
}

#[test_id(tyjx40m)]
#[test]
fn a_store_going_stale_mails_red_once_to_the_operator_with_the_limit_and_the_measure() {
    let snap = dbs(&[("a", Db::Stale { age: 2000 }), ("b", Db::Ok { age: 5 })]);
    let d = observed(&snap, Carry::Ok, 42);
    assert_eq!(d.carry, told(&["a"]));
    let [(alert, request)] = &mails(&d)[..] else {
        panic!("one mail: {:?}", d.effects)
    };
    assert_eq!(request.key, format!("{NAME}:42"));
    assert_eq!(request.deadline_ms, 10_000);
    assert_eq!((alert.mailbox.as_str(), alert.from.as_str()), (MAILBOX, FROM));
    assert_eq!(alert.kind, "alert");
    assert!(
        alert.subject.starts_with("lc-backup: RED: a store has no good backup within 1000s"),
        "{}",
        alert.subject
    );
    assert!(alert.subject.contains("a: stale 2000;b: ok 5"), "{}", alert.subject);
}

#[test_id(t4uhjei)]
#[test]
fn a_store_already_mailed_about_is_not_mailed_again() {
    let snap = dbs(&[("a", Db::Never)]);
    for carried in [told(&["a"]), told(&["a", "b"]), Carry::Red] {
        let d = observed(&snap, carried, 7);
        assert_eq!((d.carry, d.effects), (told(&["a"]), vec![]));
    }
}

#[test_id(tma9dbf)]
#[test]
fn a_backup_that_stops_while_a_drill_is_already_late_is_mailed_as_a_backup() {
    let snap = dbs(&[("a", Db::Stale { age: 2000 }), ("drill:a", Db::Never)]);
    let d = observed(&snap, told(&["drill:a"]), 7);
    assert_eq!(d.carry, told(&["a", "drill:a"]));
    let [(alert, _)] = &mails(&d)[..] else {
        panic!("one mail: {:?}", d.effects)
    };
    assert!(alert.subject.contains("no good backup"), "{}", alert.subject);
}

#[test_id(tn47dbn)]
#[test]
fn every_store_fresh_again_on_a_red_carry_mails_clear_once() {
    let d = observed(&dbs(&[("a", Db::Ok { age: 3 })]), Carry::Red, 9);
    assert_eq!(d.carry, Carry::Ok);
    let [(alert, _)] = &mails(&d)[..] else {
        panic!("one mail")
    };
    assert!(
        alert.subject.starts_with("lc-backup: CLEAR: every store has a fresh backup again (a: ok 3)"),
        "{}",
        alert.subject
    );
}

#[test_id(tkm5wuf)]
#[test]
fn a_never_backed_up_store_and_a_late_drill_are_both_red_and_say_which() {
    for (snap, what) in [
        (dbs(&[("a", Db::Never)]), "no good backup"),
        (dbs(&[("a", Db::Ok { age: 1 }), ("drill:a", Db::Never)]), "restore drill has not passed"),
        (
            dbs(&[("drill:control", Db::Stale { age: DRILL_STALE_S + 1 })]),
            "restore drill has not passed",
        ),
    ] {
        let d = observed(&snap, Carry::Ok, 1);
        assert_ne!(d.carry, Carry::Ok);
        assert!(mails(&d)[0].0.subject.contains(what), "{snap:?}");
    }
}

#[test_id(t2qewy4)]
#[test]
fn an_unconfigured_destination_or_database_is_red_and_named_in_the_mail() {
    for (snap, named) in [(Snapshot::NoDestination, "no-destination"), (Snapshot::NoDatabase, "no-database")] {
        let d = observed(&snap, Carry::Ok, 1);
        assert_eq!(d.carry, told(&[named]));
        assert!(mails(&d)[0].0.subject.contains(named));
    }
}

#[test_id(tgr5sbu)]
#[test]
fn one_unreadable_stamp_collapses_the_measure_to_unreadable() {
    let snap = dbs(&[("a", Db::Ok { age: 1 }), ("b", Db::Unreadable)]);
    assert_eq!(measured(&snap), "unreadable");
    assert_eq!(observed(&snap, Carry::Ok, 1).carry, told(&["b"]));
}

#[test_id(t2waula)]
#[test]
fn a_fresh_stamp_is_due_a_second_after_it_turns_stale() {
    let snap = dbs(&[("a", Db::Ok { age: 400 })]);
    assert_eq!(due(&snap, 5_000, MAX_AGE_S), Some(5_000 + 600_000 + 1_000));
}

#[test_id(tcyvmbp)]
#[test]
fn the_earliest_of_the_backup_and_drill_expiries_is_due() {
    let snap = dbs(&[("drill:a", Db::Ok { age: 0 }), ("a", Db::Ok { age: 900 })]);
    assert_eq!(due(&snap, 0, MAX_AGE_S), Some(101_000));
    let drill_only = dbs(&[("drill:a", Db::Ok { age: DRILL_STALE_S - 10 })]);
    assert_eq!(due(&drill_only, 0, MAX_AGE_S), Some(11_000));
}

#[test_id(tdqwjba)]
#[test]
fn nothing_is_due_when_no_store_is_fresh() {
    let snap = dbs(&[("a", Db::Stale { age: 5000 }), ("b", Db::Never), ("c", Db::Unreadable)]);
    assert_eq!(due(&snap, 0, MAX_AGE_S), None);
    assert_eq!(due(&Snapshot::NoDestination, 0, MAX_AGE_S), None);
    assert_eq!(due(&Snapshot::NoDatabase, 0, MAX_AGE_S), None);
}

#[test_id(tgosqsv)]
#[test]
fn a_wake_probes_the_stamps_and_arms_the_next_wake_a_cadence_later() {
    let d = turn(Event::Woke, Carry::Ok, 5_000);
    let [Effect::Probe(probe)] = &d.effects[..] else {
        panic!("one probe: {:?}", d.effects)
    };
    assert_eq!((probe.name.as_str(), probe.input.as_str(), probe.deadline_ms), (OBSERVE, "", 5_000));
    assert_eq!(d.next_wake_ms, None);
    assert_eq!(d.carry, Carry::Ok);
}

#[test_id(tp7rerc)]
#[test]
fn an_answer_wakes_at_the_first_fresh_stamps_expiry_and_never_for_a_stale_one() {
    let soon = observed(&dbs(&[("a", Db::Ok { age: 990 })]), Carry::Ok, 5_000);
    assert_eq!(soon.next_wake_ms, Some(5_000 + 10_000 + 1_000));
    let far = observed(&dbs(&[("a", Db::Ok { age: 100 })]), Carry::Ok, 5_000);
    assert_eq!(far.next_wake_ms, Some(906_000));
    let stale = observed(&dbs(&[("a", Db::Stale { age: 5_000 })]), Carry::Red, 5_000);
    assert_eq!(stale.next_wake_ms, None);
}

#[test_id(tfffalh)]
#[test]
fn a_failed_late_lost_or_shadowed_observe_decides_nothing_and_wakes_a_cadence_on() {
    let red = observed(&dbs(&[("a", Db::Never)]), Carry::Ok, 1);
    assert_eq!(mails(&red).len(), 1, "a read that succeeded does act");
    for outcome in [
        Outcome::Failed("no".into()),
        Outcome::TimedOut { lost_at_restart: false },
        Outcome::TimedOut { lost_at_restart: true },
        Outcome::Shadowed,
        Outcome::Succeeded("not a snapshot".into()),
    ] {
        let d = turn(answered(OBSERVE, outcome.clone()), Carry::Ok, 9_000);
        assert_eq!(d.effects, vec![], "{outcome:?}");
        assert_eq!(d.carry, Carry::Ok);
        assert_eq!(d.next_wake_ms, None, "{outcome:?}");
    }
}

#[test_id(ts2hoi7)]
#[test]
fn a_mail_that_failed_timed_out_was_lost_at_restart_or_shadowed_is_not_sent_again() {
    let planted = observed(&dbs(&[("a", Db::Never)]), Carry::Ok, 9_000);
    assert_eq!(mails(&planted).len(), 1, "the same carry and time do mail when a read says so");
    for outcome in [
        Outcome::Succeeded("sent".into()),
        Outcome::Failed("no mailbox".into()),
        Outcome::TimedOut { lost_at_restart: false },
        Outcome::TimedOut { lost_at_restart: true },
        Outcome::Shadowed,
    ] {
        let d = turn(answered(MAIL, outcome.clone()), Carry::Red, 9_000);
        assert_eq!((d.effects, d.carry, d.next_wake_ms), (vec![], Carry::Red, None), "{outcome:?}");
    }
}

#[test_id(tphl5du)]
#[test]
fn a_config_that_is_not_a_number_of_seconds_is_refused_naming_the_key() {
    assert_eq!(Decide::configure(&Values::of([(MAX_AGE_KEY, " 7200 ")])), Ok(Config { max_age_s: 7200 }));
    let why = Decide::configure(&Values::of([(MAX_AGE_KEY, "soon")])).unwrap_err();
    assert!(why.contains(MAX_AGE_KEY), "{why}");
}
