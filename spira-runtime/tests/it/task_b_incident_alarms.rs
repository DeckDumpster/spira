//! T1–T6 for `incident.alarms`: the fixtures carry the store's real `section snapshot`
//! (parsed sections), which is what the crate's alarms pass reads.

use std::collections::BTreeMap;

use incident::alarms_pass::{self as ap, AttemptReading};
use runtime::taskrig::TaskRig;
use spira_runtime::tasks::b::incident_alarms::{
    self as task, Carry, Floor, IncidentAlarms as H, Snapshot,
};
use spira_runtime::tasks::b::kit::{names, testing as t, Input};

const SET: &[(&str, &str)] = &[(task::CADENCE_KEY, "60")];
const FLOOR_BINDING: &str = "BelowFloor";
const MIN: u64 = 60_000;
const NOW: u64 = 10 * MIN;

fn rfc(ms: u64) -> String {
    reconciler_engine::clock::iso_of(ms / 1000)
}

/// A probe section at `now_ms` with the page-on-raise condition `Wedged` open.
fn wedged(now_ms: u64) -> serde_json::Value {
    serde_json::json!({ "section": {
        "apiVersion": "spira/v1", "kind": "Probe", "metadata": { "name": "b", "owner": "probe", "observedAt": rfc(now_ms) },
        "status": { "observedGeneration": 0, "conditions": [{ "type": "Wedged", "status": "True", "reason": "test", "lastTransitionTime": rfc(now_ms) }] },
    }, "freshness": { "state": "Fresh" } })
}

/// The Alarms section as the pass at `now_ms` would publish it, fresh, so a pass that reads it
/// back finds its status unchanged.
fn alarms_section(now_ms: u64) -> serde_json::Value {
    let (status, _) = ap::status_of(None, &AttemptReading::default(), now_ms / 1000);
    let mut body = ap::section_body(&status, now_ms / 1000);
    body["metadata"]["resourceVersion"] = serde_json::json!("7");
    serde_json::json!({ "section": body, "freshness": { "state": "Fresh" } })
}

fn lifecycle_below_floor(now_ms: u64) -> serde_json::Value {
    serde_json::json!({ "section": {
        "apiVersion": "spira/v1", "kind": "Lifecycle", "metadata": { "name": "all", "owner": "spira-lc", "observedAt": rfc(now_ms) },
        "status": { "observedGeneration": 0, "conditions": [{ "type": "BelowFloor", "status": "True", "reason": "rate below floor", "lastTransitionTime": rfc(now_ms) }] },
    }, "freshness": { "state": "Fresh" } })
}

/// Nothing to page, the Alarms section
/// published as this pass would publish it.
fn idle(now: u64) -> Snapshot {
    Snapshot {
        section_snapshot: serde_json::json!({ "sections": [alarms_section(now)] }),
        ..Snapshot::default()
    }
}

fn idle_carry() -> Carry {
    Carry::default()
}

fn json(s: &Snapshot) -> String {
    serde_json::to_string(s).unwrap()
}

#[test_id(t8h78bh)]
#[test]
fn t1_registered_boots_with_no_period_and_wakes_on_its_reads_its_file_and_its_republish_deadline() {
    let (s, row) = registered(std::path::Path::new("run-fixture"));
    let wake = spira_runtime::wake(row, &s);
    assert_eq!(
        (wake.period_ms, wake.backstop_ms, wake.min_gap_ms),
        (None, None, MIN)
    );
    assert_eq!(wake.reads, ["telemetry/sections/"]);
    assert_eq!(
        wake.files,
        [tsd::family_path(&s.world.run_dir, "alarm-attempt")]
    );
    let mut rig = rig_of(&s, row).double(task::OBSERVE, |_| Ok(json(&idle(0))));
    boot(&mut rig);
    assert_eq!(
        rig.engine().next_timer_at().filter(|at| *at <= MIN),
        Some(MIN),
        "the engine's sweep"
    );
    rig.advance(300_000).unwrap();
    assert_eq!(
        observed_at(&rig),
        [0],
        "nothing is owed before the section's target latency"
    );
    rig.advance(1_000).unwrap();
    assert_eq!(observed_at(&rig), [0, 301_000]);
}

/// The row as the service registers it, its cadence key pinned and its run directory `run`.
fn registered(
    run: &std::path::Path,
) -> (
    spira_runtime::settings::Settings,
    &'static spira_runtime::tasks::Task,
) {
    let mut s = spira_runtime::settings::fixture();
    s.task_config.insert(task::CADENCE_KEY.into(), "60".into());
    s.world.run_dir = run.to_path_buf();
    (
        s,
        spira_runtime::tasks::all()
            .find(|t| t.name == task::NAME)
            .unwrap(),
    )
}

fn rig_of(s: &spira_runtime::settings::Settings, row: &spira_runtime::tasks::Task) -> TaskRig {
    TaskRig::new(1, spira_runtime::waking(row, s, (row.build)(s)))
        .unwrap()
        .with_sweep()
}

fn boot(rig: &mut TaskRig) {
    let (_, stream, kind) = H::boot();
    rig.tick(stream, kind).unwrap();
}

fn observed_at(rig: &TaskRig) -> Vec<u64> {
    rig.requested()
        .iter()
        .filter(|q| q.name == task::OBSERVE)
        .map(|q| q.at)
        .collect()
}

type Held = std::sync::Arc<std::sync::Mutex<(Option<serde_json::Value>, usize)>>;

/// A snapshot of the Alarms section as the store holds it, plus `also`.
fn holding(
    held: &Held,
    attempts: AttemptReading,
    also: Vec<serde_json::Value>,
) -> Result<String, String> {
    let sections: Vec<serde_json::Value> = held
        .lock()
        .unwrap()
        .0
        .iter()
        .map(|s| serde_json::json!({ "section": s, "freshness": { "state": "Fresh" } }))
        .chain(also)
        .collect();
    serde_json::to_string(&Snapshot {
        section_snapshot: serde_json::json!({ "sections": sections }),
        attempts,
    })
    .map_err(|e| e.to_string())
}

fn fresh_store() -> Held {
    std::sync::Arc::new(std::sync::Mutex::new((
        Some(alarms_section(0)["section"].clone()),
        0,
    )))
}

#[test_id(tkh5zkl)]
#[test]
fn an_idle_hour_observes_only_at_the_sections_republish_deadline() {
    let (s, row) = registered(std::path::Path::new("run-fixture"));
    let held = fresh_store();
    let seen = held.clone();
    let mut rig = rig_of(&s, row)
        .double(task::OBSERVE, move |_| {
            holding(&seen, AttemptReading::default(), vec![])
        })
        .double(task::PUBLISH, store_that_hears(held.clone()));
    boot(&mut rig);
    rig.advance(60 * MIN).unwrap();
    assert_eq!(
        observed_at(&rig),
        (0..12u64).map(|n| n * 301_000).collect::<Vec<_>>()
    );
    assert_eq!(
        held.lock().unwrap().1,
        11,
        "each deadline republishes the section"
    );
}

#[test_id(t242zwj)]
#[test]
fn a_failed_attempt_appended_to_the_record_wakes_the_row_and_its_page_decision_runs() {
    let run = testkit::TempDir::new("incident-alarms-attempt");
    let (s, row) = registered(run.path());
    let (held, dir) = (fresh_store(), run.path().to_path_buf());
    let seen = held.clone();
    let observe = move |_: &str| {
        let attempts = tsd::alarm::read(&dir);
        let raised = if attempts.is_empty() {
            vec![]
        } else {
            vec![wedged(0)]
        };
        holding(&seen, AttemptReading::of(&attempts, 0), raised)
    };
    let mut rig = rig_of(&s, row)
        .double(task::OBSERVE, observe)
        .double(task::PUBLISH, store_that_hears(held.clone()))
        .double(task::PAGE, |_| Ok("sp-ask".into()));
    boot(&mut rig);
    rig.advance(2 * MIN).unwrap();
    assert_eq!(observed_at(&rig), [0]);
    let failed = tsd::alarm::Attempt {
        at: 0,
        caller: "t".into(),
        kind: "page".into(),
        reference: "page:x".into(),
        outcome: tsd::alarm::Outcome::Failed {
            reason: "down".into(),
        },
        message: None,
    };
    failed.write(run.path(), "host").unwrap();
    rig.deliver_files(&[&tsd::family_path(run.path(), "alarm-attempt")
        .display()
        .to_string()])
        .unwrap();
    assert_eq!(observed_at(&rig), [0, 2 * MIN]);
    assert_eq!(
        rig.requested()
            .iter()
            .filter(|q| q.name == task::PAGE)
            .count(),
        1
    );
    assert_eq!(
        held.lock().unwrap().0.as_ref().unwrap()["status"]["undelivered"][0]["reference"],
        "page:x"
    );
}

/// Fails call number `n` (from 0) and no other.
fn fails_once(n: usize) -> impl Fn() -> Result<(), String> + Send + Sync {
    let calls = std::sync::atomic::AtomicUsize::new(0);
    move || {
        if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == n {
            Err("store down".into())
        } else {
            Ok(())
        }
    }
}

#[test_id(tes89um)]
#[test]
fn a_failed_observe_or_publish_at_the_deadline_is_asked_again_a_cadence_later() {
    let (s, row) = registered(std::path::Path::new("run-fixture"));
    let cases = [
        ("the observe", 1, usize::MAX, 1),
        ("the first publish", usize::MAX, 0, 1),
        ("a quiet republish", usize::MAX, 1, 2),
    ];
    for (failing, observe_fails, publish_fails, deadline) in cases {
        let held = fresh_store();
        let (seen, hears, observe_gate, publish_gate) = (
            held.clone(),
            store_that_hears(held.clone()),
            fails_once(observe_fails),
            fails_once(publish_fails),
        );
        let mut rig = rig_of(&s, row)
            .double(task::OBSERVE, move |_| {
                observe_gate().and_then(|()| holding(&seen, AttemptReading::default(), vec![]))
            })
            .double(task::PUBLISH, move |input| {
                publish_gate().and_then(|()| hears(input))
            });
        boot(&mut rig);
        rig.advance(deadline * 301_000 + MIN).unwrap();
        assert_eq!(
            held.lock().unwrap().1,
            deadline as usize,
            "{failing}: the section is republished a cadence after the failure"
        );
    }
}

#[test_id(tg4sor9)]
#[test]
fn t2_a_fresh_quiet_world_is_the_probe_alone() {
    let h = t::handler::<H>(SET);
    let (next, acts) =
        task::decide(&h.cfg, &idle_carry(), &Input::Observed(idle(NOW)), NOW).unwrap();
    assert!(
        acts.is_empty() && next == idle_carry(),
        "idle: {acts:?} {next:?}"
    );
    t::t2_silent::<H>(SET, &json(&idle(0)));
}

#[test_id(t4f53y5)]
#[test]
fn t3_floors_move_and_a_second_floor_ask_is_refused() {
    let h = t::handler::<H>(SET);
    let asked = Carry {
        floors: BTreeMap::from([(FLOOR_BINDING.to_string(), Floor::Asked)]),
        ..idle_carry()
    };
    let below = below_floor(NOW);
    let refused = task::decide(
        &h.cfg,
        &asked,
        &Input::Outcome {
            effect: task::FLOOR_ASK.into(),
            ok: true,
            body: format!("{FLOOR_BINDING}\tsp-ask"),
        },
        NOW,
    )
    .unwrap_err();
    assert!(
        refused.contains("asked") && refused.contains(FLOOR_BINDING),
        "a second floor ask for the binding is refused naming the state: {refused}"
    );
    let (_, acts) = task::decide(&h.cfg, &asked, &Input::Observed(below.clone()), NOW).unwrap();
    assert!(
        !names(&acts).contains(&task::FLOOR_ASK),
        "a standing floor is asked once: {acts:?}"
    );
    let (c, acts) = task::decide(&h.cfg, &idle_carry(), &Input::Observed(below), NOW).unwrap();
    assert_eq!(
        (
            c.floors.get(FLOOR_BINDING),
            names(&acts).contains(&task::FLOOR_ASK)
        ),
        (Some(&Floor::Asking), true),
        "below the floor, the binding is asked"
    );
    let (c, _) = task::decide(
        &h.cfg,
        &c,
        &Input::Outcome {
            effect: task::FLOOR_ASK.into(),
            ok: true,
            body: format!("{FLOOR_BINDING}\tsp-ask"),
        },
        NOW,
    )
    .unwrap();
    assert_eq!(
        (
            c.floors.get(FLOOR_BINDING),
            c.floor_asks.get(FLOOR_BINDING).map(String::as_str)
        ),
        (Some(&Floor::Asked), Some("sp-ask"))
    );
    let (c, _) = task::decide(&h.cfg, &c, &Input::Observed(idle(NOW + MIN)), NOW + MIN).unwrap();
    assert!(c.floors.is_empty(), "a cleared floor drops its row");
}

#[test_id(tg24l6y)]
#[test]
fn t4_its_effects_are_runnable_and_the_module_spawns_nothing() {
    let sim = sim::doubles::service().names();
    t::t4_runnable::<H>(
        include_str!("../../src/tasks/b/incident_alarms.rs"),
        &sim.iter().map(String::as_str).collect::<Vec<_>>(),
    );
}

#[test_id(tqyh2q5)]
#[test]
fn t5_a_raised_page_on_raise_condition_pages_once_per_raise() {
    let h = t::handler::<H>(SET);
    let raised = Snapshot {
        section_snapshot: serde_json::json!({ "sections": [alarms_section(NOW), wedged(NOW)] }),
        ..idle(NOW)
    };
    let (c, acts) =
        task::decide(&h.cfg, &idle_carry(), &Input::Observed(raised.clone()), NOW).unwrap();
    assert_eq!(names(&acts), [task::PAGE]);
    assert!(
        c.pages.iter().any(|p| p.section.contains("Probe")),
        "{:?}",
        c.pages
    );
    let (_, again) = task::decide(&h.cfg, &c, &Input::Observed(raised), NOW + MIN).unwrap();
    assert!(
        !names(&again).contains(&task::PAGE),
        "one page per raise: {again:?}"
    );
}

#[test_id(tb7l4b2)]
#[test]
fn the_carry_is_kept_as_rows_and_not_as_one_whole_row() {
    let rig = t::rig::<H>(1, SET, &json(&below_floor(0)));
    let rows = spira_runtime::tasks::a::kit::assert_kept_as_rows(&rig, task::NAME);
    assert!(rows.iter().any(|k| k == "pages"), "{rows:?}");
}

#[test_id(t4160o1)]
#[test]
fn a_boot_does_not_page_a_raise_again() {
    let paged = json(&Snapshot {
        section_snapshot: serde_json::json!({ "sections": [alarms_section(0), wedged(0)] }),
        ..idle(0)
    });
    t::assert_boot_matches_an_unstopped_run::<H>(SET, vec![paged.clone(), paged], |_| {});
}

fn below_floor(now: u64) -> Snapshot {
    Snapshot {
        section_snapshot: serde_json::json!({ "sections": [alarms_section(now), lifecycle_below_floor(now)] }),
        ..idle(now)
    }
}

#[test_id(tuqufw0)]
#[test]
fn a_floor_ask_lost_at_a_restart_is_asked_again() {
    let observed = json(&below_floor(0));
    let mut rig = runtime::taskrig::TaskRig::new(1, t::handler::<H>(SET).registration())
        .unwrap()
        .hanging(task::FLOOR_ASK)
        .double(task::OBSERVE, move |_| Ok(observed.clone()));
    let (_, stream, kind) = H::boot();
    rig.tick(stream, kind).unwrap();
    rig.reopen(t::handler::<H>(SET).registration()).unwrap();
    rig = rig.hanging(task::FLOOR_ASK);
    rig.run_until_idle().unwrap();
    let carried = t::recorded::<H>(&rig).unwrap();
    assert_eq!(
        carried.floors.get(FLOOR_BINDING),
        Some(&Floor::Asking),
        "{carried:?}"
    );
    let asks: Vec<&str> = rig
        .requested()
        .iter()
        .filter(|q| q.name == task::FLOOR_ASK)
        .map(|q| q.input.as_str())
        .collect();
    assert_eq!(asks.len(), 2, "{asks:?}");
    assert_eq!(asks[0], asks[1]);
}

fn lost(name: &str, input: &str) -> Input<Snapshot> {
    Input::Lost(spira_runtime::tasks::b::kit::Act {
        name: name.into(),
        key: format!("key/{name}"),
        input: input.into(),
        deadline_ms: 1_000,
        probe: false,
    })
}

fn asked_again(name: &str, input: &str) -> Vec<spira_runtime::tasks::b::kit::Act> {
    match lost(name, input) {
        Input::Lost(a) => vec![a],
        _ => unreachable!(),
    }
}

fn failed(effect: &str, body: &str) -> Input<Snapshot> {
    Input::Outcome {
        effect: effect.into(),
        ok: false,
        body: body.into(),
    }
}

#[test_id(t2kuija)]
#[test]
fn decide_asks_a_lost_floor_ask_again_and_still_reads_a_failed_one_as_asked() {
    let h = t::handler::<H>(SET);
    let floor = |f| Carry {
        floors: BTreeMap::from([(FLOOR_BINDING.to_string(), f)]),
        ..idle_carry()
    };
    let asking = floor(Floor::Asking);
    assert_eq!(
        task::decide(&h.cfg, &asking, &lost(task::FLOOR_ASK, "in"), NOW).unwrap(),
        (asking.clone(), asked_again(task::FLOOR_ASK, "in"))
    );
    for effect in [task::PAGE, task::PUBLISH, task::ATTEMPT] {
        assert_eq!(
            task::decide(&h.cfg, &asking, &lost(effect, "in"), NOW).unwrap(),
            (asking.clone(), vec![]),
            "{effect}"
        );
    }
    let (next, acts) = task::decide(
        &h.cfg,
        &asking,
        &failed(task::FLOOR_ASK, "Lifecycle/all: why"),
        NOW,
    )
    .unwrap();
    let mut asked = floor(Floor::Asked);
    asked.floor_asks = next.floor_asks.clone();
    assert_eq!((next, acts), (asked, vec![]));
}

/// The store as `incident.alarms` sees it: a publish that moves only `observedAt` is heard, so
/// the next snapshot answers the new observation under the same revision.
fn store_that_hears(
    published: std::sync::Arc<std::sync::Mutex<(Option<serde_json::Value>, usize)>>,
) -> impl Fn(&str) -> Result<String, String> + Send + Sync + 'static {
    move |input| {
        let p: task::Publish = serde_json::from_str(input).map_err(|e| e.to_string())?;
        let mut held = published.lock().unwrap();
        let mut body = p.body.clone();
        body["metadata"]["resourceVersion"] = serde_json::json!("7");
        *held = (Some(body), held.1 + 1);
        Ok("published".into())
    }
}

#[test_id(twarjrg)]
#[test]
fn an_unchanged_alarms_reading_over_an_hour_commits_nothing() {
    let published = std::sync::Arc::new(std::sync::Mutex::new((None::<serde_json::Value>, 0usize)));
    let held = published.clone();
    let observe = move |_: &str| {
        let sections: Vec<serde_json::Value> = held
            .lock()
            .unwrap()
            .0
            .iter()
            .map(|s| serde_json::json!({ "section": s, "freshness": { "state": "Fresh" } }))
            .collect();
        let snap = Snapshot {
            section_snapshot: serde_json::json!({ "sections": sections }),
            ..Snapshot::default()
        };
        serde_json::to_string(&snap).map_err(|e| e.to_string())
    };
    let mut rig = runtime::taskrig::TaskRig::new(1, t::handler::<H>(SET).registration())
        .unwrap()
        .double(task::OBSERVE, observe)
        .double(task::PUBLISH, store_that_hears(published.clone()));
    let (_, stream, kind) = spira_runtime::tasks::b::kit::boot::<H>();
    rig.tick(stream, kind).unwrap();
    for minute in 1..=75u64 {
        rig.advance(MIN).unwrap();
        if minute == 15 {
            assert!(
                !rig.journal.commits().is_empty(),
                "the warm quarter journals the first publish"
            );
        }
    }
    let warm_publishes = published.lock().unwrap().1;
    let warm = rig.journal.commits().len();
    for _ in 76..=135u64 {
        rig.advance(MIN).unwrap();
    }
    assert!(
        published.lock().unwrap().1 > warm_publishes,
        "the store still hears the section"
    );
    assert_eq!(rig.journal.commits().split_off(warm), vec![]);
}
