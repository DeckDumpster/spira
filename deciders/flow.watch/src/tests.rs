use super::*;
use decider::{Asked, Facts};
use serde_json::json;

const GAP: u64 = 60_000;
const SENTINEL_TIMER: u64 = 100;

fn row(shadow: &[&str]) -> Config {
    Config {
        look_gap_ms: GAP,
        window_hours: 0.5,
        baseline_hours: 24.0,
        grace_secs: 0,
        unobservable_grace_secs: 1_000_000,
        rework_window_hours: 6.0,
        sentinel_timer_secs: SENTINEL_TIMER,
        shadow_kinds: shadow.iter().map(|s| s.to_string()).collect(),
    }
}

fn calm(now: u64) -> FlowSnapshot {
    FlowSnapshot {
        now,
        halted: false,
        export: Ok(()),
        velocity_floor: None,
        dwell_limit: None,
        backlog: Ok(0),
        baseline: Ok(0.0),
        velocity: Ok(vec![]),
        stage: Ok(Stage {
            dwell: vec![],
            round_health: (0, 0, 0, 0),
            rework: (0, 0, 0.0),
            regression: vec![],
        }),
        slots: Err("no sample".into()),
        sentinel: Ok(0),
        next_change: None,
    }
}

fn overrun(now: u64) -> FlowSnapshot {
    FlowSnapshot {
        sentinel: Ok(SENTINEL_TIMER * 10),
        ..calm(now)
    }
}

fn idle_slots(now: u64) -> FlowSnapshot {
    let slots = Slots {
        live: 0,
        ceiling: 4,
        ready: 3,
        capacity_paused: false,
    };
    FlowSnapshot {
        slots: Ok((slots, slots)),
        ..calm(now)
    }
}

fn called(c: serde_json::Value) -> Facts {
    Facts {
        carries: [(CALL.to_string(), c.to_string())].into(),
        ..Facts::default()
    }
}

fn turn(cfg: &Config, event: Event, carry: &Carry, facts: &Facts, now_ms: u64) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event: &event,
        now_ms,
        facts: Ok(facts),
        delivered: &[],
        carried: carry,
        config: cfg,
    })
}

fn answered(outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: OBSERVE.into(),
            input: String::new(),
        },
        outcome,
    }
}

/// The turn that hears the look answered with `snap` at `at_ms`.
fn look(cfg: &Config, snap: &FlowSnapshot, carry: &Carry, at_ms: u64) -> Decision<Carry> {
    let body = serde_json::to_string(snap).unwrap();
    turn(
        cfg,
        answered(Outcome::Succeeded(body)),
        carry,
        &Facts::default(),
        at_ms,
    )
}

fn requests(d: &Decision<Carry>, name: &str) -> Vec<Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) | Effect::Probe(r) if r.name == name => Some(r.clone()),
            _ => None,
        })
        .collect()
}

fn mails(d: &Decision<Carry>) -> Vec<Mail> {
    requests(d, MAIL)
        .iter()
        .map(|r| serde_json::from_str(&r.input).unwrap())
        .collect()
}

fn statuses(d: &Decision<Carry>) -> Statuses {
    let status = requests(d, STATUS);
    assert!(matches!(d.effects.last(), Some(Effect::Probe(r)) if r.name == STATUS));
    serde_json::from_str(&status[0].input).unwrap()
}

#[test_id(terjbe1)]
#[test]
fn a_wake_asks_the_world_with_the_windows_and_the_instant_in_seconds() {
    let d = turn(
        &row(&[]),
        Event::Woke,
        &Carry::default(),
        &Facts::default(),
        90_500,
    );
    let observe = requests(&d, OBSERVE);
    assert!(matches!(&d.effects[..], [Effect::Probe(_)]));
    assert_eq!(observe[0].key, OBSERVE);
    let params: Params = serde_json::from_str(&observe[0].input).unwrap();
    assert_eq!(params, row(&[]).params(90));
    assert_eq!(
        (
            params.window_hours,
            params.baseline_hours,
            params.rework_window_hours,
            params.sentinel_timer_secs
        ),
        (0.5, 24.0, 6.0, SENTINEL_TIMER)
    );
    assert_eq!(d.next_wake_ms, None, "the row keeps no period");
    assert_eq!(d.carry, Carry::default());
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
        let d = turn(
            &row(&[]),
            answered(outcome.clone()),
            &Carry::default(),
            &Facts::default(),
            5_000,
        );
        assert!(d.effects.is_empty(), "{outcome:?}");
        assert_eq!(d.next_wake_ms, Some(5_000 + GAP), "{outcome:?}");
    }
}

#[test_id(tpqbwsm)]
#[test]
fn a_halted_world_or_an_unreadable_snapshot_changes_nothing() {
    let carry = Carry {
        words: [("flow:backlog".to_string(), "gap".to_string())].into(),
        ..Carry::default()
    };
    let calm = look(&row(&[]), &calm(10), &carry, 10_000);
    assert!(
        !requests(&calm, STATUS).is_empty(),
        "a world running is judged"
    );
    let d = look(&row(&[]), &FlowSnapshot::halted(10), &carry, 10_000);
    assert_eq!(
        d,
        Decision {
            effects: vec![],
            carry: carry.clone(),
            next_wake_ms: None
        }
    );
    let junk = turn(
        &row(&[]),
        answered(Outcome::Succeeded("junk".into())),
        &carry,
        &Facts::default(),
        10_000,
    );
    assert_eq!(
        junk,
        Decision {
            effects: vec![],
            carry,
            next_wake_ms: None
        }
    );
}

#[test_id(twzoqcr)]
#[test]
fn an_answer_to_anything_but_the_look_decides_nothing() {
    let carry = Carry::default();
    for name in [OBSERVE, STATUS, MAIL] {
        let event = Event::Answered {
            asked: Asked {
                name: name.into(),
                input: String::new(),
            },
            outcome: Outcome::Failed("down".into()),
        };
        let d = turn(&row(&[]), event, &carry, &Facts::default(), 5_000);
        if name == OBSERVE {
            assert_eq!(
                d.next_wake_ms,
                Some(5_000 + GAP),
                "the look's own failure is"
            );
            continue;
        }
        assert_eq!(
            d,
            Decision {
                effects: vec![],
                carry: carry.clone(),
                next_wake_ms: None
            },
            "{name}"
        );
    }
}

#[test_id(tbe6a8t)]
#[test]
fn a_confirmed_gap_is_mailed_once_and_recorded_with_every_status() {
    let d = look(&row(&[]), &overrun(1_000), &Carry::default(), 1_000_000);
    let sent = requests(&d, MAIL);
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].key,
        format!(
            "flow.watch:mail:1000:{:016x}",
            conditions::fnv1a(&sent[0].input)
        )
    );
    assert_eq!(sent[0].deadline_ms, ACT_DEADLINE_MS);
    let mail = &mails(&d)[0];
    assert_eq!(mail.subject, "FLOW: gap — flow:sentinel-overrun");
    assert!(
        mail.body
            .ends_with("This has no deterministic remedy — it needs judgement, not a retry.\n"),
        "{}",
        mail.body
    );
    assert_eq!(d.carry.words["flow:sentinel-overrun"], "gap");
    assert_eq!(d.carry.alerted["flow:sentinel-overrun"], 1_000);
    let st = statuses(&d);
    assert_eq!(st.ts, "1970-01-01T00:16:40Z");
    assert!(st.rows.len() > 10);
    let overrun = st
        .rows
        .iter()
        .find(|r| r["key"] == "flow:sentinel-overrun")
        .unwrap();
    assert_eq!(
        (&overrun["status"], &overrun["is_gap"]),
        (&json!("gap"), &json!(true))
    );
}

#[test_id(t0c7s0p)]
#[test]
fn a_gap_already_alerted_for_is_not_mailed_again() {
    let first = look(&row(&[]), &overrun(1_000), &Carry::default(), 1_000_000);
    let again = look(&row(&[]), &overrun(1_030), &first.carry, 1_030_000);
    assert!(mails(&again).is_empty());
    assert_eq!(
        again.carry, first.carry,
        "an unchanged verdict leaves the journal alone"
    );
    assert_eq!(statuses(&again).ts, "1970-01-01T00:17:10Z");
}

#[test_id(t57vlqp)]
#[test]
fn a_shadowed_kind_is_recorded_but_never_mailed_or_marked_alerted() {
    let d = look(
        &row(&["flow:sentinel-overrun"]),
        &overrun(1_000),
        &Carry::default(),
        1_000_000,
    );
    assert!(mails(&d).is_empty());
    assert!(!d.carry.alerted.contains_key("flow:sentinel-overrun"));
    assert_eq!(d.carry.words["flow:sentinel-overrun"], "gap");
    let d = look(&row(&["*"]), &overrun(1_000), &Carry::default(), 1_000_000);
    assert!(mails(&d).is_empty());
    let kind = look(
        &row(&["flow"]),
        &overrun(1_000),
        &Carry::default(),
        1_000_000,
    );
    assert_eq!(
        mails(&kind).len(),
        1,
        "the switch is matched against the whole key, not its kind, as before"
    );
}

#[test_id(t3w31fe)]
#[test]
fn a_gap_inside_its_grace_is_not_mailed_and_wakes_when_the_grace_ends() {
    let mut cfg = row(&[]);
    cfg.grace_secs = 300;
    let d = look(&cfg, &overrun(1_000), &Carry::default(), 1_000_000);
    assert!(mails(&d).is_empty());
    assert_eq!(d.next_wake_ms, Some((1_000 + 300) * 1000));
}

#[test_id(ttcdu28)]
#[test]
fn a_calm_world_with_no_reading_blind_mails_nothing_and_records_satisfied_keys() {
    let d = look(&row(&[]), &calm(1_000), &Carry::default(), 1_000_000);
    assert!(mails(&d).is_empty());
    assert_eq!(d.carry.words["flow:backlog"], "satisfied");
    assert_eq!(
        d.next_wake_ms,
        Some((1_000 + 1_000_000) * 1000),
        "the slots no sample read yet are unobservable, inside their grace"
    );
}

#[test_id(tjxtp99)]
#[test]
fn a_failed_export_blinds_the_stage_family_and_mails_for_it_once() {
    let mut cfg = row(&[]);
    cfg.unobservable_grace_secs = 0;
    let snap = FlowSnapshot {
        export: Err("disk".into()),
        ..calm(1_000)
    };
    let d = look(&cfg, &snap, &Carry::default(), 1_000_000);
    let subjects: Vec<String> = mails(&d).into_iter().map(|m| m.subject).collect();
    assert!(
        subjects.contains(&"FLOW: gap — flow:bead-stage".to_string()),
        "{subjects:?}"
    );
    assert!(
        !subjects
            .iter()
            .any(|s| s.contains("flow:rework") || s.contains("round-health")),
        "{subjects:?}"
    );
}

#[test_id(t2agh5r)]
#[test]
fn the_next_age_change_is_a_wake_no_sooner_than_a_look_gap_after_the_answer() {
    let soon = FlowSnapshot {
        next_change: Some(1_001),
        ..calm(1_000)
    };
    let d = look(&row(&[]), &soon, &Carry::default(), 1_000_000);
    assert_eq!(d.next_wake_ms, Some(1_000_000 + GAP));
    let later = FlowSnapshot {
        next_change: Some(2_000),
        ..calm(1_000)
    };
    let d = look(&row(&[]), &later, &Carry::default(), 1_000_000);
    assert_eq!(d.next_wake_ms, Some(2_000_000));
}

#[test_id(tm38tey)]
#[test]
fn the_earlier_of_a_grace_end_and_an_age_change_is_the_wake() {
    let mut cfg = row(&[]);
    cfg.grace_secs = 300;
    let snap = FlowSnapshot {
        next_change: Some(900_000),
        ..overrun(1_000)
    };
    let d = look(&cfg, &snap, &Carry::default(), 1_000_000);
    assert_eq!(d.next_wake_ms, Some(1_300_000));
    let snap = FlowSnapshot {
        next_change: Some(1_100),
        ..overrun(1_000)
    };
    let d = look(&cfg, &snap, &Carry::default(), 1_000_000);
    assert_eq!(d.next_wake_ms, Some(1_100_000));
}

#[test_id(tmcc05d)]
#[test]
fn a_key_no_longer_judged_is_left_out_of_the_carry() {
    let mut carry = Carry::default();
    carry.state.insert(
        "flow:retired".into(),
        step(
            1,
            RawStatus::Unobservable { reason: "x".into() },
            100,
            HysteresisState::default(),
        )
        .1,
    );
    carry.alerted.insert("flow:retired".into(), 1);
    let d = look(&row(&[]), &calm(10), &carry, 10_000);
    assert!(
        !d.carry.state.contains_key("flow:retired")
            && !d.carry.alerted.contains_key("flow:retired")
    );
}

#[test_id(toi28v3)]
#[test]
fn idle_capacity_is_unobservable_until_the_scheduler_has_judged_its_limit() {
    let d = look(&row(&[]), &idle_slots(10), &Carry::default(), 10_000);
    assert_eq!(d.carry.words["flow:idle-capacity"], "unobservable");
}

#[test_id(tflm1yu)]
#[test]
fn a_slot_refusal_makes_idle_capacity_satisfied_whatever_the_slots_read() {
    assert_eq!(Decide::default().declares(), &[Ask::carry(CALL)]);
    let body = serde_json::to_string(&idle_slots(10)).unwrap();
    let facts = called(json!({
        "task_limit": {"name": "t", "limit": 4, "held": 0},
        "slot_refusal": "full",
    }));
    let d = turn(
        &row(&[]),
        answered(Outcome::Succeeded(body)),
        &Carry::default(),
        &facts,
        10_000,
    );
    assert_eq!(d.carry.words["flow:idle-capacity"], "satisfied");
}

#[test_id(tnywnxj)]
#[test]
fn idle_slots_under_a_judged_limit_with_no_refusal_are_a_gap_mailed_with_the_limit_named() {
    let body = serde_json::to_string(&idle_slots(10)).unwrap();
    let facts = called(json!({"task_limit": {"name": "builders", "limit": 4, "held": 0}}));
    let d = turn(
        &row(&[]),
        answered(Outcome::Succeeded(body)),
        &Carry::default(),
        &facts,
        10_000,
    );
    assert_eq!(d.carry.words["flow:idle-capacity"], "gap");
    let idle = mails(&d)
        .into_iter()
        .find(|m| m.subject == "FLOW: gap — flow:idle-capacity")
        .expect("an idle-capacity mail");
    assert!(idle.body.contains("builders"), "{}", idle.body);
}

#[test_id(tk14lxf)]
#[test]
fn a_gap_that_closes_clears_its_alert_so_the_next_one_mails_again() {
    let first = look(&row(&[]), &overrun(1_000), &Carry::default(), 1_000_000);
    let closed = look(&row(&[]), &calm(1_030), &first.carry, 1_030_000);
    assert_eq!(closed.carry.words["flow:sentinel-overrun"], "satisfied");
    assert!(!closed.carry.alerted.contains_key("flow:sentinel-overrun"));
    assert!(!closed.carry.state.contains_key("flow:sentinel-overrun"));
    let reopened = look(&row(&[]), &overrun(1_060), &closed.carry, 1_060_000);
    assert_eq!(mails(&reopened).len(), 1);
}

#[test_id(te38jic)]
#[test]
fn the_config_is_read_from_the_declared_keys() {
    let values = Values::of([
        (LOOK_GAP_KEY, "45"),
        (WINDOW_KEY, "0.25"),
        (BASELINE_KEY, "12"),
        (GRACE_KEY, "0"),
        (UNOBSERVABLE_GRACE_KEY, "600"),
        (REWORK_WINDOW_KEY, "3"),
        (SENTINEL_PERIOD_KEY, "90"),
        (SHADOW_KEY, "flow:rework  *"),
    ]);
    assert_eq!(
        Decide::configure(&values),
        Ok(Config {
            look_gap_ms: 45_000,
            window_hours: 0.25,
            baseline_hours: 12.0,
            grace_secs: 0,
            unobservable_grace_secs: 600,
            rework_window_hours: 3.0,
            sentinel_timer_secs: 90,
            shadow_kinds: vec!["flow:rework".into(), "*".into()],
        })
    );
    let refused = Values::of([(LOOK_GAP_KEY, "45"), (WINDOW_KEY, "-1")]);
    assert!(Decide::configure(&refused).is_err());
    let cfg = Decide::configure(&values).unwrap();
    let woke = turn(
        &cfg,
        Event::Woke,
        &Carry::default(),
        &Facts::default(),
        7_000,
    );
    let params: Params = serde_json::from_str(&requests(&woke, OBSERVE)[0].input).unwrap();
    assert_eq!(params, cfg.params(7));
    let lost = answered(Outcome::Failed("x".into()));
    let again = turn(&cfg, lost, &Carry::default(), &Facts::default(), 7_000);
    assert_eq!(again.next_wake_ms, Some(7_000 + 45_000));
}

#[test_id(tyltqzr)]
#[test]
fn the_mail_key_digest_is_the_one_the_old_handler_keyed_with() {
    for text in ["", "a", "{\"subject\":\"FLOW: gap — flow:backlog\"}"] {
        assert_eq!(conditions::fnv1a(text), runtime::event::fnv1a(text));
    }
}
