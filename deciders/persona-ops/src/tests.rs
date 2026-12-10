use super::*;
use decider::{Change, Facts};
use unit_model::UnitHandle;

const NOW: u64 = 1_000_000;
const INTERVAL_MS: u64 = 300_000;
const RUN: &str = "r1";

fn config() -> Config {
    let values = Values::of(KEYS.iter().map(|k| {
        let v = if *k == CADENCE_KEY { "300" } else { "pinned" };
        (*k, v)
    }));
    Decide::configure(&values).unwrap()
}

fn at(state: Phase) -> Carry {
    Carry {
        state,
        run_id: Some(RUN.into()),
        ..Carry::default()
    }
}

fn take(event: Event, carried: &Carry, now: u64) -> Decision<Carry> {
    let facts = Facts::default();
    Decide.decide(&Input {
        event: &event,
        now_ms: now,
        facts: Ok(&facts),
        delivered: &[],
        carried,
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

fn ok(name: &str, body: &str) -> Event {
    answered(name, Outcome::Succeeded(body.into()))
}

fn failed(name: &str, why: &str) -> Event {
    answered(name, Outcome::Failed(why.into()))
}

fn snap() -> Snapshot {
    Snapshot {
        halted: false,
        rune_present: true,
        prompt_head: "head-a".into(),
        prompt: "do the sweep".into(),
        live: 0,
        max: 1,
        draining: false,
        pause: Pause::Open,
    }
}

fn observed(snap: &Snapshot) -> Event {
    ok(OBSERVE, &serde_json::to_string(snap).unwrap())
}

fn ran_body(task_key: (&str, &str), exit: Exit) -> String {
    UnitRan {
        handle: UnitHandle::of(task_key.0, task_key.1).unwrap(),
        exit,
        duration_ms: 5,
    }
    .event_kind()
    .body
}

fn ran(exit: Exit) -> Event {
    Event::Heard {
        tag: UNIT_RAN.into(),
        body: ran_body((NAME, RUN), exit),
    }
}

fn brief(argv: &[&str]) -> String {
    serde_json::json!({
        "name": "ops-unit",
        "sys_file": "sys/dir/sys.md",
        "task_file": "sys/dir/task.md",
        "argv": argv,
        "env": [["K", "V"]],
    })
    .to_string()
}

fn requests(d: &Decision<Carry>) -> Vec<&Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) | Effect::Probe(r) => Some(r),
            _ => None,
        })
        .collect()
}

fn names(d: &Decision<Carry>) -> Vec<&str> {
    requests(d).iter().map(|r| r.name.as_str()).collect()
}

/// The act a request carries beside the pinned config.
fn act(r: &Request) -> serde_json::Value {
    let v: serde_json::Value = serde_json::from_str(&r.input).unwrap();
    assert_eq!(v["cfg"]["SPIRA_AGENT"], "pinned", "{v}");
    v["act"].clone()
}

fn line(r: &Request) -> LedgerLine {
    serde_json::from_value(act(r)).unwrap()
}

fn unchanged(state: Phase, event: Event) {
    let carried = Carry {
        red: 2,
        red_why: Some("x".into()),
        red_since: Some(5),
        wanted: Some("w".into()),
        ..at(state)
    };
    let d = take(event, &carried, NOW);
    assert_eq!(d.carry, carried);
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(t1l6bze)]
#[test]
fn a_wake_in_idle_asks_the_observe_probe_with_the_pinned_config_and_the_sweep_wanted() {
    let carried = Carry {
        wanted: Some("the prompt".into()),
        ..at(Phase::Idle)
    };
    let d = take(Event::Woke, &carried, NOW);
    let Some(Effect::Probe(r)) = d.effects.first() else {
        panic!("{:?}", d.effects)
    };
    assert_eq!(
        (r.name.as_str(), r.key.as_str(), r.deadline_ms),
        (OBSERVE, "", OBSERVE_DEADLINE_MS)
    );
    let input: serde_json::Value = serde_json::from_str(&r.input).unwrap();
    assert_eq!(input["sweep"], "the prompt");
    assert_eq!(input["cfg"]["SPIRA_AGENT"], "pinned");
    assert_eq!(d.effects.len(), 1);
    assert_eq!(d.carry, carried, "the observing phase is never carried");
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tegysrl)]
#[test]
fn a_wake_in_any_other_phase_starts_nothing_so_one_session_runs_at_a_time() {
    for s in [
        Phase::Preparing,
        Phase::Briefing,
        Phase::Starting,
        Phase::Stopping,
        Phase::Recording,
    ] {
        unchanged(s, Event::Woke);
    }
}

#[test_id(t2ywl1v)]
#[test]
fn an_observe_that_finds_nothing_to_sweep_ends_the_pass_with_no_request() {
    let mut halted = snap();
    halted.halted = true;
    let mut no_rune = snap();
    no_rune.rune_present = false;
    let mut blank = snap();
    blank.prompt_head = "  ".into();
    for s in [halted, no_rune, blank] {
        let d = take(observed(&s), &at(Phase::Idle), NOW);
        assert_eq!(d.carry.state, Phase::Idle);
        assert!(d.effects.is_empty());
        assert_eq!(d.next_wake_ms, None);
    }
}

#[test_id(tz93czr)]
#[test]
fn an_observe_of_the_head_already_swept_is_skipped() {
    let carried = Carry {
        swept_head: Some("head-a".into()),
        ..at(Phase::Idle)
    };
    let d = take(observed(&snap()), &carried, NOW);
    assert!(d.effects.is_empty());
    assert_eq!(d.carry.swept_head.as_deref(), Some("head-a"));
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tlfoy65)]
#[test]
fn an_observe_with_no_room_is_recorded_awake_naming_why_it_waits() {
    let mut full = snap();
    full.live = 1;
    let mut draining = snap();
    draining.draining = true;
    let mut paused = snap();
    paused.pause = Pause::Paused { left_s: 30 };
    for (s, why) in [
        (full, "capacity"),
        (draining, "draining"),
        (paused, "paused"),
    ] {
        let d = take(observed(&s), &Carry::default(), NOW);
        assert_eq!(d.carry.state, Phase::Idle);
        assert_eq!(names(&d), [LEDGER]);
        let r = requests(&d)[0];
        assert_eq!(r.key, "ops//awake");
        assert_eq!(
            (line(r).what.as_str(), line(r).detail.as_str()),
            ("awake", why)
        );
        assert_eq!(r.deadline_ms, HOST_DEADLINE_MS);
    }
}

#[test_id(ta8hbmi)]
#[test]
fn a_pass_that_waits_on_a_pause_wakes_when_the_pause_ends_or_a_cadence_on_if_it_is_unknown() {
    let mut s = snap();
    s.pause = Pause::Paused { left_s: 90 };
    assert_eq!(
        take(observed(&s), &at(Phase::Idle), 5_000).next_wake_ms,
        Some(95_000)
    );
    s.pause = Pause::Unknown;
    assert_eq!(
        take(observed(&s), &at(Phase::Idle), 5_000).next_wake_ms,
        Some(5_000 + INTERVAL_MS)
    );
    s.pause = Pause::Open;
    assert_eq!(
        take(observed(&s), &at(Phase::Idle), 5_000).next_wake_ms,
        None
    );
}

#[test_id(thwe28q)]
#[test]
fn a_refusal_for_capacity_or_no_prompt_wakes_nowhere_because_a_session_end_wakes_it() {
    let mut full = snap();
    full.live = 1;
    full.pause = Pause::Paused { left_s: 90 };
    let mut blank = snap();
    blank.prompt_head = String::new();
    blank.pause = Pause::Paused { left_s: 90 };
    for s in [full, blank] {
        assert_eq!(take(observed(&s), &at(Phase::Idle), 0).next_wake_ms, None);
    }
}

#[test_id(tr8dhmk)]
#[test]
fn an_observe_with_room_names_the_run_after_the_time_and_asks_the_intake_install() {
    let d = take(observed(&snap()), &Carry::default(), NOW);
    assert_eq!(d.carry.state, Phase::Preparing);
    assert_eq!(d.carry.run_id.as_deref(), Some("r1000000"));
    assert_eq!(d.carry.head.as_deref(), Some("head-a"));
    assert_eq!(d.carry.sweeping.as_deref(), Some("do the sweep"));
    assert_eq!(names(&d), [INTAKE_INSTALL]);
    let r = requests(&d)[0];
    assert_eq!(
        (r.key.as_str(), r.deadline_ms),
        ("ops/r1000000/intake", PREPARE_DEADLINE_MS)
    );
    assert_eq!(act(r), serde_json::Value::String(String::new()));
}

#[test_id(tc1x24l)]
#[test]
fn an_observe_answer_outside_idle_is_not_acted_on() {
    for s in [Phase::Preparing, Phase::Running, Phase::Recording] {
        unchanged(s, observed(&snap()));
    }
}

#[test_id(t5sgoz6)]
#[test]
fn an_observe_that_failed_or_answered_nonsense_changes_nothing() {
    unchanged(Phase::Idle, failed(OBSERVE, "no socket"));
    unchanged(Phase::Idle, ok(OBSERVE, "not a snapshot"));
}

#[test_id(t039bz5)]
#[test]
fn the_intake_install_outcome_asks_for_the_brief_whether_it_succeeded_or_failed() {
    let carried = Carry {
        sweeping: Some("p".into()),
        ..at(Phase::Preparing)
    };
    for event in [ok(INTAKE_INSTALL, ""), failed(INTAKE_INSTALL, "no glob")] {
        let d = take(event, &carried, NOW);
        assert_eq!(d.carry.state, Phase::Briefing);
        assert_eq!(names(&d), [BRIEF]);
        let r = requests(&d)[0];
        assert_eq!(
            (r.key.as_str(), r.deadline_ms),
            ("ops/r1/brief", BRIEF_DEADLINE_MS)
        );
        let ask: BriefAsk = serde_json::from_value(act(r)).unwrap();
        assert_eq!((ask.prompt.as_str(), ask.run_id.as_str()), ("p", RUN));
    }
}

#[test_id(tuye9bb)]
#[test]
fn a_late_intake_outcome_outside_preparing_changes_nothing() {
    unchanged(Phase::Running, ok(INTAKE_INSTALL, ""));
}

#[test_id(tcqcqzh)]
#[test]
fn a_ledger_or_stop_outcome_leaves_the_machine_where_it_is() {
    for event in [
        ok(LEDGER, ""),
        failed(LEDGER, "x"),
        ok(UNIT_STOP, ""),
        failed(UNIT_STOP, "x"),
    ] {
        unchanged(Phase::Stopping, event);
    }
}

#[test_id(t0iru3t)]
#[test]
fn a_brief_with_an_argv_starts_the_session_as_a_unit_keyed_by_the_run() {
    let d = take(
        ok(BRIEF, &brief(&["claude", "-p"])),
        &at(Phase::Briefing),
        NOW,
    );
    assert_eq!(d.carry.state, Phase::Starting);
    assert_eq!(d.carry.name.as_deref(), Some("ops-unit"));
    assert_eq!(names(&d), [UNIT_START]);
    let r = requests(&d)[0];
    assert_eq!((r.key.as_str(), r.deadline_ms), ("ops/r1", RUN_DEADLINE_MS));
    let unit: UnitSpec = serde_json::from_str(&r.input).unwrap();
    assert_eq!((unit.task.as_str(), unit.key.as_str()), (NAME, RUN));
    assert_eq!(unit.argv, ["claude", "-p"]);
    assert_eq!(unit.env, [("K".to_string(), "V".to_string())]);
    assert_eq!(unit.cwd, Some(PathBuf::from("sys/dir")));
}

#[test_id(th11qi2)]
#[test]
fn a_brief_with_no_argv_is_a_harness_red_that_records_and_cleans_up() {
    let d = take(ok(BRIEF, &brief(&[])), &at(Phase::Briefing), NOW);
    assert_eq!(d.carry.state, Phase::Recording);
    assert_eq!(names(&d), [LEDGER, CLEANUP]);
    assert_eq!((d.carry.red, d.carry.red_since), (1, Some(NOW)));
    assert_eq!(
        d.carry.red_why.as_deref(),
        Some("the brief returned no argv")
    );
}

#[test_id(ttrrzbs)]
#[test]
fn a_brief_answer_that_is_not_a_brief_changes_nothing() {
    unchanged(Phase::Briefing, ok(BRIEF, "not json"));
}

#[test_id(tfrvbft)]
#[test]
fn a_brief_refused_for_a_missing_statute_ends_the_pass_without_a_red_and_tries_a_cadence_on() {
    let error = format!("x: {STATUTE_MISSING}: y");
    let d = take(failed(BRIEF, &error), &at(Phase::Briefing), NOW);
    assert_eq!((d.carry.state, d.carry.red), (Phase::Idle, 0));
    assert_eq!(line(requests(&d)[0]).detail, "statute-core-missing");
    assert_eq!(d.next_wake_ms, Some(NOW + INTERVAL_MS));
}

#[test_id(tp115yr)]
#[test]
fn any_other_brief_failure_is_a_harness_red_naming_the_first_nonblank_line() {
    let d = take(
        failed(BRIEF, "\n  no model\nmore"),
        &at(Phase::Briefing),
        NOW,
    );
    assert_eq!(d.carry.state, Phase::Recording);
    assert_eq!(d.carry.red_why.as_deref(), Some("no model"));
    let l = line(requests(&d)[0]);
    assert_eq!(l.why.as_deref(), Some("no model"));
    assert_eq!(l.error.as_deref(), Some("\n  no model\nmore"));
    assert_eq!(
        (l.what.as_str(), l.detail.as_str(), l.rc),
        ("done", "harness-red", Some(1))
    );
    let cleanup = requests(&d)[1];
    assert_eq!(cleanup.key, "ops/r1/cleanup");
    assert_eq!(act(cleanup), serde_json::json!("r1"));
}

#[test_id(t3vovcz)]
#[test]
fn a_repeated_red_line_counts_up_and_a_new_one_starts_the_count_again() {
    let carried = Carry {
        red: 2,
        red_why: Some("same".into()),
        red_since: Some(5),
        ..at(Phase::Briefing)
    };
    let again = take(failed(BRIEF, "same"), &carried, NOW);
    assert_eq!((again.carry.red, again.carry.red_since), (3, Some(5)));
    let other = take(failed(BRIEF, "other"), &carried, NOW);
    assert_eq!((other.carry.red, other.carry.red_since), (1, Some(NOW)));
}

#[test_id(thrlnjj)]
#[test]
fn the_red_condition_is_held_once_the_reds_have_run_long_enough_and_cleared_with_the_session() {
    let carried = Carry {
        red: 1,
        red_why: Some("why".into()),
        red_since: Some(1_000),
        ..at(Phase::Briefing)
    };
    let early = take(failed(BRIEF, "why"), &carried, 1_000 + 2 * INTERVAL_MS - 1);
    assert!(early.carry.watch.held.is_empty());
    assert!(early
        .effects
        .iter()
        .all(|e| !matches!(e, Effect::Publish(_))));
    let held = take(failed(BRIEF, "why"), &carried, 1_000 + 2 * INTERVAL_MS);
    assert_eq!(held.carry.watch.held.len(), 1);
    assert_eq!(held.carry.watch.held[0].id, "why");
    let published: Vec<&Change> = held
        .effects
        .iter()
        .filter_map(|e| match e {
            Effect::Publish(c) => Some(c),
            _ => None,
        })
        .collect();
    assert_eq!(published.len(), 1);
    assert!(
        published[0].prefix.contains(NAME),
        "{}",
        published[0].prefix
    );

    let standing = Carry {
        state: Phase::Starting,
        head: Some("h".into()),
        watch: held.carry.watch.clone(),
        ..held.carry.clone()
    };
    let cleared = take(ok(UNIT_START, ""), &standing, 9_999_999);
    assert!(cleared.carry.watch.held.is_empty());
    let change = cleared.effects.iter().find_map(|e| match e {
        Effect::Publish(c) => Some(c),
        _ => None,
    });
    assert_eq!(change.map(|c| c.clear.len()), Some(1));
}

#[test_id(t0yvfzy)]
#[test]
fn a_started_session_clears_the_reds_remembers_the_head_it_swept_and_its_start_time() {
    let carried = Carry {
        red: 4,
        red_why: Some("w".into()),
        head: Some("head-a".into()),
        ..at(Phase::Starting)
    };
    let d = take(ok(UNIT_START, ""), &carried, NOW);
    assert_eq!(d.carry.state, Phase::Running);
    assert_eq!((d.carry.red, d.carry.red_why.clone()), (0, None));
    assert_eq!(d.carry.swept_head.as_deref(), Some("head-a"));
    assert_eq!(d.carry.started_at, Some(NOW));
    let r = requests(&d)[0];
    assert_eq!(
        (r.key.as_str(), line(r).detail.as_str()),
        ("ops/r1/awake", "sweep")
    );
    assert_eq!(d.next_wake_ms, Some(NOW + RUN_DEADLINE_MS));
}

#[test_id(tbzlukf)]
#[test]
fn a_session_that_would_not_start_is_a_harness_red() {
    let d = take(failed(UNIT_START, "no slot"), &at(Phase::Starting), NOW);
    assert_eq!(d.carry.state, Phase::Recording);
    assert_eq!(d.carry.red_why.as_deref(), Some("no slot"));
    assert_eq!(names(&d), [LEDGER, CLEANUP]);
}

#[test_id(tojwri0)]
#[test]
fn a_finished_cleanup_returns_to_idle_keeping_only_what_outlives_a_run() {
    let carried = Carry {
        red: 2,
        red_why: Some("w".into()),
        name: Some("n".into()),
        swept_head: Some("h".into()),
        wanted: Some("p".into()),
        head: Some("x".into()),
        ..at(Phase::Recording)
    };
    for event in [ok(CLEANUP, ""), failed(CLEANUP, "x")] {
        let d = take(event, &carried, NOW);
        assert!(d.effects.is_empty());
        assert_eq!(d.carry.state, Phase::Idle);
        assert_eq!(
            (
                d.carry.run_id.clone(),
                d.carry.name.clone(),
                d.carry.head.clone()
            ),
            (None, None, None)
        );
        assert_eq!(
            (
                d.carry.red,
                d.carry.swept_head.clone(),
                d.carry.wanted.clone()
            ),
            (2, Some("h".into()), Some("p".into()))
        );
        assert_eq!(
            d.next_wake_ms,
            Some(NOW + INTERVAL_MS),
            "a red waits a cadence"
        );
    }
}

#[test_id(tmmevhz)]
#[test]
fn a_recorded_run_with_no_red_wakes_at_once() {
    let d = take(ok(CLEANUP, ""), &at(Phase::Recording), NOW);
    assert_eq!(d.next_wake_ms, Some(NOW));
}

#[test_id(thhf2vp)]
#[test]
fn an_outcome_no_phase_expects_changes_nothing() {
    unchanged(Phase::Idle, ok(BRIEF, "{}"));
    unchanged(Phase::Idle, ok("persona.ops.other", ""));
    unchanged(Phase::Idle, ok(UNIT_START, ""));
    unchanged(Phase::Running, ok(CLEANUP, ""));
    unchanged(Phase::Idle, ok("other.task.write", ""));
}

#[test_id(tagy4nv)]
#[test]
fn a_session_that_ended_is_recorded_with_its_exit_code_and_cleaned_up_once() {
    let d = take(ran(Exit::Code(3)), &at(Phase::Running), NOW);
    assert_eq!(d.carry.state, Phase::Recording);
    assert_eq!(names(&d), [LEDGER, CLEANUP]);
    let l = requests(&d)[0];
    assert_eq!((line(l).what.as_str(), line(l).rc), ("done", Some(3)));
    assert_eq!(l.key, "ops/r1/done");
    assert_eq!(requests(&d)[1].key, "ops/r1/cleanup");
    let again = take(ran(Exit::Code(3)), &d.carry, NOW);
    assert!(again.effects.is_empty(), "a second end is not recorded");
}

#[test_id(tcwo05o)]
#[test]
fn a_session_ended_by_a_signal_or_an_unknown_exit_has_the_rc_the_sweep_gave_it() {
    let rc = |exit| line(requests(&take(ran(exit), &at(Phase::Running), NOW))[0]).rc;
    assert_eq!(rc(Exit::Signal(9)), Some(137));
    assert_eq!(rc(Exit::Unknown), Some(1));
    assert_eq!(rc(Exit::Code(0)), Some(0));
}

#[test_id(tnzn4ci)]
#[test]
fn a_session_that_ends_after_the_stop_was_asked_is_recorded_as_timed_out() {
    let d = take(ran(Exit::Code(0)), &at(Phase::Stopping), NOW);
    assert_eq!(line(requests(&d)[0]).rc, Some(124));
}

#[test_id(tadsroq)]
#[test]
fn a_unit_end_outside_running_or_stopping_or_of_another_task_is_not_recorded() {
    unchanged(Phase::Idle, ran(Exit::Code(0)));
    let foreign = Event::Heard {
        tag: UNIT_RAN.into(),
        body: ran_body(("other.task", RUN), Exit::Code(0)),
    };
    unchanged(Phase::Running, foreign);
    unchanged(
        Phase::Running,
        Event::Heard {
            tag: UNIT_RAN.into(),
            body: "not a unit end".into(),
        },
    );
}

#[test_id(t37jfri)]
#[test]
fn a_wake_before_the_session_deadline_arms_the_deadline_and_asks_nothing() {
    let carried = Carry {
        started_at: Some(NOW),
        ..at(Phase::Running)
    };
    let d = take(Event::Woke, &carried, NOW + 1);
    assert!(d.effects.is_empty());
    assert_eq!(d.carry, carried);
    assert_eq!(d.next_wake_ms, Some(NOW + RUN_DEADLINE_MS));
}

#[test_id(t1f023t)]
#[test]
fn a_wake_at_the_deadline_of_a_running_session_asks_to_stop_its_unit() {
    let carried = Carry {
        started_at: Some(NOW),
        ..at(Phase::Running)
    };
    let d = take(Event::Woke, &carried, NOW + RUN_DEADLINE_MS);
    assert_eq!(d.carry.state, Phase::Stopping);
    assert_eq!(names(&d), [UNIT_STOP]);
    let r = requests(&d)[0];
    assert_eq!(
        (r.key.as_str(), r.deadline_ms),
        ("ops/r1/stop", STOP_DEADLINE_MS)
    );
    let handle: UnitHandle = serde_json::from_str(&r.input).unwrap();
    assert_eq!(handle, UnitHandle::of(NAME, RUN).unwrap());
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tijknkj)]
#[test]
fn a_session_running_when_the_scheduler_restarted_is_not_started_again_and_its_deadline_is_armed() {
    let carried = Carry {
        started_at: Some(NOW),
        head: Some("head-a".into()),
        swept_head: Some("head-a".into()),
        ..at(Phase::Running)
    };
    let d = take(Event::Woke, &carried, NOW + INTERVAL_MS);
    assert!(d.effects.is_empty());
    assert_eq!(d.next_wake_ms, Some(NOW + RUN_DEADLINE_MS));
    let late = take(Event::Woke, &carried, NOW + RUN_DEADLINE_MS + 1);
    assert_eq!(names(&late), [UNIT_STOP]);
    let ended = take(ran(Exit::Code(0)), &carried, NOW + 11 * INTERVAL_MS);
    assert_eq!(names(&ended), [LEDGER, CLEANUP]);
}

#[test_id(t3zk8b4)]
#[test]
fn a_deadline_with_no_run_id_stops_nothing() {
    let carried = Carry {
        run_id: None,
        started_at: Some(NOW),
        ..at(Phase::Running)
    };
    let d = take(Event::Woke, &carried, NOW + RUN_DEADLINE_MS);
    assert!(d.effects.is_empty());
    assert_eq!(d.carry.state, Phase::Running);
}

#[test_id(tsxpysj)]
#[test]
fn a_request_that_timed_out_or_was_lost_at_a_restart_changes_nothing() {
    for state in [
        Phase::Preparing,
        Phase::Briefing,
        Phase::Starting,
        Phase::Recording,
    ] {
        for name in [
            INTAKE_INSTALL,
            BRIEF,
            UNIT_START,
            LEDGER,
            CLEANUP,
            UNIT_STOP,
        ] {
            for lost_at_restart in [false, true] {
                unchanged(state, answered(name, Outcome::TimedOut { lost_at_restart }));
            }
        }
    }
}

#[test_id(t097lwf)]
#[test]
fn a_request_shadowed_by_observe_mode_changes_nothing() {
    for state in [
        Phase::Idle,
        Phase::Preparing,
        Phase::Starting,
        Phase::Recording,
    ] {
        for name in [OBSERVE, INTAKE_INSTALL, BRIEF, UNIT_START, LEDGER, CLEANUP] {
            unchanged(state, answered(name, Outcome::Shadowed));
        }
    }
}

#[test_id(tymarxz)]
#[test]
fn a_publish_lost_at_a_restart_is_asked_again_while_it_still_stands() {
    let mut watch = Watching::default();
    let change = watch
        .pass(
            NAME,
            vec![Standing {
                id: "why".into(),
                subject: "all".into(),
                line: "P2 the red".into(),
            }],
            NOW,
        )
        .expect("a held condition is published");
    let carried = Carry {
        watch: watch.clone(),
        ..at(Phase::Idle)
    };
    let lost = Event::Answered {
        asked: Asked {
            name: decider::PUBLISH.into(),
            input: serde_json::to_string(&change).unwrap(),
        },
        outcome: Outcome::TimedOut {
            lost_at_restart: true,
        },
    };
    let d = take(lost.clone(), &carried, NOW + 1);
    assert_eq!(d.effects, [Effect::Publish(change.clone())]);
    assert_eq!(d.carry, carried);
    let moved_on = Carry {
        watch: Watching::default(),
        ..carried.clone()
    };
    assert!(take(lost, &moved_on, NOW + 1).effects.is_empty());
    let timed_out = Event::Answered {
        asked: Asked {
            name: decider::PUBLISH.into(),
            input: serde_json::to_string(&change).unwrap(),
        },
        outcome: Outcome::TimedOut {
            lost_at_restart: false,
        },
    };
    assert!(take(timed_out, &carried, NOW + 1).effects.is_empty());
}

fn said(topic: &str, payload: serde_json::Value) -> Event {
    Event::Heard {
        tag: TOPIC_CHANGED.into(),
        body: serde_json::json!({ "topic": topic, "payload": payload.to_string() }).to_string(),
    }
}

#[test_id(temi3tj)]
#[test]
fn a_heard_pass_names_the_prompt_wanted_and_nominal_clears_it() {
    let carried = at(Phase::Idle);
    let wanted = take(
        said(
            OPS_TOPIC,
            serde_json::json!({"state": "wanted", "at": 1, "prompt": "p"}),
        ),
        &carried,
        NOW,
    );
    assert_eq!(wanted.carry.wanted.as_deref(), Some("p"));
    assert!(wanted.effects.is_empty());
    let nominal = take(
        said(OPS_TOPIC, serde_json::json!({"state": "nominal", "at": 1})),
        &wanted.carry,
        NOW,
    );
    assert_eq!(nominal.carry.wanted, None);
}

#[test_id(t4s9uf0)]
#[test]
fn a_finished_pass_leaves_the_sweep_wanted_whatever_follows_a_wanted() {
    let wanted = take(
        said(
            OPS_TOPIC,
            serde_json::json!({"state": "wanted", "at": 1, "prompt": "p"}),
        ),
        &at(Phase::Idle),
        NOW,
    );
    let finished = take(
        said(
            OPS_TOPIC,
            serde_json::json!({"state": "finished", "at": 2, "session": "s"}),
        ),
        &wanted.carry,
        NOW + 1,
    );
    assert_eq!(finished.carry.wanted.as_deref(), Some("p"));
    let observe = take(Event::Woke, &finished.carry, NOW + 2);
    let Some(Effect::Probe(r)) = observe.effects.first() else {
        panic!("{:?}", observe.effects)
    };
    assert!(r.input.contains(r#""sweep":"p""#), "{}", r.input);
}

#[test_id(txufee6)]
#[test]
fn a_message_on_another_topic_or_in_no_known_shape_says_nothing_about_the_sweep() {
    let carried = Carry {
        wanted: Some("p".into()),
        ..at(Phase::Idle)
    };
    for event in [
        said(
            "persona/other/pass",
            serde_json::json!({"state": "nominal", "at": 1}),
        ),
        said(
            "world/state",
            serde_json::json!({"state": "nominal", "at": 1}),
        ),
        said(OPS_TOPIC, serde_json::json!("junk")),
        said(
            OPS_TOPIC,
            serde_json::json!({"state": "wanted", "prompt": "no time"}),
        ),
        said(OPS_TOPIC, serde_json::json!({"state": "nominal"})),
        Event::Heard {
            tag: TOPIC_CHANGED.into(),
            body: "not json".into(),
        },
        Event::Heard {
            tag: "other.tag".into(),
            body: String::new(),
        },
    ] {
        let d = take(event, &carried, NOW);
        assert_eq!(d.carry, carried);
        assert!(d.effects.is_empty());
    }
}

#[test_id(tav71se)]
#[test]
fn the_decider_is_woken_by_the_rune_and_its_topics_and_hears_the_session_end_and_each_message() {
    assert_eq!(Decide::WATCHES, [Watch::File(Root::Home, "runes/ops.rune")]);
    assert_eq!(Decide::TOPICS, ["world/state", "stop/#", OPS_TOPIC]);
    assert_eq!(Decide::HEARS, [UNIT_RAN, TOPIC_CHANGED]);
    assert!(
        Decide.declares().is_empty(),
        "no fact is read from the store"
    );
}

#[test_id(tx4bx6b)]
#[test]
fn the_cadence_is_the_least_gap_between_turns_and_a_value_that_is_no_cadence_is_refused_by_name() {
    assert_eq!(Decide::min_gap_ms(&config()), INTERVAL_MS);
    let bad = |cadence: &str, drop: Option<&str>| {
        Decide::configure(&Values::of(
            KEYS.iter()
                .filter(|k| Some(**k) != drop)
                .map(|k| (*k, if *k == CADENCE_KEY { cadence } else { "v" })),
        ))
    };
    assert!(bad("0", None).unwrap_err().contains(CADENCE_KEY));
    assert!(bad("x", None).unwrap_err().contains(CADENCE_KEY));
    assert!(bad("5", Some("SPIRA_RUN"))
        .unwrap_err()
        .contains("SPIRA_RUN"));
}

#[test_id(tolxb75)]
#[test]
fn a_carry_journaled_by_the_handler_this_decider_replaces_reads_as_it_was() {
    let journaled = serde_json::json!({
        "state": "Running", "run_id": "r1", "name": "n", "started_at": 7, "red": 0,
        "red_why": null, "red_since": null, "head": "h", "swept_head": "h",
        "watch": {"held": [], "published": {}}, "wanted": "p", "sweeping": "p", "rev": 12
    });
    let carry: Carry = serde_json::from_value(journaled).unwrap();
    assert_eq!(
        (carry.state, carry.started_at, carry.wanted.as_deref()),
        (Phase::Running, Some(7), Some("p"))
    );
    let old: Carry = serde_json::from_str(
        r#"{"state":"Idle","run_id":null,"name":null,"started_at":null,"red":0,"red_why":null}"#,
    )
    .unwrap();
    assert_eq!(old, Carry::default());
}
