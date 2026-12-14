//! The engine's own checks on the engine path: booted with the service's tasks over a served
//! store, they are reported under `checks` in `scheduler status`, not among its tasks, and what
//! a check asks of the store reaches it.

use std::sync::{Arc, Mutex};

use runtime::engine::StatusBoard;
use runtime::host::{EffectRunner, VirtualDriver};
use runtime::ports::{Clock, VirtualClock};
use runtime::Executor;
use runtime::{Engine, MemJournal};
use runtime_host::status::Control;
use spira_runtime::{Effects, Settings};
use testkit::lc_store::LcStore;

const CHECKS: [&str; 2] = ["topic-feed", "wake-audit"];
const MINUTE_MS: u64 = 60_000;
/// The shipped `SPIRA_WATCHDOG_BOUND_SECS`.
const WATCHDOG_BOUND_MS: u64 = 3 * MINUTE_MS;

struct Rev;

impl runtime::changes::Changes for Rev {
    fn rev(&self) -> Option<u64> {
        Some(1)
    }
}

/// Runs the service's effects and keeps what each answered.
struct Logged {
    effects: Effects,
    said: Mutex<Vec<(String, Result<String, String>)>>,
}

impl EffectRunner for Logged {
    fn run(&self, key: &str, spec: &runtime::EffectSpec) -> Result<String, String> {
        let said = self.effects.run(key, spec);
        self.said
            .lock()
            .unwrap()
            .push((spec.name.clone(), said.clone()));
        said
    }

    fn class(&self, spec: &runtime::EffectSpec) -> runtime::pools::EffectClass {
        self.effects.class(spec)
    }
}

#[test_id(t1bznok)]
#[test]
fn the_status_lists_the_engine_checks_with_their_runs_and_none_among_its_tasks_and_a_check_reaches_the_store(
) {
    let store = LcStore::serving("engine-checks");
    let root = testkit::TempDir::new("engine-checks");
    let settings = crate::settings::settings_over(&store, root.path());
    let logged = Arc::new(Logged {
        effects: Effects {
            world: settings.world.clone(),
            ..Effects::default()
        },
        said: Mutex::default(),
    });
    let clock = VirtualClock::new(1_700_000_000_000);
    let board = Arc::new(StatusBoard::default());
    let mut engine = Engine::open(
        MemJournal::new(),
        Arc::new(clock.clone()),
        spira_runtime::registrations(&settings),
        7,
    )
    .expect("the engine opens")
    .with_sweep(MINUTE_MS, Arc::new(Rev))
    .with_status_board(board.clone());
    spira_runtime::start_causes(&mut engine, &settings, 0);
    let until = clock.now_ms() + 10 * MINUTE_MS;
    let feed = runtime::TopicFeed {
        up: false,
        why: "socket closed".into(),
    };
    engine
        .submit("feed-lost", runtime::TOPIC_STREAM, feed.kind())
        .expect("the feed loss is accepted");
    let mut driver = VirtualDriver::new(engine, clock.clone(), logged.clone());
    while driver.step(until).expect("the loop runs") {}

    let control = Control::new(board, Arc::new(|_, _, _| Ok(())), Arc::new(clock));
    let status: serde_json::Value = serde_json::from_str(
        &control
            .respond(&["scheduler".into(), "status".into()])
            .expect("status answers"),
    )
    .expect("status is json");

    let listed = |key: &str| -> Vec<String> {
        status[key]
            .as_array()
            .unwrap_or_else(|| panic!("no {key} in {status}"))
            .iter()
            .map(|c| c["name"].as_str().unwrap().to_string())
            .collect()
    };
    let mut checks = listed("checks");
    checks.sort();
    assert_eq!(checks, CHECKS, "{status}");
    let tasks = listed("tasks");
    assert!(
        !tasks.is_empty() && CHECKS.iter().all(|c| !tasks.contains(&c.to_string())),
        "{tasks:?}"
    );
    for name in CHECKS {
        let c = status["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .unwrap();
        assert!(c["last_run_at"].is_u64(), "{name}: {c}");
        assert_eq!(c["outcome"], "ok", "{name}: {c}");
        assert!(c["next_due_at"].is_u64(), "{name}: {c}");
    }

    let said = logged.said.lock().unwrap().clone();
    assert!(
        said.iter()
            .any(|(n, r)| n == "topic-feed.activating" && r.as_deref() == Ok("none")),
        "the lost feed asked whether an activation is under way: {said:#?}"
    );
    let report = spira_runtime::check_report(&settings);
    assert!(
        CHECKS.iter().all(|c| !report.contains(&format!("{c}="))),
        "check-config lists a check as a task: {report}"
    );
    let reads: Vec<_> = said
        .iter()
        .filter(|(n, _)| n == "wake-audit.reads")
        .collect();
    assert!(
        !reads.is_empty() && reads.iter().all(|(_, r)| r.is_ok()),
        "the audit's question to the served store is answered: {said:#?}"
    );
}

#[test_id(tntu7u3)]
#[test]
fn an_idle_hour_with_no_store_views_runs_no_row_without_a_period_because_time_passed() {
    let store = LcStore::serving("no-views-hour");
    let root = testkit::TempDir::new("no-views-hour");
    let settings = crate::settings::settings_over(&store, root.path());
    let moved = [
        (false, "no store views"),
        (true, "store views with an unmoving revision"),
    ]
    .map(|(views, mode)| (mode, moved_in_an_idle_hour(&store, &settings, views)));
    assert!(
        moved.iter().all(|(_, m)| m.is_empty()),
        "ran because time passed: {moved:#?}"
    );
}

#[test_id(tr4633t)]
#[test]
fn an_idle_scheduler_takes_a_turn_inside_the_watchdogs_bound() {
    let store = LcStore::serving("idle-turns");
    let root = testkit::TempDir::new("idle-turns");
    let settings = crate::settings::settings_over(&store, root.path());
    let longest: Vec<(bool, u64)> = [true, false]
        .map(|views| (views, longest_quiet(&store, &settings, views)))
        .into();
    assert!(
        longest.iter().all(|(_, gap)| *gap <= WATCHDOG_BOUND_MS),
        "(store views, longest gap between turns in ms), bound {WATCHDOG_BOUND_MS}: {longest:?}"
    );
}

/// The longest the second idle hour went without a turn falling due.
fn longest_quiet(store: &LcStore, settings: &Settings, views: bool) -> u64 {
    let logged = Arc::new(Logged {
        effects: Effects {
            world: settings.world.clone(),
            ..Effects::default()
        },
        said: Mutex::default(),
    });
    let clock = VirtualClock::new(1_700_000_000_000);
    let engine = Engine::open(
        MemJournal::new(),
        Arc::new(clock.clone()),
        spira_runtime::registrations(settings),
        7,
    )
    .expect("the engine opens");
    let engine = if views {
        engine.with_sweep(MINUTE_MS, Arc::new(Rev))
    } else {
        engine.without_store_views("the store's socket refused")
    };
    let mut engine = engine.with_facts(Arc::new(runtime_host::facts::StoreFacts {
        lc_socket: store.socket().to_path_buf(),
        bound: runtime_host::facts::FETCH_BOUND,
    }));
    spira_runtime::start_causes(&mut engine, settings, 0);
    let mut driver = VirtualDriver::new(engine, clock.clone(), logged);
    let settled = clock.now_ms() + 60 * MINUTE_MS;
    while driver.step(settled).expect("the loop runs") {}
    let (mut last, mut longest) = (settled, 0);
    let end = settled + 60 * MINUTE_MS;
    while driver.step(end).expect("the loop runs") {
        longest = longest.max(clock.now_ms().saturating_sub(last));
        last = clock.now_ms();
    }
    longest.max(end - last)
}

/// What a row is woken by now that no timer runs it: a unit's end, a topic or a file.
#[test_id(tmn1w3s)]
#[test]
fn each_row_that_lost_its_timer_is_woken_by_the_causes_it_decides_from() {
    let store = LcStore::serving("row-causes");
    let root = testkit::TempDir::new("row-causes");
    let settings = crate::settings::settings_over(&store, root.path());
    let regs = spira_runtime::registrations(&settings);
    let wake = |row: &str| {
        regs.iter()
            .find(|r| r.name == row)
            .and_then(|r| r.wake.clone())
            .unwrap_or_else(|| panic!("{row} is not registered with a wake"))
    };
    let mut missing = vec![];
    for row in [
        "cold-overlap-check",
        "dead-holder-reclaim",
        "failed-unit",
        "failing-units-check",
        "oom-restarts-check",
        "release-currency-check",
        "release-skew-check",
        "session-leftover-check",
        "takeover-end",
    ] {
        let w = wake(row);
        if !w.units.iter().any(|u| u == "*") || !w.topics.iter().any(|t| t.starts_with("unit/")) {
            missing.push(format!("{row}: a unit's end, {:?} {:?}", w.units, w.topics));
        }
    }
    for (row, topic) in [
        ("cold-overlap-check", "host/pressure"),
        ("concierge.ensure", "subscriber/concierge/#"),
        ("lock-holders-check", "ref/#"),
        ("throttle-check", "ref/#"),
        ("pilgrimage-close", "ref/+/refs/heads/spira/#"),
    ] {
        let w = wake(row);
        if !w.topics.iter().any(|t| t == topic) {
            missing.push(format!("{row}: {topic}, {:?}", w.topics));
        }
    }
    for (row, file) in [
        ("failed-unit", "world.halted"),
        ("gate-silent", "world.draining"),
        ("idle-while-ready", "world.halted"),
    ] {
        let w = wake(row);
        if !w.files.iter().any(|f| f.ends_with(file)) {
            missing.push(format!("{row}: {file}, {:?}", w.files));
        }
    }
    for row in [
        "deploy-fault-check",
        "inbox-mail",
        "overrides",
        "queue-starved",
        "stale-ask-holds",
    ] {
        let w = wake(row);
        if w.files.is_empty() {
            missing.push(format!("{row}: no file is watched"));
        }
    }
    if !wake("bead-sweep").reads.contains(&"bias/") {
        missing.push("bead-sweep: bias/".to_string());
    }
    assert!(
        missing.is_empty(),
        "causes no longer declared: {missing:#?}"
    );
}

/// The period-less rows that ran in the second idle hour, after one to settle.
fn moved_in_an_idle_hour(store: &LcStore, settings: &Settings, views: bool) -> Vec<(String, u64)> {
    let regs = spira_runtime::registrations(settings);
    let periodless: Vec<String> = regs
        .iter()
        .filter(|r| {
            r.wake
                .as_ref()
                .is_some_and(|w| w.period_ms.is_none() && w.backstop_ms.is_none())
        })
        .map(|r| r.name.clone())
        .collect();
    assert!(periodless.len() > 10, "{periodless:?}");
    let logged = Arc::new(Logged {
        effects: Effects {
            world: settings.world.clone(),
            ..Effects::default()
        },
        said: Mutex::default(),
    });
    let clock = VirtualClock::new(1_700_000_000_000);
    let engine = Engine::open(MemJournal::new(), Arc::new(clock.clone()), regs, 7)
        .expect("the engine opens");
    let engine = if views {
        engine.with_sweep(MINUTE_MS, Arc::new(Rev))
    } else {
        engine.without_store_views("the store's socket refused")
    };
    let mut engine = engine.with_facts(Arc::new(runtime_host::facts::StoreFacts {
        lc_socket: store.socket().to_path_buf(),
        bound: runtime_host::facts::FETCH_BOUND,
    }));
    spira_runtime::start_causes(&mut engine, settings, 0);
    let mut driver = VirtualDriver::new(engine, clock.clone(), logged);
    let runs = |driver: &VirtualDriver| -> std::collections::BTreeMap<String, u64> {
        driver
            .engine()
            .status()
            .tasks
            .iter()
            .filter(|t| periodless.contains(&t.name))
            .map(|t| (t.name.clone(), t.runs_by_wake.values().sum()))
            .collect()
    };
    let settled = clock.now_ms() + 60 * MINUTE_MS;
    while driver.step(settled).expect("the loop runs") {}
    let before = runs(&driver);
    let hour = settled + 60 * MINUTE_MS;
    while driver.step(hour).expect("the loop runs") {}
    runs(&driver)
        .into_iter()
        .filter(|(n, r)| before[n] != *r)
        .map(|(n, r)| (n.clone(), r - before[&n]))
        .collect()
}
