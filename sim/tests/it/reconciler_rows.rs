//! Rows that read the store's projection, on the simulator's virtual clock: a store write wakes
//! only the rows that declare its prefix, and a projection that cannot vouch for its picture
//! leaves its rows unknown until it reloads.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reconciler::rows::{fleet_row, reads_of, wakes};
use reconciler_engine::table::{
    Engine, EngineConfig, Judgement, MemIncidents, MemRecords, Observation, Parts, Wake,
};
use runtime::ports::{Clock, VirtualClock};
use serde_json::json;
use sim::Sim;
use spira_store::lc_call::{LcClient, Reply, Transport};
use store_view::Projection;

const SECOND: u64 = 1000;
const STALE: u64 = 600 * SECOND;

/// A pass's name, then the rows it found unknown, stepped and judged.
type Pass = (&'static str, Vec<String>, Vec<String>, Vec<String>);

#[derive(Default)]
struct Store {
    ready: Mutex<Vec<String>>,
    unjudged: Mutex<Vec<String>>,
    watches: Mutex<Vec<String>>,
}

impl Transport for Store {
    fn exchange(&self, argv: &[String], _: Option<&str>, _: Duration) -> Result<Reply, String> {
        let out = |out: String| {
            Ok(Reply {
                code: 0,
                out,
                err: String::new(),
                read_ended: false,
            })
        };
        match argv[0].as_str() {
            "rc" => out(r#"{"ok":{"items":[],"list_rev":4}}"#.into()),
            "watch" => match self.watches.lock().unwrap().pop() {
                Some(answer) => out(answer),
                None => out(json!({ "progress_rev": 4 }).to_string()),
            },
            "list" => out(json!(self.ready.lock().unwrap().iter().map(|id| {
                let unjudged = self.unjudged.lock().unwrap().contains(id);
                if unjudged { json!({ "bead_id": id, "state": "READY" }) } else { json!({ "bead_id": id, "state": "READY", "claim_view": { "verdict": "claimable" } }) }
            }).collect::<Vec<_>>()).to_string()),
            other => Err(format!("unexpected call {other}")),
        }
    }
}

struct Share(Arc<Store>);

impl Transport for Share {
    fn exchange(&self, argv: &[String], stdin: Option<&str>, d: Duration) -> Result<Reply, String> {
        self.0.exchange(argv, stdin, d)
    }
}

struct Rig {
    store: Arc<Store>,
    projection: Arc<Projection>,
    clock: VirtualClock,
    steps: Arc<Mutex<Vec<i64>>>,
    fleet_observes: Arc<AtomicU64>,
    live: Arc<AtomicU64>,
}

impl Rig {
    fn new() -> Rig {
        Rig::holding(&[], &[])
    }

    fn holding(extra: &[&str], unjudged: &[&str]) -> Rig {
        let store = Arc::new(Store::default());
        store
            .ready
            .lock()
            .unwrap()
            .extend(["sp-a", "sp-b", "sp-c"].map(String::from));
        store
            .ready
            .lock()
            .unwrap()
            .extend(extra.iter().map(|id| id.to_string()));
        store
            .unjudged
            .lock()
            .unwrap()
            .extend(unjudged.iter().map(|id| id.to_string()));
        let clock = VirtualClock::new(0);
        let (base, seen) = (Instant::now(), clock.clone());
        let projection = Arc::new(Projection::new(
            LcClient::over(Arc::new(Share(store.clone())), true),
            Duration::from_millis(STALE),
            Arc::new(move || base + Duration::from_millis(seen.now_ms())),
        ));
        projection.poll().unwrap();
        Rig {
            store,
            projection,
            clock,
            steps: Arc::default(),
            fleet_observes: Arc::default(),
            live: Arc::default(),
        }
    }

    fn engine(&self) -> Engine {
        let cfg = EngineConfig {
            backstop_ms: 300 * SECOND,
            step_budget: 3,
            handoff: 3,
            grace_ms: 600 * SECOND,
        };
        let mut engine = Engine::new(
            cfg,
            Arc::new(self.clock.clone()),
            Box::new(MemRecords::default()),
            Box::new(MemIncidents::default()),
        );
        let (steps, observes, live) = (
            self.steps.clone(),
            self.fleet_observes.clone(),
            self.live.clone(),
        );
        let fleet = fleet_row(
            self.projection.clone(),
            2,
            move || {
                observes.fetch_add(1, Ordering::SeqCst);
                Ok(live.load(Ordering::SeqCst) as i64)
            },
            move |n| steps.lock().unwrap().push(n),
            120 * SECOND,
        );
        engine.register_parts(fleet).unwrap();
        let edges = Parts::named("epic-edges")
            .desired(|| Some(json!(0)))
            .observe(|| Observation::Known(json!(0)))
            .gap(|_, observed| observed.as_f64().unwrap_or(f64::NAN))
            .step("epic-edges", |_| {
                unreachable!("a satisfied row takes no step")
            })
            .judge(|_, _| Judgement::Effective)
            .reads(reads_of("epic-edges"));
        engine.register_parts(edges).unwrap();
        engine
    }
}

#[test_id(tk7eai4)]
#[test]
fn a_store_write_under_a_rows_prefix_wakes_that_row_and_not_a_row_that_does_not_declare_it() {
    let rig = Rig::new();
    let engine = Arc::new(Mutex::new(rig.engine()));
    let mut sim = Sim::new(21);
    let ran = Arc::new(Mutex::new(Vec::new()));
    for (name, key) in [
        ("lifecycle-write", "lifecycle/sp-a"),
        ("planning-write", "planning/watermark"),
    ] {
        let (engine, ran, rig_store, projection, clock) = (
            engine.clone(),
            ran.clone(),
            rig.store.clone(),
            rig.projection.clone(),
            rig.clock.clone(),
        );
        let key = key.to_string();
        sim.add_scenario(
            name,
            Box::new(move |s| {
                clock.advance_to(s.now);
                let answer = json!({ "events": [{ "key": key, "rev": { "main": 9, "sub": 0 }, "value": null }], "through": 9, "rows": [] });
                rig_store.watches.lock().unwrap().push(answer.to_string());
                let polled = projection.poll().unwrap();
                for wake in wakes(&polled) {
                    ran.lock().unwrap().push((key.clone(), engine.lock().unwrap().wake(&wake).ran));
                }
            }),
        );
    }
    sim.schedule_step(10 * SECOND, "lifecycle-write");
    sim.schedule_step(20 * SECOND, "planning-write");
    sim.run();
    let ran = ran.lock().unwrap().clone();
    assert_eq!(
        ran,
        [
            ("lifecycle/sp-a".to_string(), vec!["fleet".to_string()]),
            (
                "planning/watermark".to_string(),
                vec!["epic-edges".to_string()]
            )
        ]
    );
}

#[test_id(tz0mur9)]
#[test]
fn a_projection_that_cannot_vouch_leaves_its_row_unknown_and_stepless_until_it_reloads() {
    let rig = Rig::new();
    let engine = Arc::new(Mutex::new(rig.engine()));
    let mut sim = Sim::new(22);
    let passes: Arc<Mutex<Vec<Pass>>> = Arc::default();
    let pass = |sim: &mut Sim, name: &'static str, at: u64| {
        let (engine, passes, clock) = (engine.clone(), passes.clone(), rig.clock.clone());
        sim.add_scenario(
            name,
            Box::new(move |s| {
                clock.advance_to(s.now);
                let report = engine.lock().unwrap().wake(&Wake::Backstop);
                passes.lock().unwrap().push((
                    name,
                    report.unknown,
                    report.stepped,
                    report.judged.into_iter().map(|(row, _)| row).collect(),
                ));
            }),
        );
        sim.schedule_step(at, name);
    };
    pass(&mut sim, "while-fresh", 10 * SECOND);
    pass(&mut sim, "after-the-views-went-stale", STALE + 60 * SECOND);
    let (projection, store, clock) = (rig.projection.clone(), rig.store.clone(), rig.clock.clone());
    sim.add_scenario(
        "reload",
        Box::new(move |s| {
            clock.advance_to(s.now);
            store
                .watches
                .lock()
                .unwrap()
                .push(json!({ "too_old": { "oldest": 99 } }).to_string());
            assert!(matches!(
                projection.poll().unwrap(),
                store_view::Polled::Reloaded { .. }
            ));
        }),
    );
    sim.schedule_step(STALE + 120 * SECOND, "reload");
    pass(&mut sim, "after-the-reload", STALE + 180 * SECOND);
    sim.run();
    let passes = passes.lock().unwrap().clone();
    let fleet = || vec!["fleet".to_string()];
    assert_eq!(
        passes[0],
        ("while-fresh", vec![], fleet(), vec![]),
        "three claimable and a ceiling of two, none live: the row steps"
    );
    assert_eq!(
        passes[1],
        ("after-the-views-went-stale", fleet(), vec![], vec![]),
        "an unvouched picture is unknown: no step, no judgement"
    );
    assert_eq!(
        passes[2],
        ("after-the-reload", vec![], vec![], fleet()),
        "the reloaded picture is measured again and the step awaiting judgement is judged"
    );
    assert_eq!(*rig.steps.lock().unwrap(), [2]);
}

#[test_id(txmgbor)]
#[test]
fn a_fleet_short_of_the_ceiling_with_claimable_work_asks_for_one_builder_call_and_the_call_is_judged_effective(
) {
    let rig = Rig::new();
    let mut engine = rig.engine();
    rig.clock.advance_to(300 * SECOND);
    let first = engine.wake(&Wake::Backstop);
    assert_eq!(
        first.gaps,
        [("fleet".to_string(), 2.0)],
        "three claimable and a ceiling of two, none live: two builders short"
    );
    assert_eq!(first.stepped, ["fleet"]);
    assert_eq!(
        *rig.steps.lock().unwrap(),
        [2],
        "one call, not one from each of two actuators"
    );
    rig.live.store(2, Ordering::SeqCst);
    rig.clock.advance_to(300 * SECOND + 120 * SECOND);
    let second = engine.wake(&Wake::Backstop);
    assert!(
        second.satisfied.contains(&"fleet".to_string()),
        "{second:?}"
    );
    assert_eq!(rig.steps.lock().unwrap().len(), 1);
}

#[test_id(td5xu4v)]
#[test]
fn claimable_work_the_claim_view_did_not_judge_startable_leaves_the_fleet_row_settled_not_refiring()
{
    let rig = Rig::holding(&["sp-x", "sp-y"], &["sp-a", "sp-b", "sp-c", "sp-x", "sp-y"]);
    let mut engine = rig.engine();
    rig.clock.advance_to(300 * SECOND);
    let pass = engine.wake(&Wake::Backstop);
    assert!(
        pass.stepped.is_empty() && pass.satisfied.contains(&"fleet".to_string()),
        "{pass:?}"
    );
    assert!(rig.steps.lock().unwrap().is_empty());
}

#[test_id(t9v8o27)]
#[test]
fn the_fleet_row_asks_only_for_the_headroom_under_the_ceiling_beyond_what_is_live() {
    let rig = Rig::new();
    rig.live.store(1, Ordering::SeqCst);
    let mut engine = rig.engine();
    rig.clock.advance_to(300 * SECOND);
    let pass = engine.wake(&Wake::Backstop);
    assert_eq!(
        pass.gaps,
        [("fleet".to_string(), 1.0)],
        "three judged, one live, ceiling two"
    );
    assert_eq!(*rig.steps.lock().unwrap(), [1]);
}

#[test_id(tebnech)]
#[test]
fn a_mix_of_judged_and_unjudged_claimable_work_asks_for_the_judged_count_only() {
    let rig = Rig::holding(&["sp-x"], &["sp-c", "sp-x"]);
    let mut engine = rig.engine();
    rig.clock.advance_to(300 * SECOND);
    let pass = engine.wake(&Wake::Backstop);
    assert_eq!(
        pass.gaps,
        [("fleet".to_string(), 2.0)],
        "four claimable, two judged, none live, ceiling two"
    );
    assert_eq!(*rig.steps.lock().unwrap(), [2]);
}
