use super::*;

const NOW: u64 = 100 * DAY_MS;
const DAY_MS: u64 = DAY_SECS * 1000;

fn config() -> Config {
    Decide::configure(&values("*-*-* 04:20:00")).unwrap()
}

fn values(calendar: &str) -> Values {
    Values::of([
        (CALENDAR_KEY, calendar),
        ("SPIRA_RUN", "run"),
        (KEEP_DAYS_KEY, "3"),
        (BY_FAMILY_KEY, ""),
    ])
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

fn family(name: &str, age_days: Option<u64>) -> Family {
    Family {
        family: name.into(),
        bytes: 1,
        oldest_ts: age_days.map(|d| NOW - d * DAY_MS),
    }
}

fn snap(families: Vec<Family>) -> Snapshot {
    Snapshot {
        families,
        default_days: 3,
        overrides: BTreeMap::new(),
    }
}

fn observed(carry: &Carry, s: &Snapshot) -> Decision<Carry> {
    turn(
        carry,
        &answer(
            OBSERVE,
            Outcome::Succeeded(serde_json::to_string(s).unwrap()),
        ),
    )
}

fn pruning(in_flight: &[&str]) -> Carry {
    Carry {
        phase: Phase::Pruning,
        last_fired: Some(1),
        in_flight: in_flight.iter().map(|s| s.to_string()).collect(),
    }
}

fn pruned(carry: &Carry, outcome: Outcome) -> Decision<Carry> {
    turn(carry, &answer(PRUNE, outcome))
}

fn requests(d: &Decision<Carry>) -> Vec<&Request> {
    d.effects
        .iter()
        .map(|e| match e {
            Effect::Request(r) => r,
            other => panic!("{other:?}"),
        })
        .collect()
}

#[test_id(tfk8myw)]
#[test]
fn a_wake_asks_the_observe_as_a_probe_and_arms_the_next_calendar_slot() {
    let d = turn(&Carry::default(), &Event::Woke);
    let [Effect::Probe(p)] = &d.effects[..] else {
        panic!("{:?}", d.effects)
    };
    assert_eq!(
        (
            p.name.as_str(),
            p.key.as_str(),
            p.input.as_str(),
            p.deadline_ms
        ),
        (OBSERVE, OBSERVE, "", 10_000)
    );
    assert_eq!(d.next_wake_ms, Some(config().calendar.next_after(NOW)));
    assert_eq!(d.carry, Carry::default());
}

#[test_id(tux1agy)]
#[test]
fn a_family_with_rows_past_its_retention_is_pruned_to_the_cutoff_and_a_younger_one_is_not() {
    let d = observed(
        &Carry::default(),
        &snap(vec![
            family("zz-old", Some(4)),
            family("zz-young", Some(2)),
            family("zz-empty", None),
        ]),
    );
    let cutoff = NOW / 1000 - 3 * DAY_SECS;
    let [r] = requests(&d)[..] else {
        panic!("{:?}", d.effects)
    };
    assert_eq!(r.key, format!("sweep.tsd/zz-old/{cutoff}"));
    assert_eq!((r.name.as_str(), r.deadline_ms), (PRUNE, 300_000));
    let p: Prune = serde_json::from_str(&r.input).unwrap();
    assert_eq!(
        (p.family.as_str(), p.keep_days, p.cutoff),
        ("zz-old", 3, cutoff)
    );
    assert_eq!(
        d.carry,
        Carry {
            phase: Phase::Pruning,
            last_fired: Some(NOW),
            in_flight: vec!["zz-old".into()],
        }
    );
}

#[test_id(tvvf8n5)]
#[test]
fn a_family_an_hour_past_its_bound_waits_and_one_a_full_day_past_is_pruned() {
    let hour = 3_600_000;
    let mut young = family("zz", None);
    young.oldest_ts = Some(NOW - 3 * DAY_MS - hour);
    let s = snap(vec![young]);
    let d = observed(&Carry::default(), &s);
    assert_eq!((requests(&d).len(), &d.carry), (0, &Carry::default()));
    assert_eq!(due(&s, NOW), Some(NOW - 3 * DAY_MS - hour + 4 * DAY_MS));
    let d = observed(&Carry::default(), &snap(vec![family("zz", Some(4))]));
    let [r] = requests(&d)[..] else { panic!() };
    let p: Prune = serde_json::from_str(&r.input).unwrap();
    assert_eq!(p.cutoff, NOW / 1000 - 3 * DAY_SECS);
}

#[test_id(tk6r00o)]
#[test]
fn a_family_a_reader_needs_is_kept_past_a_shorter_configured_retention() {
    let kept = observed(
        &Carry::default(),
        &snap(vec![family("cert-pass", Some(20))]),
    );
    assert!(kept.effects.is_empty());
    let pruned = observed(
        &Carry::default(),
        &snap(vec![family("cert-pass", Some(31))]),
    );
    assert_eq!(requests(&pruned).len(), 1);
}

#[test_id(tg62592)]
#[test]
fn a_per_family_override_moves_the_cutoff() {
    let mut s = snap(vec![family("zz", Some(5))]);
    s.overrides.insert("zz".into(), 10);
    assert!(observed(&Carry::default(), &s).effects.is_empty());
    s.overrides.insert("zz".into(), 4);
    assert_eq!(requests(&observed(&Carry::default(), &s)).len(), 1);
}

#[test_id(t8hbmut)]
#[test]
fn an_idle_pass_leaves_the_carry_alone_so_nothing_is_journaled() {
    let carry = Carry {
        last_fired: Some(5),
        ..Carry::default()
    };
    let d = observed(&carry, &snap(vec![family("zz", Some(1))]));
    assert_eq!((d.carry, d.effects), (carry, vec![]));
}

#[test_id(t88j0tz)]
#[test]
fn a_pass_with_a_prune_in_flight_asks_for_nothing() {
    let busy = pruning(&["zz"]);
    let d = observed(&busy, &snap(vec![family("zz", Some(9))]));
    assert_eq!((d.carry, d.effects), (busy, vec![]));
}

#[test_id(ttxleuv)]
#[test]
fn each_answered_prune_leaves_the_flight_and_the_last_one_ends_the_pass() {
    let busy = pruning(&["a", "b"]);
    let d = pruned(&busy, Outcome::Succeeded("b: kept 1, dropped 2".into()));
    assert_eq!(
        (d.carry.phase, d.carry.in_flight.clone()),
        (Phase::Pruning, vec!["a".to_string()])
    );
    let d = pruned(&d.carry, Outcome::Succeeded("a: kept 0, dropped 0".into()));
    assert_eq!(
        (d.carry.phase, d.carry.in_flight.len(), d.carry.last_fired),
        (Phase::Idle, 0, Some(1))
    );
}

#[test_id(tm5xg2x)]
#[test]
fn an_answer_that_names_no_family_in_flight_settles_the_oldest_one() {
    let d = pruned(
        &pruning(&["a", "b"]),
        Outcome::Succeeded("unreadable".into()),
    );
    assert_eq!(d.carry.in_flight, ["b"]);
}

#[test_id(tml4tiu)]
#[test]
fn a_failed_a_timed_out_and_a_lost_prune_each_settle_like_an_answered_one() {
    for outcome in [
        Outcome::Failed("refused".into()),
        Outcome::TimedOut {
            lost_at_restart: false,
        },
        Outcome::TimedOut {
            lost_at_restart: true,
        },
    ] {
        let d = pruned(&pruning(&["a"]), outcome.clone());
        assert_eq!(
            (d.carry.phase, d.carry.in_flight.len()),
            (Phase::Idle, 0),
            "{outcome:?}"
        );
        assert_eq!((d.effects, d.next_wake_ms), (vec![], None));
    }
}

#[test_id(t4qjd9e)]
#[test]
fn a_shadowed_prune_changes_nothing() {
    let busy = pruning(&["a"]);
    let d = pruned(&busy, Outcome::Shadowed);
    assert_eq!((d.carry, d.effects, d.next_wake_ms), (busy, vec![], None));
}

#[test_id(tlfxvuv)]
#[test]
fn a_prune_answer_while_idle_changes_nothing() {
    let d = pruned(
        &Carry::default(),
        Outcome::Succeeded("a: kept 1, dropped 0".into()),
    );
    assert_eq!((d.carry, d.effects), (Carry::default(), vec![]));
}

#[test_id(tgvpgho)]
#[test]
fn an_observe_that_failed_or_is_not_a_snapshot_asks_nothing_and_keeps_the_carry() {
    let busy = pruning(&["a"]);
    for event in [
        answer(OBSERVE, Outcome::Succeeded("not json".into())),
        answer(OBSERVE, Outcome::Failed("SPIRA_RUN is empty".into())),
        answer(
            OBSERVE,
            Outcome::TimedOut {
                lost_at_restart: true,
            },
        ),
        answer(OBSERVE, Outcome::Shadowed),
        Event::Heard {
            tag: "x".into(),
            body: String::new(),
        },
    ] {
        let d = turn(&busy, &event);
        assert_eq!(
            (d.carry, d.effects, d.next_wake_ms),
            (busy.clone(), vec![], None),
            "{event:?}"
        );
    }
}

#[test_id(tnlv4ue)]
#[test]
fn the_next_wake_is_the_earlier_of_the_next_slot_and_the_soonest_family_a_day_past_its_bound() {
    let slot = config().calendar.next_after(NOW);
    let soon = snap(vec![family("zz-a", Some(1)), family("zz-b", Some(2))]);
    let due_at = NOW - 2 * DAY_MS + 4 * DAY_MS;
    assert_eq!(due(&soon, NOW), Some(due_at));
    assert_eq!(
        observed(&Carry::default(), &soon).next_wake_ms,
        Some(due_at.min(slot))
    );
    let far = snap(vec![family("zz", Some(9))]);
    assert_eq!(
        due(&far, NOW),
        None,
        "a family already past its bound is not due again"
    );
    assert!(
        observed(&Carry::default(), &far).next_wake_ms.is_some()
    );
}

#[test_id(t4z7zjt)]
#[test]
fn a_family_is_due_a_day_past_its_retention_and_an_override_moves_it() {
    let snap = |overrides: &[(&str, u32)]| Snapshot {
        families: vec![
            Family {
                family: "a".into(),
                bytes: 1,
                oldest_ts: Some(1_000),
            },
            Family {
                family: "b".into(),
                bytes: 1,
                oldest_ts: None,
            },
        ],
        default_days: 7,
        overrides: overrides.iter().map(|(f, d)| (f.to_string(), *d)).collect(),
    };
    assert_eq!(due(&snap(&[]), 0), Some(1_000 + 8 * DAY_MS));
    assert_eq!(due(&snap(&[("a", 2)]), 0), Some(1_000 + 3 * DAY_MS));
}

#[test_id(t130yl5)]
#[test]
fn a_family_is_kept_at_least_its_readers_window_and_an_unlisted_one_at_least_a_day() {
    let none = BTreeMap::new();
    assert_eq!(keep_days("cert-pass", 3, &none), 30);
    assert_eq!(keep_days("escape", 30, &none), 30);
    assert_eq!(keep_days("zz", 0, &none), 1);
    assert_eq!(keep_days("zz", 3, &[("zz".to_string(), 9)].into()), 9);
}

#[test_id(tsn72mi)]
#[test]
fn the_calendar_is_a_declared_key_and_a_spec_the_parser_refuses_refuses_the_task_naming_it() {
    assert!(Decide::configure(&values("*-*-* 04:20:00")).is_ok());
    let e = Decide::configure(&values("fortnightly")).unwrap_err();
    assert!(e.contains(CALENDAR_KEY), "{e}");
    assert!(Decide::configure(&Values::of([(CALENDAR_KEY, "*-*-* 04:20:00")])).is_err());
}

#[test_id(t6rghr3)]
#[test]
fn a_family_is_pruned_at_most_once_a_day_and_keeps_nothing_past_its_bound() {
    let mut rows: Vec<u64> = (0..33 * 24 * 60).map(|m| NOW - 33 * DAY_MS + m * 60_000).collect();
    let (mut now, end) = (NOW, NOW + 2 * DAY_MS);
    let mut prunes = vec![];
    loop {
        let s = |rows: &[u64]| Snapshot {
            families: vec![Family {
                family: "zz".into(),
                bytes: 1,
                oldest_ts: rows.first().copied(),
            }],
            default_days: 30,
            overrides: BTreeMap::new(),
        };
        let d = Decide.decide(&Input {
            event: &answer(OBSERVE, Outcome::Succeeded(serde_json::to_string(&s(&rows)).unwrap())),
            now_ms: now,
            facts: Ok(&decider::Facts::default()),
            delivered: &[],
            carried: &Carry::default(),
            config: &config(),
        });
        for r in requests(&d) {
            let p: Prune = serde_json::from_str(&r.input).unwrap();
            rows.retain(|ts| ts / 1000 >= p.cutoff);
            prunes.push(now);
            assert!(rows[0] / 1000 >= now / 1000 - 30 * DAY_SECS);
        }
        match due(&s(&rows), now) {
            Some(at) if at < end => now = at,
            _ => break,
        }
    }
    assert!(!prunes.is_empty() && prunes.len() <= 2, "{prunes:?}");
    assert!(prunes.windows(2).all(|w| w[1] - w[0] >= DAY_MS), "{prunes:?}");
}
