use runtime::event::EventKind;
use runtime::taskrig::TaskRig;
use spira_runtime::tasks::a::kit;
use spira_runtime::watchers::readiness_dependents::*;

fn registration() -> runtime::Registration {
    ReadinessDependents {
        interval_ms: 60_000,
    }
    .registration()
}

fn through_revision_41() -> TaskRig {
    let mut r = TaskRig::new(1, registration())
        .unwrap()
        .double(LOOK, |_| Ok(r#"{"through":41,"keys":["sp-a"]}"#.into()))
        .double(RUN, |_| Ok(r#"{"through":41,"changed":1}"#.into()));
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    r.clock.advance(1);
    r
}

#[test_id(tszbefh)]
#[test]
fn the_carry_is_kept_as_rows_and_not_as_one_whole_row() {
    let rows = kit::assert_kept_as_rows(&through_revision_41(), NAME);
    assert!(rows.iter().any(|k| k == "through"), "{rows:?}");
}

#[test_id(te6q5lm)]
#[test]
fn a_boot_asks_for_the_changes_after_the_revision_it_had_reached() {
    kit::assert_boot_matches_an_unstopped_run(
        through_revision_41,
        registration,
        STREAM,
        EventKind::new(TICK, ""),
    );
}

#[test_id(tsi1t9m)]
#[test]
fn an_idle_look_journals_nothing() {
    let mut r = TaskRig::new(1, registration())
        .unwrap()
        .double(LOOK, |_| Ok(r#"{"through":41,"keys":[]}"#.into()));
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    runtime::taskrig::assert_silent_tick(&mut r, STREAM);
}

#[test_id(twwwfdv)]
#[test]
fn changed_keys_ask_for_one_run_and_its_success_moves_the_revision() {
    let mut r = TaskRig::new(1, registration())
        .unwrap()
        .double(LOOK, |_| {
            Ok(r#"{"through":42,"keys":["sp-a","sp-b"]}"#.into())
        })
        .double(RUN, |_| Ok(r#"{"through":42,"changed":2}"#.into()));
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    r.clock.advance(1);
    let runs: Vec<_> = r.requested().iter().filter(|q| q.name == RUN).collect();
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert!(
        runs[0].journaled && runs[0].input.contains("sp-a") && runs[0].input.contains("sp-b"),
        "{:?}",
        runs[0]
    );
    let states: Vec<_> = r
        .journaled()
        .into_iter()
        .filter(|e| e.kind.tag == STATE)
        .collect();
    assert_eq!(states.len(), 1, "{states:?}");
    assert_eq!(states[0].kind.body, r#"{"through":42}"#);
}

fn states(r: &TaskRig) -> Vec<String> {
    r.journaled()
        .into_iter()
        .filter(|e| e.kind.tag == STATE)
        .map(|e| e.kind.body)
        .collect()
}

#[test_id(tl1qy2q)]
#[test]
fn a_head_moved_by_other_writers_journals_the_baseline_once_and_advances_the_cursor_without_journaling_it(
) {
    let head = std::sync::atomic::AtomicU64::new(100);
    let mut r = TaskRig::new(1, registration())
        .unwrap()
        .double(LOOK, move |_| {
            Ok(format!(
                r#"{{"through":{},"keys":[]}}"#,
                head.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            ))
        });
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    for _ in 1..40 {
        r.advance(60_000).unwrap();
    }
    assert_eq!(states(&r), [r#"{"through":100}"#]);
    let asked: Vec<Option<u64>> = r
        .requested()
        .iter()
        .filter(|q| q.name == LOOK)
        .map(|q| serde_json::from_str::<Pass>(&q.input).unwrap().through)
        .collect();
    let expected: Vec<Option<u64>> = std::iter::once(None).chain((100..139).map(Some)).collect();
    assert_eq!(asked, expected);
}

#[test_id(t4yrx6a)]
#[test]
fn a_run_that_judged_a_record_journals_the_cursor_once_carrying_its_revision() {
    let looks = std::sync::atomic::AtomicU64::new(0);
    let mut r = TaskRig::new(1, registration())
        .unwrap()
        .double(LOOK, move |_| {
            Ok(
                match looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                    0 => r#"{"through":41,"keys":[]}"#.into(),
                    1 => r#"{"through":45,"keys":["sp-a"]}"#.into(),
                    _ => r#"{"through":45,"keys":[]}"#.into(),
                },
            )
        })
        .double(RUN, |_| Ok(r#"{"through":45,"changed":1}"#.into()));
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    for _ in 0..3 {
        r.advance(60_000).unwrap();
    }
    assert_eq!(states(&r), [r#"{"through":41}"#, r#"{"through":45}"#]);
}

fn last_asked(r: &TaskRig) -> Option<u64> {
    let look = r.requested().iter().rfind(|q| q.name == LOOK).unwrap();
    serde_json::from_str::<Pass>(&look.input).unwrap().through
}

fn restarted_after_idle_looks(mut r: TaskRig) -> Option<u64> {
    r.advance(10 * 60_000).unwrap();
    r.reopen(registration()).unwrap();
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    last_asked(&r)
}

#[test_id(tel3p8o)]
#[test]
fn a_restart_looks_from_the_journaled_cursor_not_the_one_idle_looks_advanced() {
    let head = std::sync::atomic::AtomicU64::new(41);
    let mut r = TaskRig::new(1, registration())
        .unwrap()
        .double(LOOK, move |_| {
            let n = head.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let keys = if n == 41 { r#"["sp-a"]"# } else { "[]" };
            Ok(format!(r#"{{"through":{n},"keys":{keys}}}"#))
        })
        .double(RUN, |_| Ok(r#"{"through":41,"changed":1}"#.into()));
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    assert_eq!(restarted_after_idle_looks(r), Some(41));
}

#[test_id(tkbur6u)]
#[test]
fn a_restart_before_any_judging_pass_looks_from_the_journaled_baseline() {
    let mut r = TaskRig::new(1, registration())
        .unwrap()
        .double(LOOK, |_| Ok(r#"{"through":41,"keys":[]}"#.into()));
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    assert_eq!(restarted_after_idle_looks(r), Some(41));
}

#[test_id(tmw6d69)]
#[test]
fn a_restart_after_a_failed_run_judges_the_changes_it_missed() {
    let looks = std::sync::atomic::AtomicU64::new(0);
    let mut r = TaskRig::new(1, registration())
        .unwrap()
        .double(LOOK, move |_| {
            Ok(
                match looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                    0 => r#"{"through":41,"keys":[]}"#.into(),
                    _ => r#"{"through":45,"keys":["sp-a"]}"#.into(),
                },
            )
        })
        .double(RUN, |_| Err("store down".into()));
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    r.advance(60_000).unwrap();
    let before = r.requested().len();
    r.reopen(registration()).unwrap();
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    let after = &r.requested()[before..];
    let look = after.iter().find(|q| q.name == LOOK).unwrap();
    assert_eq!(
        serde_json::from_str::<Pass>(&look.input).unwrap().through,
        Some(41)
    );
    assert!(after.iter().any(|q| q.name == RUN), "{after:?}");
}
