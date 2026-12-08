//! T1–T6 for `watch.perf` (contract `wiki/projects/spira/designs/tasks/watch-perf.md`). The
//! behaviour tests are red until the task is ported: the stub's `decide` panics, the rig
//! quarantines the stream, and `assert_healthy` turns the quarantine into the failure.

use std::sync::{Arc, Mutex};

use super::published;
use runtime::taskrig::{effects_runnable, TaskRig};
use spira_runtime::tasks::d::acceptance as acc;
use spira_runtime::tasks::d::watch_perf::*;
use spira_runtime::watchers::WATCH_PUBLISH;

const MIN: u64 = 60_000;

fn config() -> Config {
    Config {
        budget_ms: 500,
        interval_secs: 300,
        remind_secs: 3600,
        run: "r".into(),
    }
}

fn timing(name: &str, millis: u64) -> Timing {
    Timing {
        name: name.into(),
        micros: millis * 1000,
        millis,
        phases: None,
        error: None,
        timed_out_ms: None,
    }
}

/// The six probes of `spira/perf-probes`, every one inside the 500 ms budget.
fn idle() -> Snapshot {
    let timings = [
        "lc-list",
        "lc-show",
        "lc-ops-view",
        "work-list",
        "claim-check",
        "lc-ready",
    ]
    .iter()
    .map(|n| timing(n, 40))
    .collect();
    Snapshot {
        timings,
        callers: [("concierge".to_string(), 10), ("sentinel".to_string(), 5)].into(),
    }
}

fn slow(name: &str, millis: u64) -> Snapshot {
    let mut s = idle();
    s.timings
        .iter_mut()
        .filter(|t| t.name == name)
        .for_each(|t| *t = timing(name, millis));
    s
}

type World = Arc<Mutex<Snapshot>>;

fn rig(seed: u64, world: World) -> TaskRig {
    let (_, stream, kind) = WatchPerf::boot();
    let mut r = TaskRig::new(seed, WatchPerf::new(config()).registration())
        .unwrap()
        .double(OBSERVE, move |_| {
            Ok(serde_json::to_string(&*world.lock().unwrap()).unwrap())
        })
        .double(LOG, |l| Ok(l.into()))
        .double(SLOW_SAMPLE, |l| Ok(l.into()))
        .double(METRICS, |_| Ok("{}".into()))
        .double(WATCH_PUBLISH, |l| Ok(l.into()));
    r.tick(stream, kind).unwrap();
    acc::assert_healthy(&r, STREAM);
    r
}

fn said(r: &TaskRig) -> Vec<String> {
    r.requested()
        .iter()
        .filter(|q| q.name == LOG)
        .map(|q| q.input.clone())
        .collect()
}

fn carry(r: &TaskRig) -> Carry {
    r.journaled()
        .iter()
        .rev()
        .find(|e| e.kind.tag == STATE)
        .map(|e| serde_json::from_str(&e.kind.body).unwrap())
        .unwrap_or_default()
}

#[test_id(tffzych)]
#[test]
fn t1_the_row_is_registered_and_its_boot_arms_the_five_minute_tick() {
    let row = acc::row(NAME);
    assert_eq!(
        (row.stream(), row.effects, row.keys.concat()),
        (STREAM, EFFECTS, KEYS.to_vec())
    );
    let s = acc::pinned_settings(&[]).expect("settings from the complete fixture");
    assert_eq!((row.cadence_ms)(&s), CADENCE_MS);
    assert_eq!(
        Config::pinned().map(|_| ()),
        Ok(()),
        "every key resolves through the config door"
    );
    let mut r = TaskRig::new(1, (row.build)(&s)).unwrap();
    let (_, stream, kind) = (row.boot)();
    r.tick(stream, kind).unwrap();
    assert_eq!(r.engine().next_timer_at(), Some(CADENCE_MS));
    assert_eq!(
        r.requested()
            .iter()
            .map(|q| q.name.as_str())
            .collect::<Vec<_>>(),
        [OBSERVE]
    );
}

fn states(r: &TaskRig) -> usize {
    r.journaled().iter().filter(|e| e.kind.tag == STATE).count()
}

fn pushes(r: &TaskRig) -> usize {
    r.requested().iter().filter(|q| q.name == METRICS).count()
}

fn rising(world: &World) {
    world
        .lock()
        .unwrap()
        .callers
        .values_mut()
        .for_each(|n| *n += 7);
}

/// The contract's silence: the probe and one metrics push, with nothing journaled and no row written.
#[test_id(tx1u23x)]
#[test]
fn t2_an_idle_pass_pushes_metrics_journals_nothing_and_says_nothing() {
    let mut r = rig(1, Arc::new(Mutex::new(idle())));
    let (journal, rows, asked) = (r.journaled().len(), r.journal.state(), r.requested().len());
    r.advance(CADENCE_MS).unwrap();
    acc::assert_healthy(&r, STREAM);
    let names: Vec<&str> = r.requested()[asked..]
        .iter()
        .map(|q| q.name.as_str())
        .collect();
    assert_eq!(names, [OBSERVE, METRICS]);
    assert_eq!(r.journaled()[journal..], []);
    assert_eq!(r.journal.state(), rows);
    assert!(said(&r).is_empty());
}

#[test_id(tuzc7cq)]
#[test]
fn twelve_idle_passes_with_rising_caller_counts_journal_no_state_after_the_first_and_each_pushes_metrics(
) {
    let world = Arc::new(Mutex::new(idle()));
    let mut r = rig(1, world.clone());
    let (after_first, rows) = (states(&r), r.journal.state());
    for pass in 2..=12 {
        rising(&world);
        r.advance(CADENCE_MS).unwrap();
        assert_eq!(pushes(&r), pass, "every pass pushes");
    }
    acc::assert_healthy(&r, STREAM);
    assert_eq!(states(&r), after_first);
    assert_eq!(r.journal.state(), rows);
}

/// The callers are rated against the sample of the pass before, which only memory holds.
#[test_id(tanffy3)]
#[test]
fn a_pass_that_opens_an_alarm_journals_its_state_once_and_a_held_one_journals_none() {
    let world = Arc::new(Mutex::new(idle()));
    let mut r = rig(1, world.clone());
    rising(&world);
    r.advance(CADENCE_MS).unwrap();
    let before = states(&r);
    let callers = world.lock().unwrap().callers.clone();
    *world.lock().unwrap() = Snapshot {
        callers,
        ..slow("lc-list", 900)
    };
    rising(&world);
    r.advance(CADENCE_MS).unwrap();
    assert_eq!(said(&r), ["PERF SLOW lc-list 900ms (limit 500ms) phases unreported; top callers: concierge=1.4/min, sentinel=1.4/min"]);
    assert_eq!(states(&r), before + 1);
    rising(&world);
    r.advance(CADENCE_MS).unwrap();
    acc::assert_healthy(&r, STREAM);
    assert_eq!((said(&r).len(), states(&r)), (1, before + 1));
}

#[test_id(tmoovo8)]
#[test]
fn t3_an_alarm_is_printed_reminded_after_the_window_and_forgotten_when_it_clears() {
    let world = Arc::new(Mutex::new(slow("lc-list", 900)));
    let mut r = rig(1, world.clone());
    assert_eq!(said(&r).len(), 1, "absent → printed(now)");
    assert_eq!(carry(&r).alarms.get("PERF SLOW lc-list"), Some(&0));
    r.advance(30 * MIN).unwrap();
    assert_eq!(
        said(&r).len(),
        1,
        "a reminder inside the remind window is refused"
    );
    r.advance(31 * MIN).unwrap();
    acc::assert_healthy(&r, STREAM);
    assert_eq!(
        said(&r).len(),
        2,
        "printed → reminded once the window has passed"
    );
    *world.lock().unwrap() = idle();
    r.advance(CADENCE_MS).unwrap();
    assert!(
        !carry(&r).alarms.contains_key("PERF SLOW lc-list"),
        "printed → forgotten when it clears"
    );
}

#[test_id(tskhdj7)]
#[test]
fn t4_every_effect_has_a_runner_and_a_double_and_the_module_spawns_nothing() {
    assert_eq!(acc::launcher(&acc::module_source("d/watch_perf.rs")), None);
    let real: Vec<&str> = spira_runtime::tasks::routes().keys().copied().collect();
    let names = sim::doubles::service().names();
    let sim: Vec<&str> = names.iter().map(String::as_str).collect();
    assert!(
        !real.contains(&"watch.perf.bogus") && !sim.contains(&"watch.perf.bogus"),
        "a planted watch.perf.bogus is refused"
    );
    assert_eq!(effects_runnable(EFFECTS, &real, &sim), Ok(()));
}

/// `perf-watch/src/lib.rs` `alarms` on the same timings.
#[test_id(t2e3szg)]
#[test]
fn t5_the_lines_are_the_ones_perf_watch_wrote() {
    let r = rig(1, Arc::new(Mutex::new(slow("lc-list", 900))));
    assert_eq!(
        said(&r),
        ["PERF SLOW lc-list 900ms (limit 500ms) phases unreported; top callers: unknown"]
    );
    let mut unrunnable = idle();
    unrunnable.timings[1].error = Some("exit status: 1".into());
    let r = rig(1, Arc::new(Mutex::new(unrunnable)));
    assert_eq!(
        said(&r),
        ["PERF UNRUNNABLE lc-show: exit status: 1 (after 40ms; phases unreported)"]
    );
    let logged: Vec<&str> = r
        .requested()
        .iter()
        .filter(|q| q.name == LOG)
        .map(|q| q.input.as_str())
        .collect();
    assert_eq!(
        logged,
        ["PERF UNRUNNABLE lc-show: exit status: 1 (after 40ms; phases unreported)"],
        "the log carries the bare alarm"
    );
}

#[test_id(td41rgu)]
#[test]
fn a_slow_probe_held_across_three_passes_is_set_once_and_cleared_once_and_probes_are_distinct_subjects(
) {
    let mut two = slow("lc-list", 900);
    two.timings
        .iter_mut()
        .filter(|t| t.name == "lc-show")
        .for_each(|t| *t = timing("lc-show", 700));
    let world = Arc::new(Mutex::new(two));
    let mut r = rig(1, world.clone());
    for millis in [950, 990] {
        world.lock().unwrap().timings[0] = timing("lc-list", millis);
        r.advance(CADENCE_MS).unwrap();
    }
    let held = published(&r);
    let [set] = held.as_slice() else {
        panic!("one set: {held:?}")
    };
    assert_eq!(
        (
            set.prefix.clone(),
            set.set.keys().map(String::as_str).collect::<Vec<_>>(),
            set.clear.len()
        ),
        (format!("watch/{ROW}"), vec!["lc-list", "lc-show"], 0)
    );
    assert_eq!(
        set.set["lc-list"].text,
        "PERF SLOW lc-list 900ms (limit 500ms) phases unreported; top callers: unknown"
    );
    assert_eq!(set.set["lc-list"].level, "P2");

    *world.lock().unwrap() = slow("lc-show", 700);
    r.advance(CADENCE_MS).unwrap();
    r.advance(CADENCE_MS).unwrap();
    let all = published(&r);
    assert_eq!(all.len(), 2, "{all:?}");
    assert_eq!(
        (all[1].set.len(), all[1].clear.clone()),
        (0, vec!["lc-list".to_string()])
    );
    acc::assert_healthy(&r, STREAM);
}

#[test_id(tzrq160)]
#[test]
fn a_reminder_says_the_value_again_and_keeps_when_the_alarm_began() {
    let world = Arc::new(Mutex::new(slow("lc-list", 900)));
    let mut r = rig(1, world.clone());
    *world.lock().unwrap() = slow("lc-list", 950);
    r.advance(61 * MIN).unwrap();
    let held = published(&r);
    assert_eq!(held.len(), 2, "{held:?}");
    let again = &held[1].set["lc-list"];
    assert!(again.text.contains("950ms"), "{again:?}");
    assert_eq!(again.since, held[0].set["lc-list"].since);
}

/// A cut probe measured nothing, so it is no recovery: the first cut says nothing at all.
#[test_id(ti2smw1)]
#[test]
fn a_slow_probe_that_is_then_cut_stays_held_from_when_it_began() {
    let world = Arc::new(Mutex::new(slow("lc-list", 900)));
    let mut r = rig(1, world.clone());
    let mut cut = idle();
    cut.timings[0] = Timing {
        error: Some("deadline".into()),
        timed_out_ms: Some(5000),
        ..timing("lc-list", 5000)
    };
    *world.lock().unwrap() = cut;
    r.advance(CADENCE_MS).unwrap();
    assert_eq!(
        published(&r).len(),
        1,
        "the first cut clears nothing and sets nothing"
    );
    r.advance(CADENCE_MS).unwrap();
    let held = published(&r);
    assert!(held.iter().all(|c| c.clear.is_empty()), "{held:?}");
    let [first, second] = held.as_slice() else {
        panic!("the second cut changes the text: {held:?}")
    };
    assert!(
        second.set["lc-list"]
            .text
            .starts_with("PERF TIMEOUT lc-list"),
        "{second:?}"
    );
    assert_eq!(second.set["lc-list"].since, first.set["lc-list"].since);
}

fn standing_alarm() -> TaskRig {
    let mut r = rig(1, Arc::new(Mutex::new(slow("lc-list", 900))));
    r.advance(CADENCE_MS).unwrap();
    r
}

#[test_id(t62vqx5)]
#[test]
fn the_carry_is_kept_as_rows_and_not_as_one_whole_row() {
    let rows = spira_runtime::tasks::a::kit::assert_kept_as_rows(&standing_alarm(), NAME);
    assert!(
        rows.iter().any(|k| k == "last_pass") && rows.iter().any(|k| k.starts_with("alarms/")),
        "{rows:?}"
    );
    assert!(!rows.iter().any(|k| k == "record"), "{rows:?}");
}

#[test_id(tiu14cq)]
#[test]
fn a_boot_repeats_no_side_effect_and_misses_none() {
    // One pass, which opened the alarm: the store holds all that memory does. A later quiet pass
    // would be remembered only, and the restarted runtime rightly runs it again.
    let opened = || rig(1, Arc::new(Mutex::new(slow("lc-list", 900))));
    spira_runtime::tasks::a::kit::assert_boot_matches_an_unstopped_run(
        opened,
        || WatchPerf::new(config()).registration(),
        STREAM,
        WatchPerf::boot().2,
    );
}

#[test_id(txo61vr)]
#[test]
fn a_restart_with_a_standing_alarm_does_not_print_it_again_before_the_remind_window() {
    let mut r = standing_alarm();
    let journaled = states(&r);
    r.reopen(WatchPerf::new(config()).registration()).unwrap();
    r.tick(STREAM, WatchPerf::boot().2).unwrap();
    r.advance(50 * MIN).unwrap();
    acc::assert_healthy(&r, STREAM);
    assert_eq!((said(&r).len(), states(&r)), (1, journaled));
    r.advance(11 * MIN).unwrap();
    assert_eq!(
        said(&r).len(),
        2,
        "the restarted runtime still reminds once the window has passed"
    );
}

/// A reminder in the same words moves only when the alarm was printed.
#[test_id(t41dl20)]
#[test]
fn a_restart_after_a_reminder_does_not_remind_again_inside_the_new_window() {
    let mut r = rig(1, Arc::new(Mutex::new(slow("lc-list", 900))));
    r.advance(60 * MIN).unwrap();
    assert_eq!(
        (said(&r).len(), states(&r)),
        (2, 2),
        "opened and reminded, each journaled once"
    );
    r.reopen(WatchPerf::new(config()).registration()).unwrap();
    r.tick(STREAM, WatchPerf::boot().2).unwrap();
    r.advance(50 * MIN).unwrap();
    acc::assert_healthy(&r, STREAM);
    assert_eq!(said(&r).len(), 2);
}

#[test_id(trar5px)]
#[test]
fn a_probe_cut_before_and_after_a_restart_is_paged_on_the_first_pass_after_it() {
    let world = Arc::new(Mutex::new(idle()));
    let mut r = rig(1, world.clone());
    world.lock().unwrap().timings[0] = Timing {
        error: Some("deadline".into()),
        timed_out_ms: Some(5000),
        ..timing("lc-list", 5000)
    };
    r.advance(CADENCE_MS).unwrap();
    assert_eq!(
        (said(&r).len(), states(&r)),
        (0, 1),
        "the first cut pages nothing and is journaled"
    );
    r.reopen(WatchPerf::new(config()).registration()).unwrap();
    r.advance(CADENCE_MS).unwrap();
    r.tick(STREAM, WatchPerf::boot().2).unwrap();
    acc::assert_healthy(&r, STREAM);
    let lines = said(&r);
    assert!(
        matches!(lines.as_slice(), [l] if l.starts_with("PERF TIMEOUT lc-list")),
        "{lines:?}"
    );
}
