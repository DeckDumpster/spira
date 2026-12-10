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

const CHECKS: [&str; 3] = ["heartbeat", "topic-feed", "wake-audit"];
const MINUTE_MS: u64 = 60_000;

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

pub(crate) fn settings_over(store: &LcStore, run: &std::path::Path) -> Settings {
    let fixture: toml::Table = spira_config::process::complete_fixture_text()
        .parse()
        .expect("complete.toml parses");
    Settings::from_lookup(&|k| {
        Ok(match k {
            "SPIRA_TASK_MODE_OVERRIDES" => String::new(),
            "SPIRA_POOL_CAP_CONTAINER" => "2".into(),
            "SPIRA_LC_LIFECYCLE_ON_STORE" => "0".into(),
            "SPIRA_RUNTIME_HEARTBEAT_URL" => String::new(),
            "SPIRA_RUNTIME_HEARTBEAT_SECS" => "60".into(),
            "SPIRA_RUNTIME_SWEEP_SECS" => "60".into(),
            "SPIRA_LC_SOCKET" => store.socket().to_string_lossy().into_owned(),
            "SPIRA_RUN" => run.to_string_lossy().into_owned(),
            k if k.ends_with("_CALENDAR") => fixture["spira"][spira_config::registry::field_of(k)]
                .as_str()
                .ok_or_else(|| format!("{k} has no value in the complete fixture"))?
                .to_string(),
            _ => "300".into(),
        })
    })
    .expect("the settings resolve")
}

#[test_id(t1bznok)]
#[test]
fn the_status_lists_the_engine_checks_with_their_runs_and_none_among_its_tasks_and_a_check_reaches_the_store(
) {
    let store = LcStore::serving("engine-checks");
    let root = testkit::TempDir::new("engine-checks");
    let settings = settings_over(&store, root.path());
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
