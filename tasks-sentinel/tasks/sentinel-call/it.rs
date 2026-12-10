//! `sentinel-call` through the scheduler's own call path: its row as the host composes it, the
//! engine fetching the claim view it declares from a served `spira-lc` store, and the reads
//! outside the store answered by a double of the observe.

#[macro_use]
extern crate spira_test_id;

use std::sync::Arc;

use runtime::taskrig::TaskRig;
use runtime_host::facts::StoreFacts;
use tasks_sentinel::sentinel_call as sc;
use testkit::lc_store::LcStore;

/// A running world with room for one builder, whose ready count is the READY rows of the claim
/// view the decider handed over; the re-check reads the same world.
fn running_world_with_room(input: &str) -> Result<String, String> {
    let asked: sc::ObserveIn = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let mut snap = sc::Snapshot {
        roster: vec!["builder".into()],
        runes: [("builder".to_string(), sc::RuneCfg::default())].into(),
        urgent: Some(vec![]),
        express_ready: Some(0),
        max_live: Some(4),
        max_dwarves: Some(4),
        ..sc::Snapshot::default()
    };
    if asked.recheck.is_some() {
        return serde_json::to_string(&snap).map_err(|e| e.to_string());
    }
    let view: serde_json::Value = serde_json::from_str(
        asked
            .claimable
            .as_deref()
            .ok_or("no claim view was handed over")?,
    )
    .map_err(|e| e.to_string())?;
    let ready = view["beads"]
        .as_array()
        .ok_or("the claim view holds no beads")?
        .iter()
        .filter(|b| b["row"]["state"] == "READY")
        .count();
    snap.ready_by_rune = [("builder".to_string(), Some(ready as u32))].into();
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

fn pinned() -> std::collections::BTreeMap<String, String> {
    sc::KEYS
        .iter()
        .map(|k| (k.to_string(), String::new()))
        .collect()
}

#[test_id(t6756r6)]
#[test]
fn a_turn_over_a_store_holding_one_ready_item_starts_its_runes_dwarf_and_the_store_records_the_read_under_the_task(
) {
    let store = LcStore::serving("sentinel-call-it");
    store.ok(&["create-bead", "sp-one", "--repo", "spira", "--ready"]);
    let mut rig = TaskRig::new(1, sc::registration(pinned()))
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(sc::OBSERVE, running_world_with_room)
        .double(sc::UNIT_START, |_| Ok("started".into()))
        .double(sc::METRIC, |_| Ok("pushed".into()));
    let (_, stream, tick) = sc::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let starts: Vec<sc::Start> = rig
        .requested()
        .iter()
        .filter(|q| q.name == sc::UNIT_START)
        .map(|q| serde_json::from_str(&q.input).expect("a start input is json"))
        .collect();
    assert_eq!(
        starts.iter().map(|s| s.rune.as_str()).collect::<Vec<_>>(),
        ["builder"],
        "{:?}",
        rig.requested()
    );
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    assert!(
        read.get(sc::NAME).is_some(),
        "no read recorded under {}: {read}",
        sc::NAME
    );
}

#[test_id(tmpbbq7)]
#[test]
fn a_paused_account_is_noted_only_in_memory_and_looked_at_again_when_the_pause_ends_under_the_sweep(
) {
    const PAUSE_MS: u64 = 600_000;
    let periodless = runtime::event::Wake {
        min_gap_ms: sc::CADENCE_MS,
        ..Default::default()
    };
    let rig =
        TaskRig::new(1, sc::registration(pinned()).with_wake(periodless)).expect("the row boots");
    let ends_s = (rig.now() + PAUSE_MS) / 1000;
    let mut rig = rig.with_sweep().double(sc::OBSERVE, move |_| {
        let snap = sc::Snapshot {
            capacity: sc::Capacity::Paused,
            capacity_ends_s: Some(ends_s as i64),
            roster: vec!["builder".into()],
            ready_by_rune: [("builder".to_string(), Some(1))].into(),
            urgent: Some(vec![]),
            express_ready: Some(0),
            ..sc::Snapshot::default()
        };
        serde_json::to_string(&snap).map_err(|e| e.to_string())
    });
    let (_, stream, tick) = sc::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let observes = |rig: &TaskRig| {
        rig.requested()
            .iter()
            .filter(|q| q.name == sc::OBSERVE)
            .count()
    };
    assert_eq!(observes(&rig), 1);
    assert!(
        rig.journaled().iter().all(|e| e.kind.tag != sc::REFUSED),
        "the refusal is journaled"
    );
    rig.advance(PAUSE_MS - 30_000).expect("the clock runs");
    assert_eq!(observes(&rig), 1, "looked again before the pause ended");
    rig.advance(60_000).expect("the clock runs");
    assert_eq!(
        observes(&rig),
        2,
        "not looked at again when the pause ended"
    );
    assert!(rig.requested().iter().all(|q| q.name != sc::UNIT_START));
}

#[test_id(tc6fjub)]
#[test]
fn a_call_wanted_heard_from_another_tasks_stream_is_observed_and_its_answers_reach_the_carry_it_left(
) {
    let mut rig = TaskRig::new(1, sc::registration(pinned()))
        .expect("the row boots")
        .double(sc::OBSERVE, |_| {
            let snap = sc::Snapshot {
                roster: vec!["builder".into()],
                runes: [("builder".to_string(), sc::RuneCfg::default())].into(),
                ready_by_rune: [("builder".to_string(), Some(1))].into(),
                urgent: Some(vec![]),
                express_ready: Some(0),
                max_live: Some(4),
                max_dwarves: Some(4),
                ..sc::Snapshot::default()
            };
            serde_json::to_string(&snap).map_err(|e| e.to_string())
        })
        .double(sc::UNIT_START, |_| Ok("started".into()))
        .double(sc::METRIC, |_| Ok("pushed".into()));
    rig.deliver(
        "task.call-wanted",
        runtime::event::EventKind::new(sc::CALL_WANTED, ""),
    )
    .expect("the call.wanted lands");
    let asked: Vec<&str> = rig.requested().iter().map(|q| q.name.as_str()).collect();
    assert_eq!(
        asked,
        [sc::OBSERVE, sc::OBSERVE, sc::UNIT_START, sc::METRIC],
        "the pass's observe, its re-check, the start and its count: {:?}",
        rig.requested()
    );
}

mod attempts {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use runtime::ports::VirtualClock;
    use runtime::units::{
        Exit, ScriptedUnits, UnitDetail, UnitFacts, UnitHandle, UnitProps, UnitSpec, Units,
    };
    use tasks_sentinel::attempts::{self, Attempts, LcAttempts};
    use tasks_sentinel::sentinel_call::{self as sc, Calling, Capacity};
    use testkit::lc_store::LcStore;

    const START: &str = r#"{"rune":"builder","key":"builder-7-1","require_express":false}"#;

    /// A unit manager whose next start lands and whose reply is then lost, or is refused before it lands.
    struct DropsStartReply {
        inner: Arc<ScriptedUnits>,
        drop_next: std::sync::atomic::AtomicBool,
        refuse_next: std::sync::atomic::AtomicBool,
    }

    impl Units for DropsStartReply {
        fn start(&self, spec: &UnitSpec) -> runtime::Result<UnitHandle> {
            self.start_with(spec, &UnitProps::default())
        }
        fn start_with(&self, spec: &UnitSpec, props: &UnitProps) -> runtime::Result<UnitHandle> {
            if self
                .refuse_next
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                return Err(runtime::RuntimeError::refused(
                    "the executor was unreachable",
                ));
            }
            let h = self.inner.start_with(spec, props)?;
            if self
                .drop_next
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                return Err(runtime::RuntimeError::refused("the start reply was lost"));
            }
            Ok(h)
        }
        fn stop(&self, h: &UnitHandle) -> runtime::Result<()> {
            self.inner.stop(h)
        }
        fn restart(&self, h: &UnitHandle) -> runtime::Result<()> {
            self.inner.restart(h)
        }
        fn facts(&self, h: &UnitHandle) -> runtime::Result<UnitFacts> {
            self.inner.facts(h)
        }
        fn detail(&self, h: &UnitHandle) -> runtime::Result<UnitDetail> {
            self.inner.detail(h)
        }
    }

    struct Calls {
        run: PathBuf,
        home: PathBuf,
        attempts: LcAttempts,
    }

    impl Calling for Calls {
        fn run_dir(&self) -> &Path {
            &self.run
        }
        fn skew(&self) -> Option<String> {
            None
        }
        fn capacity(&self, _: &str) -> Capacity {
            Capacity::Clear
        }
        fn home(&self) -> Result<PathBuf, String> {
            Ok(self.home.clone())
        }
        fn dwarf(&self) -> Result<String, String> {
            Ok("rel/bin/dwarf".into())
        }
        fn unit_env(&self) -> Result<Vec<(String, String)>, String> {
            Ok(vec![])
        }
        fn cpu_weight(&self) -> Result<u64, String> {
            Ok(30)
        }
        fn stop_post(&self) -> Result<Vec<String>, String> {
            Ok(vec!["rel/bin/testenv".into(), "session-reap".into()])
        }
        fn attempts(&self) -> &dyn Attempts {
            &self.attempts
        }
    }

    struct World {
        _root: testkit::TempDir,
        store: LcStore,
        clock: Arc<VirtualClock>,
        scripted: Arc<ScriptedUnits>,
        units: DropsStartReply,
        calls: Calls,
    }

    fn world(tag: &str) -> World {
        let root = testkit::TempDir::new(tag);
        let (run, home) = (root.path().join("run"), root.path().join("home"));
        std::fs::create_dir_all(&run).unwrap();
        std::fs::create_dir_all(home.join("runes")).unwrap();
        std::fs::write(
            home.join("runes/builder.rune"),
            "RUNE_NAME=builder\nRUNE_TIMEOUT_SECONDS=1800\n",
        )
        .unwrap();
        let store = LcStore::serving(tag);
        let clock = Arc::new(VirtualClock::new(0));
        let scripted = Arc::new(ScriptedUnits::new(clock.clone()));
        scripted.script(sc::NAME, 3_600_000, Exit::Code(0));
        World {
            units: DropsStartReply {
                inner: scripted.clone(),
                drop_next: true.into(),
                refuse_next: false.into(),
            },
            calls: Calls {
                run,
                home,
                attempts: LcAttempts::socket(store.socket()),
            },
            _root: root,
            store,
            clock,
            scripted,
        }
    }

    fn show(w: &World, id: &str) -> serde_json::Value {
        serde_json::from_str(&w.store.ok(&["show-attempt", id])).unwrap()
    }

    fn open(w: &World) -> Vec<attempts::Attempt> {
        LcAttempts::socket(w.store.socket()).open().unwrap()
    }

    #[test_id(tp6a1kw)]
    #[test]
    fn a_start_whose_reply_was_lost_is_found_running_after_a_restart_holding_one_allocation() {
        let w = world("attempt-lost-reply");
        let lost = sc::unit_start(&w.calls, &w.units, START).unwrap_err();
        assert!(lost.contains("lost"), "{lost}");
        let before = open(&w);
        assert_eq!(before.len(), 1, "the attempt was reserved before the start");
        assert_eq!(before[0].state, "RESERVED");

        let restarted = LcAttempts::socket(w.store.socket());
        let done = attempts::reconcile(&restarted, &w.units, before[0].reserved_at + 1).unwrap();
        assert_eq!(
            done.steps,
            [(before[0].attempt_id.clone(), "run".to_string())]
        );
        let after = open(&w);
        assert_eq!(after.len(), 1, "exactly one attempt is open");
        let shown = show(&w, &after[0].attempt_id);
        assert_eq!(shown["state"], "RUNNING");
        assert_eq!(shown["holds_slot"], true);
        assert_eq!(
            attempts::reconcile(&restarted, &w.units, before[0].reserved_at + 2)
                .unwrap()
                .steps,
            [],
            "a second pass changes nothing"
        );
    }

    #[test_id(tp8zidu)]
    #[test]
    fn a_start_retried_after_the_executor_could_not_be_reached_reuses_its_reserved_attempt() {
        let w = world("attempt-retry");
        w.units
            .drop_next
            .store(false, std::sync::atomic::Ordering::SeqCst);
        w.units
            .refuse_next
            .store(true, std::sync::atomic::Ordering::SeqCst);
        sc::unit_start(&w.calls, &w.units, START).unwrap_err();
        let first = open(&w);
        sc::unit_start(&w.calls, &w.units, START).unwrap();
        let [a] = &open(&w)[..] else {
            panic!("one open attempt")
        };
        assert_eq!(
            a.attempt_id, first[0].attempt_id,
            "the retry is the same attempt"
        );
        assert_eq!(a.state, "STARTED");
    }

    #[test_id(tf3d8vq)]
    #[test]
    fn a_start_hands_its_session_the_attempt_id_and_marks_the_attempt_started() {
        let w = world("attempt-env");
        w.units
            .drop_next
            .store(false, std::sync::atomic::Ordering::SeqCst);
        sc::unit_start(&w.calls, &w.units, START).unwrap();
        let [a] = &open(&w)[..] else {
            panic!("one open attempt")
        };
        assert_eq!(a.state, "STARTED");
        let handle = UnitHandle::of(sc::NAME, "builder-7-1").unwrap();
        assert_eq!(a.slot, handle.name);
        let env = w.scripted.env(&handle.name);
        assert!(
            env.contains(&(sc::ATTEMPT_ENV.to_string(), a.attempt_id.clone())),
            "{env:?}"
        );
    }

    #[test_id(tq9m2rx)]
    #[test]
    fn a_restart_with_an_attempt_in_cancelling_settles_it_once_the_unit_is_gone_and_frees_the_slot()
    {
        let w = world("attempt-cancelling");
        w.units
            .drop_next
            .store(false, std::sync::atomic::Ordering::SeqCst);
        sc::unit_start(&w.calls, &w.units, START).unwrap();
        let id = open(&w)[0].attempt_id.clone();
        w.store.ok(&["cancel-attempt", &id]);
        let restarted = LcAttempts::socket(w.store.socket());
        let first = attempts::reconcile(&restarted, &w.units, 0).unwrap();
        assert_eq!(
            first.steps,
            [(id.clone(), "stop".to_string())],
            "the unit is told to stop"
        );
        w.clock.advance(1);
        let second = attempts::reconcile(&restarted, &w.units, 0).unwrap();
        assert_eq!(second.steps, [(id.clone(), "cancelled".to_string())]);
        assert_eq!(show(&w, &id)["state"], "CANCELLED");
        assert_eq!(show(&w, &id)["holds_slot"], false);
        let audit: serde_json::Value =
            serde_json::from_str(&w.store.ok(&["attempt-audit", &id])).unwrap();
        let releases = audit["audit"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|l| l["release"] == true)
            .count();
        assert_eq!(releases, 1);
        assert!(attempts::reconcile(&restarted, &w.units, 0)
            .unwrap()
            .steps
            .is_empty());
    }
}
