//! The transition-topics row on the simulator's virtual clock: a recorded transition whose
//! `bead/<id>/state` publish was lost is published again within one backstop period.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reconciler::rows::transitions::transition_row;
use reconciler::rows::wakes;
use reconciler_engine::table::{Engine, EngineConfig, MemIncidents, MemRecords};
use runtime::ports::{Clock, VirtualClock};
use serde_json::{json, Value};
use sim::Sim;
use spira_store::lc_call::{LcClient, Reply, Transport};
use store_view::Projection;

const SECOND: u64 = 1000;
const BACKSTOP: u64 = 300 * SECOND;
const STALE: u64 = 3600 * SECOND;
const MOVED_AT: u64 = 10 * SECOND;

/// The broker's retained values, which outlive every consumer.
#[derive(Clone, Default)]
struct Broker(Arc<Mutex<BTreeMap<String, Vec<u8>>>>);

impl Broker {
    fn publish(&self, id: &str, state: &str, at: i64) {
        let payload = json!({ "state": state, "from": null, "actor": null, "at": at }).to_string();
        self.0
            .lock()
            .unwrap()
            .insert(format!("bead/{id}/state"), payload.into_bytes());
    }

    /// What a consumer subscribing now is handed first.
    fn retained(&self, id: &str) -> Option<(String, i64)> {
        let held = self.0.lock().unwrap();
        let value: Value = serde_json::from_slice(held.get(&format!("bead/{id}/state"))?).ok()?;
        Some((value["state"].as_str()?.to_string(), value["at"].as_i64()?))
    }
}

/// The lifecycle store: its records, the watch events still to deliver, and the republishes asked of it.
#[derive(Default)]
struct Store {
    records: Mutex<BTreeMap<String, (String, i64)>>,
    changed: Mutex<Vec<String>>,
    /// Records no transition has touched since they were filed.
    born: Mutex<Vec<String>>,
    republished: Mutex<Vec<String>>,
    broker: Broker,
}

impl Store {
    fn row(&self, id: &str) -> Option<Value> {
        let (state, since) = self.records.lock().unwrap().get(id).cloned()?;
        let version = u8::from(!self.born.lock().unwrap().iter().any(|b| b == id));
        Some(json!({ "bead_id": id, "state": state, "since": since, "version": version }))
    }

    /// Records a transition; its own publish reaches the broker only when `delivered`.
    fn record(&self, id: &str, state: &str, at: i64, delivered: bool) {
        self.records
            .lock()
            .unwrap()
            .insert(id.to_string(), (state.to_string(), at));
        self.changed.lock().unwrap().push(id.to_string());
        if delivered {
            self.broker.publish(id, state, at);
        }
    }

    fn rows(&self, ids: impl Iterator<Item = String>) -> Value {
        Value::Array(ids.filter_map(|id| self.row(&id)).collect())
    }
}

struct Calls(Arc<Store>);

impl Transport for Calls {
    fn exchange(&self, argv: &[String], _: Option<&str>, _: Duration) -> Result<Reply, String> {
        let store = &self.0;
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
            "watch" => {
                let ids: Vec<String> = std::mem::take(&mut *store.changed.lock().unwrap());
                if ids.is_empty() {
                    return out(json!({ "progress_rev": 4 }).to_string());
                }
                let events: Vec<Value> = ids.iter().map(|id| json!({ "key": format!("lifecycle/{id}"), "rev": { "main": 9, "sub": 0 }, "value": null })).collect();
                let rows = store.rows(ids.into_iter());
                out(json!({ "events": events, "through": 9, "rows": rows }).to_string())
            }
            "list" if argv.get(1).map(String::as_str) == Some("--live") => {
                let live: Vec<String> = store
                    .records
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(_, (s, _))| !spira_store::lc_state::is_terminal(s))
                    .map(|(id, _)| id.clone())
                    .collect();
                out(store.rows(live.into_iter()).to_string())
            }
            "list" => out(store.rows(argv[2].split(',').map(String::from)).to_string()),
            "republish-state" => {
                let id = argv[1].clone();
                let (state, since) = store
                    .records
                    .lock()
                    .unwrap()
                    .get(&id)
                    .cloned()
                    .ok_or("no record")?;
                store.broker.publish(&id, &state, since);
                store.republished.lock().unwrap().push(id);
                out("{}".into())
            }
            other => Err(format!("unexpected call {other}")),
        }
    }
}

struct Rig {
    store: Arc<Store>,
    projection: Arc<Projection>,
    clock: VirtualClock,
    engine: Arc<Mutex<Engine>>,
    found_by_timer: Arc<Mutex<usize>>,
}

impl Rig {
    /// Every bead of `ids` WORKING since 0, each publish delivered.
    fn working(ids: &[&str]) -> Rig {
        let store = Arc::new(Store::default());
        for id in ids {
            store.record(id, "WORKING", 0, true);
        }
        store.changed.lock().unwrap().clear();
        let clock = VirtualClock::new(0);
        let (base, seen) = (Instant::now(), clock.clone());
        let projection = Arc::new(Projection::new(
            LcClient::over(Arc::new(Calls(store.clone())), true),
            Duration::from_millis(STALE),
            Arc::new(move || base + Duration::from_millis(seen.now_ms())),
        ));
        projection.poll().unwrap();
        let cfg = EngineConfig {
            backstop_ms: BACKSTOP,
            step_budget: 3,
            handoff: 3,
            grace_ms: 600 * SECOND,
        };
        let mut engine = Engine::new(
            cfg,
            Arc::new(clock.clone()),
            Box::new(MemRecords::default()),
            Box::new(MemIncidents::default()),
        );
        let (views, broker, now) = (projection.clone(), store.broker.clone(), clock.clone());
        let row = transition_row(
            move || Some(views.clone()),
            move || Ok(broker.0.lock().unwrap().clone()),
            LcClient::over(Arc::new(Calls(store.clone())), true),
            move || (now.now_ms() / SECOND) as i64,
        );
        engine.register_parts(row).unwrap();
        Rig {
            store,
            projection,
            clock,
            engine: Arc::new(Mutex::new(engine)),
            found_by_timer: Arc::default(),
        }
    }

    /// At `at`, `act` happens, then the store's watch is polled and its wakes delivered.
    fn at(&self, sim: &mut Sim, name: &'static str, at: u64, act: impl Fn(&Store) + 'static) {
        let (store, projection, clock, engine, found) = (
            self.store.clone(),
            self.projection.clone(),
            self.clock.clone(),
            self.engine.clone(),
            self.found_by_timer.clone(),
        );
        sim.add_scenario(
            name,
            Box::new(move |s| {
                clock.advance_to(s.now);
                act(&store);
                for wake in wakes(&projection.poll().unwrap()) {
                    *found.lock().unwrap() +=
                        engine.lock().unwrap().wake(&wake).found_by_timer.len();
                }
            }),
        );
        sim.schedule_step(at, name);
    }

    /// The backstop, or nothing when it is not due, at `at`.
    fn tick(&self, sim: &mut Sim, name: &'static str, at: u64) {
        let (clock, engine, found) = (
            self.clock.clone(),
            self.engine.clone(),
            self.found_by_timer.clone(),
        );
        sim.add_scenario(
            name,
            Box::new(move |s| {
                clock.advance_to(s.now);
                if let Some(report) = engine.lock().unwrap().tick() {
                    *found.lock().unwrap() += report.found_by_timer.len();
                }
            }),
        );
        sim.schedule_step(at, name);
    }

    fn republished(&self) -> Vec<String> {
        self.store.republished.lock().unwrap().clone()
    }
}

#[test_id(t75da70)]
#[test]
fn a_transition_whose_message_was_dropped_is_republished_within_one_backstop_period() {
    let rig = Rig::working(&["sp-a", "sp-b"]);
    let mut sim = Sim::new(51);
    rig.at(&mut sim, "submitted-unheard", MOVED_AT, |s| {
        s.record("sp-a", "SUBMITTED", 10, false)
    });
    rig.tick(&mut sim, "backstop", BACKSTOP);
    sim.run();
    assert_eq!(rig.republished(), ["sp-a"]);
    assert_eq!(
        rig.store.broker.retained("sp-a"),
        Some(("SUBMITTED".to_string(), 10))
    );
    assert_eq!(*rig.found_by_timer.lock().unwrap(), 1);
}

#[test_id(tjihtdo)]
#[test]
fn a_transition_whose_message_was_delivered_takes_no_step_on_any_pass() {
    let rig = Rig::working(&["sp-a"]);
    let mut sim = Sim::new(52);
    rig.at(&mut sim, "submitted-heard", MOVED_AT, |s| {
        s.record("sp-a", "SUBMITTED", 10, true)
    });
    rig.tick(&mut sim, "first-backstop", BACKSTOP);
    rig.tick(&mut sim, "second-backstop", 2 * BACKSTOP);
    sim.run();
    assert_eq!(rig.republished(), Vec::<String>::new());
    assert_eq!(*rig.found_by_timer.lock().unwrap(), 0);
}

#[test_id(tow4wzn)]
#[test]
fn a_consumer_stopped_across_a_dropped_message_reads_the_republished_value_when_it_starts() {
    let rig = Rig::working(&["sp-a"]);
    let mut sim = Sim::new(53);
    // The consumer is down from before the transition until after the backstop: it keeps nothing.
    rig.at(&mut sim, "landed-unheard", MOVED_AT, |s| {
        s.record("sp-a", "LANDED", 10, false)
    });
    rig.tick(&mut sim, "backstop", BACKSTOP);
    let (broker, read) = (rig.store.broker.clone(), Arc::new(Mutex::new(None)));
    let heard = read.clone();
    sim.add_scenario(
        "consumer-starts",
        Box::new(move |_| *heard.lock().unwrap() = broker.retained("sp-a")),
    );
    sim.schedule_step(BACKSTOP + SECOND, "consumer-starts");
    sim.run();
    assert_eq!(
        *read.lock().unwrap(),
        Some(("LANDED".to_string(), 10)),
        "a terminal transition leaves the live rows and is still redelivered"
    );
}

#[test_id(tx85qui)]
#[test]
fn several_dropped_messages_are_republished_one_a_step_each_judged_before_the_next() {
    let rig = Rig::working(&["sp-a", "sp-b", "sp-c"]);
    let mut sim = Sim::new(54);
    rig.at(&mut sim, "all-unheard", MOVED_AT, |s| {
        ["sp-a", "sp-b", "sp-c"]
            .iter()
            .for_each(|id| s.record(id, "SUBMITTED", 10, false))
    });
    rig.tick(&mut sim, "backstop", BACKSTOP);
    let after_one = Arc::new(Mutex::new(0));
    let (store, seen) = (rig.store.clone(), after_one.clone());
    sim.add_scenario(
        "count",
        Box::new(move |_| *seen.lock().unwrap() = store.republished.lock().unwrap().len()),
    );
    sim.schedule_step(BACKSTOP + 1, "count");
    for (name, n) in [("due-1", 1), ("due-2", 2)] {
        let (clock, engine) = (rig.clock.clone(), rig.engine.clone());
        sim.add_scenario(
            name,
            Box::new(move |s| {
                clock.advance_to(s.now);
                engine
                    .lock()
                    .unwrap()
                    .wake(&reconciler_engine::table::Wake::Due);
            }),
        );
        sim.schedule_step(BACKSTOP + n * 10 * SECOND, name);
    }
    sim.run();
    assert_eq!(*after_one.lock().unwrap(), 1);
    assert_eq!(
        rig.republished(),
        ["sp-a", "sp-b", "sp-c"],
        "all within the one period, with no backoff after a step that worked"
    );
}

#[test_id(t8737ms)]
#[test]
fn a_retained_value_that_cannot_be_read_leaves_the_row_unknown_and_stepless() {
    let rig = Rig::working(&["sp-a"]);
    rig.store.record("sp-a", "SUBMITTED", 10, false);
    rig.projection.poll().unwrap();
    let mut engine = Engine::new(
        EngineConfig {
            backstop_ms: BACKSTOP,
            step_budget: 3,
            handoff: 3,
            grace_ms: 600 * SECOND,
        },
        Arc::new(rig.clock.clone()),
        Box::new(MemRecords::default()),
        Box::new(MemIncidents::default()),
    );
    let views = rig.projection.clone();
    engine
        .register_parts(transition_row(
            move || Some(views.clone()),
            || Err("no broker".into()),
            LcClient::over(Arc::new(Calls(rig.store.clone())), true),
            || 300,
        ))
        .unwrap();
    let report = engine.wake(&reconciler_engine::table::Wake::Backstop);
    assert_eq!(report.unknown, ["transition-topics"]);
    assert_eq!(rig.republished(), Vec::<String>::new());
}

#[test_id(t2v12ca)]
#[test]
fn a_record_filed_and_never_moved_has_no_transition_to_publish() {
    let rig = Rig::working(&[]);
    let mut sim = Sim::new(55);
    rig.at(&mut sim, "filed", MOVED_AT, |s| {
        s.born.lock().unwrap().push("sp-new".into());
        s.record("sp-new", "READY", 10, false);
    });
    rig.tick(&mut sim, "backstop", BACKSTOP);
    sim.run();
    assert_eq!(rig.republished(), Vec::<String>::new());
}

#[test_id(tm7hdvv)]
#[test]
fn a_bead_dropped_before_it_ever_published_has_that_transition_published() {
    let rig = Rig::working(&[]);
    let mut sim = Sim::new(56);
    rig.at(&mut sim, "filed", MOVED_AT, |s| {
        s.born.lock().unwrap().push("sp-new".into());
        s.record("sp-new", "READY", 10, false);
    });
    rig.at(&mut sim, "dropped-unheard", 2 * MOVED_AT, |s| {
        s.born.lock().unwrap().clear();
        s.record("sp-new", "DROPPED", 20, false);
    });
    rig.tick(&mut sim, "backstop", BACKSTOP);
    sim.run();
    assert_eq!(
        rig.store.broker.retained("sp-new"),
        Some(("DROPPED".to_string(), 20))
    );
}

#[test_id(ta3gzsi)]
#[test]
fn a_dropped_beads_correction_to_done_is_republished_over_the_terminal_value_held() {
    let rig = Rig::working(&[]);
    rig.store.record("sp-a", "DROPPED", 0, true);
    rig.store.changed.lock().unwrap().clear();
    let mut sim = Sim::new(57);
    rig.at(&mut sim, "corrected-unheard", MOVED_AT, |s| {
        s.record("sp-a", "DONE", 10, false)
    });
    rig.tick(&mut sim, "backstop", BACKSTOP);
    sim.run();
    assert_eq!(
        rig.store.broker.retained("sp-a"),
        Some(("DONE".to_string(), 10))
    );
}
