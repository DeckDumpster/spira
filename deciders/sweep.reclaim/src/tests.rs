use super::*;

const NOW: u64 = 10_000_000;

fn config() -> Config {
    Config {
        cadence_ms: 3_600_000,
        cache_cap_bytes: 2 * GIB,
        tmp_idle_secs: 2 * 3_600,
        log_cap_bytes: MIB,
    }
}

fn turn(carried: &Carry, event: &Event) -> Decision<Carry> {
    Decide.decide(&Input {
        event,
        now_ms: NOW,
        facts: Ok(&decider::Facts::default()),
        delivered: &[],
        carried,
        config: &config(),
    })
}

fn answer(name: &str, outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: name.into(),
            input: String::new(),
        },
        outcome,
    }
}

fn observed(carried: &Carry, snap: &Snapshot) -> Decision<Carry> {
    turn(
        carried,
        &answer(
            OBSERVE,
            Outcome::Succeeded(serde_json::to_string(snap).unwrap()),
        ),
    )
}

fn reclaiming(pending: u32) -> Carry {
    Carry {
        phase: Phase::Reclaiming,
        pending,
    }
}

fn tmp(path: &str, verdict: Verdict, age: u64) -> Candidate {
    Candidate {
        path: path.into(),
        bytes: 1,
        age,
        verdict,
    }
}

fn repo(name: &str, backlog: Option<(u64, u64)>) -> Repo {
    Repo {
        name: name.into(),
        path: format!("co/{name}"),
        error: String::new(),
        backlog: backlog.map(|(loose, unindexed_packs)| Backlog {
            loose,
            unindexed_packs,
        }),
    }
}

fn cache(path: &str, mtime: u64, gib: u64) -> CacheFile {
    CacheFile {
        mtime,
        bytes: gib * GIB,
        path: path.into(),
    }
}

fn requests(d: &Decision<Carry>) -> Vec<(&str, &str, &str, u64)> {
    d.effects
        .iter()
        .map(|e| match e {
            Effect::Request(r) => (
                r.name.as_str(),
                r.key.as_str(),
                r.input.as_str(),
                r.deadline_ms,
            ),
            other => panic!("not a journaled request: {other:?}"),
        })
        .collect()
}

#[test_id(tl3zk70)]
#[test]
fn a_wake_starts_observing_with_a_probe_and_one_while_a_pass_reclaims_asks_nothing() {
    let d = turn(&Carry::default(), &Event::Woke);
    assert_eq!(d.carry.phase, Phase::Observing);
    assert_eq!(
        d.effects,
        [Effect::Probe(Request {
            name: OBSERVE.into(),
            key: OBSERVE.into(),
            input: String::new(),
            deadline_ms: 120_000,
        })]
    );
    let busy = turn(&reclaiming(2), &Event::Woke);
    assert_eq!((busy.carry, busy.effects), (reclaiming(2), vec![]));
}

#[test_id(tcf6vwe)]
#[test]
fn only_a_tmp_directory_judged_reclaimable_is_removed_with_its_age_in_the_key() {
    let d = observed(
        &Carry::default(),
        &Snapshot {
            tmp: vec![
                tmp("t/old", Verdict::Reclaim, 9),
                tmp("t/new", Verdict::Fresh, 1),
                tmp("t/link", Verdict::Symlink, 99),
                tmp("t/sock", Verdict::Special, 99),
            ],
            ..Snapshot::default()
        },
    );
    assert_eq!(requests(&d), [(REMOVE_TMP, "t/old:9", "t/old", 300_000)]);
    assert_eq!(d.carry, reclaiming(1));
}

#[test_id(tr4b1uh)]
#[test]
fn a_checkout_with_a_backlog_or_an_unknown_one_is_maintained_and_a_tidy_one_is_not() {
    let mut broken = repo("broken", Some((0, 0)));
    broken.error = "no such path".into();
    let d = observed(
        &Carry::default(),
        &Snapshot {
            repos: vec![
                repo("loose", Some((100, 0))),
                repo("packs", Some((0, 10))),
                repo("unknown", None),
                broken,
                repo("tidy", Some((99, 9))),
            ],
            ..Snapshot::default()
        },
    );
    let keys: Vec<_> = requests(&d).iter().map(|r| r.1).collect();
    assert_eq!(
        keys,
        [
            "maintain:loose",
            "maintain:packs",
            "maintain:unknown",
            "maintain:broken"
        ]
    );
    assert!(requests(&d)
        .iter()
        .all(|r| r.0 == MAINTAIN && r.3 == 600_000));
    let sent: Repo = serde_json::from_str(requests(&d)[3].2).unwrap();
    assert_eq!(sent.error, "no such path");
}

#[test_id(tkd9hv2)]
#[test]
fn the_cache_is_trimmed_oldest_first_only_to_the_cap() {
    let d = observed(
        &Carry::default(),
        &Snapshot {
            cache: vec![cache("a", 1, 1), cache("b", 2, 1), cache("c", 3, 1)],
            ..Snapshot::default()
        },
    );
    let (name, key, input, deadline) = requests(&d)[0];
    assert_eq!((name, key, deadline), (TRIM_CACHE, "cache", 120_000));
    assert_eq!(serde_json::from_str::<Vec<String>>(input).unwrap(), ["a"]);
    let within = observed(
        &Carry::default(),
        &Snapshot {
            cache: vec![cache("a", 1, 1), cache("b", 2, 1)],
            ..Snapshot::default()
        },
    );
    assert_eq!((within.carry, within.effects), (Carry::default(), vec![]));
}

#[test_id(tmx3q8a)]
#[test]
fn a_log_over_its_cap_is_capped_and_one_at_the_cap_is_left() {
    let d = observed(
        &Carry::default(),
        &Snapshot {
            logs: vec![
                LogFile {
                    path: "l/big".into(),
                    bytes: MIB + 1,
                },
                LogFile {
                    path: "l/ok".into(),
                    bytes: MIB,
                },
            ],
            ..Snapshot::default()
        },
    );
    assert_eq!(
        requests(&d),
        [(CAP_LOG, "log:l/big:1048577", "l/big", 120_000)]
    );
}

#[test_id(tv0hn5c)]
#[test]
fn the_legs_are_asked_tmp_then_maintain_then_cache_then_log_and_the_pass_counts_each() {
    let d = observed(
        &Carry::default(),
        &Snapshot {
            repos: vec![repo("r", None)],
            cache: vec![cache("a", 1, 3)],
            tmp: vec![tmp("t", Verdict::Reclaim, 1)],
            logs: vec![LogFile {
                path: "l".into(),
                bytes: 2 * MIB,
            }],
        },
    );
    let names: Vec<_> = requests(&d).iter().map(|r| r.0).collect();
    assert_eq!(names, [REMOVE_TMP, MAINTAIN, TRIM_CACHE, CAP_LOG]);
    assert_eq!(d.carry, reclaiming(4));
}

#[test_id(tzo2ey6)]
#[test]
fn a_pass_with_several_legs_ends_when_each_request_has_ended_whatever_the_way() {
    let mut carry = reclaiming(4);
    for (name, outcome) in [
        (REMOVE_TMP, Outcome::Succeeded("done".into())),
        (CAP_LOG, Outcome::Failed("refused".into())),
        (
            TRIM_CACHE,
            Outcome::TimedOut {
                lost_at_restart: true,
            },
        ),
        (MAINTAIN, Outcome::Shadowed),
    ] {
        assert_ne!(carry, Carry::default());
        carry = turn(&carry, &answer(name, outcome)).carry;
    }
    assert_eq!(carry, Carry::default());
}

#[test_id(tfa8s1d)]
#[test]
fn a_pass_that_finds_nothing_to_do_is_idle_and_waits_for_nothing() {
    let d = observed(
        &Carry {
            phase: Phase::Observing,
            pending: 0,
        },
        &Snapshot::default(),
    );
    assert_eq!(
        (d.carry, d.effects, d.next_wake_ms),
        (Carry::default(), vec![], None)
    );
}

#[test_id(tnb7y4e)]
#[test]
fn an_observe_while_a_pass_reclaims_changes_nothing() {
    let busy = reclaiming(2);
    let snap = Snapshot {
        tmp: vec![tmp("t/a", Verdict::Reclaim, 1)],
        ..Snapshot::default()
    };
    let d = observed(&busy, &snap);
    assert_eq!((d.carry, d.effects, d.next_wake_ms), (busy, vec![], None));
}

#[test_id(tws5j3m)]
#[test]
fn an_answer_outside_a_reclaiming_pass_or_of_another_request_changes_nothing() {
    let late = turn(
        &Carry::default(),
        &answer(CAP_LOG, Outcome::Succeeded(String::new())),
    );
    assert_eq!((late.carry, late.effects), (Carry::default(), vec![]));
    let foreign = turn(
        &reclaiming(1),
        &answer(OBSERVE, Outcome::Failed("down".into())),
    );
    assert_eq!(foreign.carry, reclaiming(1));
    let heard = turn(
        &reclaiming(1),
        &Event::Heard {
            tag: "x".into(),
            body: String::new(),
        },
    );
    assert_eq!(heard.carry, reclaiming(1));
}

#[test_id(ts1m6kq)]
#[test]
fn an_observe_that_failed_timed_out_or_is_unreadable_leaves_the_pass_observing_and_asks_nothing() {
    let observing = Carry {
        phase: Phase::Observing,
        pending: 0,
    };
    for outcome in [
        Outcome::Failed("no".into()),
        Outcome::TimedOut {
            lost_at_restart: false,
        },
        Outcome::TimedOut {
            lost_at_restart: true,
        },
        Outcome::Shadowed,
        Outcome::Succeeded("not json".into()),
    ] {
        let d = turn(&observing, &answer(OBSERVE, outcome));
        assert_eq!(
            (d.carry, d.effects, d.next_wake_ms),
            (observing.clone(), vec![], None)
        );
    }
}

#[test_id(tp9w2xb)]
#[test]
fn the_next_look_is_when_the_soonest_fresh_tmp_directory_has_idled_long_enough() {
    let snap = Snapshot {
        tmp: vec![
            tmp("t/a", Verdict::Fresh, 7_000),
            tmp("t/b", Verdict::Fresh, 3_600),
            tmp("t/c", Verdict::Reclaim, 0),
            tmp("t/d", Verdict::Fresh, 7_200),
        ],
        ..Snapshot::default()
    };
    assert_eq!(
        observed(&Carry::default(), &snap).next_wake_ms,
        Some(NOW + 200_000)
    );
    let none = Snapshot {
        tmp: vec![tmp("t/d", Verdict::Fresh, 7_200)],
        ..Snapshot::default()
    };
    assert_eq!(observed(&Carry::default(), &none).next_wake_ms, None);
}

#[test_id(tg8c0ra)]
#[test]
fn a_maintenance_that_failed_or_timed_out_is_asked_again_after_the_lock_age_and_nothing_else_is() {
    let after = |name, outcome| turn(&reclaiming(2), &answer(name, outcome)).next_wake_ms;
    let due = Some(NOW + 1_200_000);
    assert_eq!(after(MAINTAIN, Outcome::Failed("held".into())), due);
    assert_eq!(
        after(
            MAINTAIN,
            Outcome::TimedOut {
                lost_at_restart: false
            }
        ),
        due
    );
    assert_eq!(
        after(
            MAINTAIN,
            Outcome::TimedOut {
                lost_at_restart: true
            }
        ),
        None
    );
    assert_eq!(after(MAINTAIN, Outcome::Succeeded(String::new())), None);
    assert_eq!(after(MAINTAIN, Outcome::Shadowed), None);
    assert_eq!(after(CAP_LOG, Outcome::Failed("no".into())), None);
}

#[test_id(tei4u7z)]
#[test]
fn a_cap_or_a_cadence_that_is_not_a_number_refuses_the_task_naming_the_key() {
    let good = [
        (CADENCE_KEY, "3600"),
        (CACHE_DIR_KEY, ""),
        (STORE_ROOT_KEY, ""),
        ("SPIRA_RUN", "run"),
        (CACHE_CAP_KEY, "2"),
        (TMP_ROOT_KEY, "tmp"),
        (TMP_IDLE_KEY, "2"),
        (LOG_CAP_KEY, "1"),
        (LOG_KEEP_KEY, "3"),
        ("SPIRA_WIKI", ""),
    ];
    let config = Decide::configure(&Values::of(good)).expect("the good values configure");
    assert_eq!(config, self::config());
    for bad in [
        CADENCE_KEY,
        CACHE_CAP_KEY,
        TMP_IDLE_KEY,
        LOG_CAP_KEY,
        LOG_KEEP_KEY,
    ] {
        let set = good.map(|(k, v)| (k, if k == bad { "big" } else { v }));
        let why = Decide::configure(&Values::of(set)).unwrap_err();
        assert!(why.contains(bad), "{why}");
    }
}
