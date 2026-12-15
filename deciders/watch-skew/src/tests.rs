use decider::{Asked, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request, Values};

use super::*;

const RUNNING: &str = "1111111111111111111111111111111111111111";
const TIP: &str = "2222222222222222222222222222222222222222";

fn config() -> Config {
    Config {
        releases: "rel".into(),
        release_repo: "file:///relrepo".into(),
        gh_intake_repo: "intake/repo".into(),
        gh: "bin/gh".into(),
        run: "nowhere/run".into(),
        queue_dir: "q".into(),
        ships_release: true,
    }
}

fn snap(mode: Mode, running: &str, tip: &str) -> Snapshot {
    Snapshot {
        repo: "r/home".into(),
        mode,
        activated: Some("rel-1".into()),
        manifest_commit: Some(running.into()),
        base: Some("local/main".into()),
        tip: Some(tip.into()),
        verify: Verify {
            ok: true,
            out: String::new(),
        },
        behind: (running != tip).then_some(2),
        ..Snapshot::default()
    }
}

fn call_under(config: &Config, event: &Event, carried: &Carry, now_ms: u64) -> Decision<Carry> {
    let facts = Facts::default();
    Decide.decide(&Input {
        event,
        now_ms,
        facts: Ok(&facts),
        delivered: &[],
        carried,
        config,
    })
}

fn call(event: &Event, carried: &Carry, now_ms: u64) -> Decision<Carry> {
    call_under(&config(), event, carried, now_ms)
}

fn observed(outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: OBSERVE.into(),
            input: String::new(),
        },
        outcome,
    }
}

/// The turn on the observe's answer of `s`, with `carried` carried, at `now_ms`.
fn turn(carried: &Carry, s: &Snapshot, now_ms: u64) -> Decision<Carry> {
    let body = serde_json::to_string(s).unwrap();
    call(&observed(Outcome::Succeeded(body)), carried, now_ms)
}

fn requests<'a>(d: &'a Decision<Carry>, name: &str) -> Vec<&'a Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) if r.name == name => Some(r),
            _ => None,
        })
        .collect()
}

fn questions(d: &Decision<Carry>) -> Vec<Question> {
    requests(d, ESCALATE)
        .iter()
        .map(|r| serde_json::from_str(&r.input).unwrap())
        .collect()
}

fn declining(since: u64, counted: Option<u32>) -> Carry {
    Carry {
        declined_since: Some(since),
        declined: counted.map(|n| ("r/home".to_string(), n)).into_iter().collect(),
        ..Carry::default()
    }
}

fn locked(mode: Mode) -> Snapshot {
    Snapshot {
        queue_lock_held: true,
        ..snap(mode, RUNNING, TIP)
    }
}

#[test_id(tk3x9a1)]
#[test]
fn a_wake_asks_one_probe_of_the_observe_and_carries_and_wakes_for_nothing() {
    let d = call(&Event::Woke, &Carry::default(), 5);
    assert_eq!(d.effects.len(), 1, "{:?}", d.effects);
    match &d.effects[0] {
        Effect::Probe(r) => {
            assert_eq!(r.name, OBSERVE);
            assert_eq!(r.deadline_ms, OBSERVE_DEADLINE_MS);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!((d.carry, d.next_wake_ms), (Carry::default(), None));
}

#[test_id(tm2c7bd)]
#[test]
fn a_local_release_running_the_tip_asks_nothing_and_wakes_for_nothing() {
    let behind = turn(&Carry::default(), &snap(Mode::Local, RUNNING, TIP), 0);
    assert!(!behind.effects.is_empty(), "the control asks");
    let d = turn(&Carry::default(), &snap(Mode::Local, TIP, TIP), 0);
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!((d.carry, d.next_wake_ms), (Carry::default(), None));
}

#[test_id(tq8f4ne)]
#[test]
fn a_local_release_trailing_the_landed_base_asks_the_operator_once_for_each_condition() {
    let d = turn(&Carry::default(), &snap(Mode::Local, RUNNING, TIP), 0);
    let qs = questions(&d);
    assert_eq!(qs.len(), 2, "{qs:?}");
    assert!(qs.iter().all(|q| q.from == FROM));
    assert!(qs.iter().any(|q| q.default.contains("land-local")));
    assert!(qs
        .iter()
        .any(|q| q.body.contains("LOCAL-BEHIND") && q.body.contains("2 commit(s) behind")));
    assert!(qs.iter().any(|q| q.body.contains("LOCAL-SKEW")));
    assert_eq!(d.carry.escalated.len(), 2);
    assert!(requests(&d, ESCALATE)
        .iter()
        .all(|r| r.deadline_ms == ESCALATE_DEADLINE_MS && r.key.starts_with("watch.skew:")));
}

/// LOCAL-SKEW, LOCAL-BEHIND and LOCAL-TAMPERED, all from one snapshot.
fn behind_and_tampered() -> Snapshot {
    Snapshot {
        verify: Verify {
            ok: false,
            out: "hash mismatch".into(),
        },
        ..snap(Mode::Local, RUNNING, TIP)
    }
}

/// The request key of the question whose body names `finding`.
fn key_asked_about(d: &Decision<Carry>, finding: &str) -> String {
    requests(d, ESCALATE)
        .iter()
        .zip(questions(d))
        .find(|(_, q)| q.body.contains(finding))
        .map(|(r, _)| r.key.clone())
        .unwrap_or_else(|| panic!("no question about {finding}: {:?}", d.effects))
}

#[test_id(td9wrku)]
#[test]
fn two_conditions_raised_in_one_pass_are_requested_under_one_key_each() {
    let d = turn(&Carry::default(), &behind_and_tampered(), 0);
    let keys: Vec<&str> = requests(&d, ESCALATE).iter().map(|r| r.key.as_str()).collect();
    let distinct: std::collections::BTreeSet<&str> = keys.iter().copied().collect();
    assert_eq!(distinct.len(), keys.len(), "{keys:?}");
    assert_eq!(keys.len(), d.carry.escalated.len(), "{keys:?}");
    for condition in d.carry.escalated.values() {
        let key = format!("watch.skew:{:016x}", skew_core::cksum(condition));
        assert!(distinct.contains(key.as_str()), "{condition}: {keys:?}");
    }
}

#[test_id(tim8wsh)]
#[test]
fn a_condition_is_asked_under_the_same_key_on_every_pass() {
    let first = turn(&Carry::default(), &snap(Mode::Local, RUNNING, TIP), 0);
    let later_tip = "3333333333333333333333333333333333333333";
    let moved = Snapshot {
        behind: Some(7),
        ..snap(Mode::Local, RUNNING, later_tip)
    };
    let later = turn(&Carry::default(), &moved, 3 * CADENCE_MS);
    assert_ne!(questions(&first), questions(&later), "the control: the findings differ");
    assert_ne!(
        key_asked_about(&first, "LOCAL-SKEW"),
        key_asked_about(&first, "LOCAL-BEHIND"),
        "a key of its own, not one they all share"
    );
    for finding in ["LOCAL-SKEW", "LOCAL-BEHIND"] {
        assert_eq!(key_asked_about(&first, finding), key_asked_about(&later, finding));
    }
    let tampered = turn(&Carry::default(), &behind_and_tampered(), 1);
    assert_eq!(
        key_asked_about(&first, "LOCAL-SKEW"),
        key_asked_about(&tampered, "LOCAL-SKEW")
    );
}

#[test_id(tr5w1xh)]
#[test]
fn a_condition_already_carried_as_escalated_is_not_asked_again() {
    let s = snap(Mode::Local, RUNNING, TIP);
    let first = turn(&Carry::default(), &s, 0);
    assert_eq!(questions(&first).len(), 2);
    let again = turn(&first.carry, &s, 3_600_000);
    assert!(again.effects.is_empty(), "{:?}", again.effects);
    assert_eq!(again.carry, first.carry);
}

#[test_id(tv7j2pz)]
#[test]
fn a_new_condition_beside_an_escalated_one_is_asked_and_the_old_one_stays_carried() {
    let behind = snap(Mode::Local, RUNNING, TIP);
    let first = turn(&Carry::default(), &behind, 0);
    let tampered = Snapshot {
        verify: Verify {
            ok: false,
            out: "hash mismatch".into(),
        },
        ..behind
    };
    let d = turn(&first.carry, &tampered, 1);
    let qs = questions(&d);
    assert_eq!(qs.len(), 1, "{qs:?}");
    assert!(qs[0].body.contains("LOCAL-TAMPERED") && qs[0].body.contains("hash mismatch"));
    assert_eq!(d.carry.escalated.len(), first.carry.escalated.len() + 1);
}

#[test_id(tb0d6qy)]
#[test]
fn a_local_release_running_a_recorded_hotfix_is_not_skew() {
    let unrecorded = turn(&Carry::default(), &snap(Mode::Local, RUNNING, TIP), 0);
    assert!(!unrecorded.effects.is_empty(), "the control asks");
    let s = Snapshot {
        hotfix_line: Some(format!("RUNNING UNLANDED {RUNNING}: standing fix")),
        ..snap(Mode::Local, RUNNING, TIP)
    };
    let d = turn(&Carry::default(), &s, 0);
    assert!(d.effects.is_empty(), "{:?}", d.effects);
}

#[test_id(tn4s8kc)]
#[test]
fn a_land_in_flight_silences_the_local_skew_question_but_not_the_behind_one() {
    let d = turn(&Carry::default(), &locked(Mode::Local), 0);
    let qs = questions(&d);
    assert_eq!(qs.len(), 1, "{qs:?}");
    assert!(qs[0].body.contains("LOCAL-BEHIND"));
}

#[test_id(tz1h5vm)]
#[test]
fn an_unresolvable_tip_in_local_mode_is_cannot_check_and_asks_nothing() {
    let resolved = turn(&Carry::default(), &snap(Mode::Local, RUNNING, TIP), 0);
    assert!(!resolved.effects.is_empty(), "the control asks");
    let s = Snapshot {
        tip: None,
        ..snap(Mode::Local, RUNNING, TIP)
    };
    let d = turn(&Carry::default(), &s, 0);
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!(d.carry, Carry::default());
}

#[test_id(tw9y3ra)]
#[test]
fn a_release_trailing_its_base_with_the_queue_idle_asks_one_refresh_keyed_by_the_tip() {
    let d = turn(&Carry::default(), &snap(Mode::Release, RUNNING, TIP), 0);
    let r = requests(&d, REFRESH);
    assert_eq!(r.len(), 1, "{:?}", d.effects);
    assert_eq!(r[0].input, "r/home");
    assert_eq!(r[0].key, format!("watch.skew:refresh:r/home:{TIP}"));
    assert_eq!(r[0].deadline_ms, REFRESH_DEADLINE_MS);
    assert!(requests(&d, LOG).is_empty());
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tc6u2oe)]
#[test]
fn a_checkout_trailing_its_base_is_refreshed_too() {
    let d = turn(&Carry::default(), &snap(Mode::Checkout, RUNNING, TIP), 0);
    assert_eq!(requests(&d, REFRESH).len(), 1);
}

#[test_id(tg3l7in)]
#[test]
fn a_release_running_its_base_asks_no_refresh_and_a_local_release_is_never_refreshed() {
    let behind = turn(&Carry::default(), &snap(Mode::Release, RUNNING, TIP), 0);
    assert_eq!(requests(&behind, REFRESH).len(), 1, "the control refreshes");
    let running_base = turn(&Carry::default(), &snap(Mode::Release, TIP, TIP), 0);
    assert!(requests(&running_base, REFRESH).is_empty());
    let local = turn(&Carry::default(), &snap(Mode::Local, RUNNING, TIP), 0);
    assert!(requests(&local, REFRESH).is_empty());
}

#[test_id(tx8e4bj)]
#[test]
fn a_refresh_the_queue_lock_forbids_is_declined_timed_from_its_first_pass_and_wakes_at_the_third_cadence(
) {
    let d = turn(&Carry::default(), &locked(Mode::Release), 40_000);
    assert!(requests(&d, REFRESH).is_empty() && requests(&d, LOG).is_empty());
    assert_eq!(d.carry.declined_since, Some(40_000));
    assert!(d.carry.declined.is_empty());
    assert_eq!(d.next_wake_ms, Some(40_000 + 3 * CADENCE_MS));
}

#[test_id(ty2m9sf)]
#[test]
fn a_declined_skew_is_asked_for_refresh_only_once_its_decline_lapses() {
    let held = turn(&Carry::default(), &locked(Mode::Release), 0);
    assert!(requests(&held, REFRESH).is_empty());
    let lapsed = turn(
        &held.carry,
        &snap(Mode::Release, RUNNING, TIP),
        CADENCE_MS,
    );
    assert_eq!(requests(&lapsed, REFRESH).len(), 1, "{:?}", lapsed.effects);
    assert_eq!(lapsed.carry, Carry::default());
    assert_eq!(lapsed.next_wake_ms, None);
}

#[test_id(ta5k1wd)]
#[test]
fn a_decline_standing_three_cadences_alarms_once_in_the_refresh_log_and_counts_them() {
    let d = turn(
        &declining(1_000, None),
        &locked(Mode::Release),
        1_000 + 3 * CADENCE_MS,
    );
    let logs = requests(&d, LOG);
    assert_eq!(logs.len(), 1, "{:?}", d.effects);
    assert!(logs[0].input.contains("has declined 3 consecutive passes"));
    assert!(logs[0].input.contains("r/home"));
    assert_eq!(logs[0].deadline_ms, WRITE_DEADLINE_MS);
    assert_eq!(d.carry.declined.get("r/home"), Some(&3));
    assert_eq!(d.carry.declined_since, Some(1_000));
    assert_eq!(d.next_wake_ms, Some(1_000 + 183 * CADENCE_MS));
}

#[test_id(te7p3hv)]
#[test]
fn a_decline_of_two_cadences_has_not_reached_the_alarm_and_wakes_at_the_third() {
    let d = turn(
        &declining(0, None),
        &locked(Mode::Release),
        2 * CADENCE_MS,
    );
    assert!(requests(&d, LOG).is_empty());
    assert_eq!(d.carry.declined.get("r/home"), Some(&2));
    assert_eq!(d.next_wake_ms, Some(3 * CADENCE_MS));
}

#[test_id(tj1c6zk)]
#[test]
fn a_decline_already_counted_is_not_counted_or_alarmed_twice() {
    let d = turn(
        &declining(0, Some(3)),
        &locked(Mode::Release),
        3 * CADENCE_MS + 10,
    );
    assert!(requests(&d, LOG).is_empty());
    assert_eq!(d.carry.declined.get("r/home"), Some(&3));
    assert_eq!(d.next_wake_ms, Some(183 * CADENCE_MS));
}

#[test_id(tp4n8gu)]
#[test]
fn a_decline_alarms_again_every_180_passes_after_the_first_and_wakes_a_full_180_on() {
    let d = turn(
        &declining(0, Some(182)),
        &locked(Mode::Release),
        183 * CADENCE_MS,
    );
    assert_eq!(requests(&d, LOG).len(), 1);
    assert_eq!(d.carry.declined.get("r/home"), Some(&183));
    assert_eq!(d.next_wake_ms, Some(363 * CADENCE_MS));
}

#[test_id(tl6a2xr)]
#[test]
fn a_decline_that_ends_clears_its_streak_and_its_start_and_wakes_for_nothing() {
    let carried = Carry {
        declined: [("r/home".to_string(), 4)].into(),
        ..declining(5, None)
    };
    let d = turn(&carried, &snap(Mode::Release, TIP, TIP), 9);
    assert_eq!(d.carry, Carry::default());
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tf9t5mq)]
#[test]
fn an_observe_that_failed_timed_out_or_answered_unreadably_decides_nothing() {
    let carried = declining(7, Some(1));
    let answered = turn(&carried, &snap(Mode::Local, RUNNING, TIP), 99);
    assert!(!answered.effects.is_empty(), "the control asks");
    for outcome in [
        Outcome::Failed("git exited 128".into()),
        Outcome::TimedOut {
            lost_at_restart: false,
        },
        Outcome::Succeeded("{".into()),
    ] {
        let d = call(&observed(outcome), &carried, 99);
        assert!(d.effects.is_empty(), "{:?}", d.effects);
        assert_eq!((d.carry, d.next_wake_ms), (carried.clone(), None));
    }
}

#[test_id(tu0b3dw)]
#[test]
fn the_answer_to_a_question_a_log_line_or_a_refresh_changes_nothing() {
    let carried = declining(7, Some(1));
    let answered = turn(&carried, &snap(Mode::Local, RUNNING, TIP), 99);
    assert_ne!(answered.carry, carried, "the control moves the carry");
    for name in [ESCALATE, LOG, REFRESH] {
        let ended = Event::Answered {
            asked: Asked {
                name: name.into(),
                input: String::new(),
            },
            outcome: Outcome::Succeeded("done".into()),
        };
        let d = call(&ended, &carried, 99);
        assert!(d.effects.is_empty(), "{name}: {:?}", d.effects);
        assert_eq!((d.carry, d.next_wake_ms), (carried.clone(), None));
    }
}

#[test_id(th2v7yj)]
#[test]
fn the_seven_declared_keys_are_the_config_the_decision_runs_under_and_a_missing_one_is_refused_by_name() {
    let pairs: Vec<(&str, &str)> = KEYS
        .iter()
        .map(|k| (*k, if k.ends_with("SHIPS_RELEASE") { "1" } else { "elsewhere" }))
        .collect();
    let configured = Decide::configure(&Values::of(pairs.iter().copied())).unwrap();
    assert_eq!(configured.releases, "elsewhere");
    let body = serde_json::to_string(&snap(Mode::Local, RUNNING, TIP)).unwrap();
    let d = call_under(&configured, &observed(Outcome::Succeeded(body)), &Carry::default(), 0);
    assert_eq!(questions(&d).len(), 2, "{:?}", d.effects);
    let why = Decide::configure(&Values::of(pairs[1..].iter().copied())).unwrap_err();
    assert!(why.contains("SPIRA_RELEASES"), "{why}");
}

fn unshipped() -> Config {
    Config {
        ships_release: false,
        ..config()
    }
}

fn turn_unshipped(carried: &Carry, s: &Snapshot, now_ms: u64) -> Decision<Carry> {
    let body = serde_json::to_string(s).unwrap();
    call_under(&unshipped(), &observed(Outcome::Succeeded(body)), carried, now_ms)
}

#[test_id(tjrw9r8)]
#[test]
fn a_local_release_is_asked_about_only_for_its_own_verify_when_the_home_repository_ships_none() {
    for behind in [None, Some(2)] {
        let s = Snapshot {
            behind,
            ..snap(Mode::Local, RUNNING, TIP)
        };
        let d = turn_unshipped(&Carry::default(), &s, 0);
        assert!(d.effects.is_empty(), "{behind:?}: {:?}", d.effects);
    }
    let d = turn_unshipped(&Carry::default(), &behind_and_tampered(), 0);
    let qs = questions(&d);
    assert_eq!(qs.len(), 1, "{qs:?}");
    assert!(qs[0].body.contains("LOCAL-TAMPERED"));
}

#[test_id(tjrw9r9)]
#[test]
fn a_refresh_is_asked_by_the_checkouts_own_commit_when_the_home_repository_ships_none() {
    let at_tip = Snapshot {
        head: Some(TIP.into()),
        ..snap(Mode::Release, RUNNING, TIP)
    };
    let d = turn_unshipped(&Carry::default(), &at_tip, 0);
    assert!(requests(&d, REFRESH).is_empty(), "{:?}", d.effects);
    let held = Snapshot {
        queue_lock_held: true,
        ..at_tip
    };
    let d = turn_unshipped(&Carry::default(), &held, 5 * CADENCE_MS);
    assert!(requests(&d, REFRESH).is_empty());
    assert_eq!((d.carry.declined_since, d.carry.declined.len()), (None, 0));

    let behind = Snapshot {
        head: Some(RUNNING.into()),
        ..snap(Mode::Release, TIP, TIP)
    };
    let d = turn_unshipped(&Carry::default(), &behind, 0);
    assert_eq!(requests(&d, REFRESH).len(), 1, "{:?}", d.effects);
}
