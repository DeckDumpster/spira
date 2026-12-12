// The off-box watcher's engine path: its row booted on the engine with another, the ship directory
// read by the built host program.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use runtime::host::VirtualDriver;
use runtime::ports::{Clock, VirtualClock};
use runtime::{Engine, MemJournal};

use deciders::watch_off_box as off_box;
use runtime_host::programs::Hosted;
use spira_runtime::Effects;
use testkit::lc_store::LcStore;

use crate::{fixture, settings_with, Program, Rev, OTHER_EFFECT, OTHER_TASK, PROGRAM};

type Said = Vec<(String, Result<String, String>)>;

/// The service's effects with what each answered kept.
struct Logged {
    effects: Effects,
    said: Mutex<Said>,
}

impl runtime::host::EffectRunner for Logged {
    fn run(&self, key: &str, spec: &runtime::EffectSpec) -> Result<String, String> {
        let said = if spec.name == OTHER_EFFECT {
            Ok("{}".into())
        } else {
            self.effects.run(key, spec)
        };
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

const SHIPPED: u64 = 4_242;

/// The two rows through the engine for an hour of virtual time over a ship directory whose marker
/// names revision `SHIPPED`: what each effect answered.
fn run_hour(up: bool) -> Said {
    let store = LcStore::serving("host-off-box-engine-path");
    let root = testkit::TempDir::new("host-off-box");
    let run = root.path().join("run");
    let ship = root.path().join("ship-elsewhere");
    std::fs::create_dir_all(&ship).unwrap();
    std::fs::write(ship.join("shipped"), format!("{SHIPPED}\n")).unwrap();
    let ship_dir = ship.to_string_lossy().into_owned();
    let toml = spira_config::process::fixture_toml(
        root.path(),
        &[
            ("SPIRA_RUN", &run.to_string_lossy()),
            ("SPIRA_LC_SOCKET", &store.socket().to_string_lossy()),
            (off_box::DIR_KEY, &ship_dir),
            (off_box::URL_KEY, "s3-ship"),
            (runtime::units::UNITS_KEY, "scripted"),
        ],
    );
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let env = vec![
        (
            spira_config::vtime::VAR,
            spira_config::vtime::wall_epoch().to_string(),
        ),
        (
            spira_config::process::TOML_ENV,
            toml.to_string_lossy().into_owned(),
        ),
        ("SPIRA_HOME", home.to_string_lossy().into_owned()),
        ("PATH", std::env::var("PATH").unwrap_or_default()),
    ];
    let named: BTreeMap<String, String> = env
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    spira_config::process::config_with(&named).expect("the scheduler's config resolves");
    let settings = settings_with(&[(off_box::DIR_KEY, &ship_dir), (off_box::URL_KEY, "s3-ship")]);
    let registrations: Vec<_> = spira_runtime::registrations(&settings)
        .into_iter()
        .filter(|r| r.name == off_box::NAME || r.name == OTHER_TASK)
        .collect();
    assert_eq!(registrations.len(), 2);
    let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
    let effects = declared
        .into_iter()
        .find(|d| d.program == PROGRAM)
        .map(|d| d.effects)
        .unwrap_or_default();
    let programs = Hosted::new([PROGRAM.to_string()], Arc::new(Program { env, up }))
        .on_virtual_clock(VirtualClock::new(0))
        .running(PROGRAM, effects);
    let world = task_kernel::world::World {
        lc_socket: store.socket().to_path_buf(),
        ask_label: fixture("SPIRA_ASK_LABEL"),
        run_dir: run,
        ..Default::default()
    };
    let logged = Arc::new(Logged {
        effects: Effects {
            world,
            programs: Some(Arc::new(programs)),
            ..Effects::default()
        },
        said: Default::default(),
    });
    let clock = VirtualClock::new(1_000_000);
    let start = clock.now_ms();
    let mut engine = Engine::open(MemJournal::new(), Arc::new(clock.clone()), registrations, 7)
        .expect("the engine opens")
        .with_sweep(60_000, Arc::new(Rev))
        .with_facts(Arc::new(crate::WithQueue::alone()));
    spira_runtime::start_causes(&mut engine, &settings, 0);
    let mut driver = VirtualDriver::new(engine, clock, logged.clone());
    let until = start + 3_600_000;
    loop {
        let more = driver.step(until).expect("the loop runs");
        for name in [off_box::NAME, OTHER_TASK] {
            driver.engine_mut().wake(name);
        }
        if !more {
            break;
        }
    }
    let said = logged.said.lock().unwrap().clone();
    said
}

#[test_id(t6nqk4v)]
#[test]
fn the_ship_directory_is_observed_by_the_running_program() {
    let said = run_hour(true);
    let seen = said
        .iter()
        .find(|(n, _)| n == off_box::OBSERVE)
        .unwrap_or_else(|| panic!("the observe was asked: {said:#?}"));
    let body = seen.1.as_ref().unwrap_or_else(|e| panic!("{e}"));
    assert!(body.contains(&SHIPPED.to_string()), "{body}");
}

#[test_id(tfephwd)]
#[test]
fn with_the_program_not_running_the_observe_fails_naming_it_and_another_row_runs() {
    let said = run_hour(false);
    let observe = said
        .iter()
        .position(|(n, _)| n == off_box::OBSERVE)
        .expect("the observe was asked");
    let why = said[observe].1.as_ref().unwrap_err();
    assert!(why.contains(PROGRAM), "{why}");
    assert!(
        said[observe..]
            .iter()
            .any(|(n, r)| n == OTHER_EFFECT && r.is_ok()),
        "the other task's row ran after the observe failed: {said:#?}"
    );
}
