// The backup-age watcher's engine path: its row booted on the engine with another, the stamps read
// by the built host program, the mail it decides answered here and kept.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use runtime::host::VirtualDriver;
use runtime::ports::{Clock, VirtualClock};
use runtime::{Engine, Executor, MemJournal};

use deciders::watch_backup_age as backup_age;
use runtime_host::programs::Hosted;
use spira_runtime::Effects;
use task_kernel::alert::Alert;
use testkit::lc_store::LcStore;

use crate::{fixture, settings_with, Program, Rev, OTHER_EFFECT, OTHER_TASK, PROGRAM};

/// Pinned away from the shipped default, so a reader that ignores the key is seen.
const MAX_AGE_S: u64 = 7_200;

type Said = Vec<(String, Result<String, String>)>;

/// The service's effects, the backup-age mail kept instead of sent.
struct Logged {
    effects: Effects,
    said: Mutex<Said>,
    mailed: Mutex<Vec<Alert>>,
}

impl runtime::host::EffectRunner for Logged {
    fn run(&self, key: &str, spec: &runtime::EffectSpec) -> Result<String, String> {
        let said = if spec.name == OTHER_EFFECT {
            Ok("{}".into())
        } else if spec.name == backup_age::MAIL {
            let alert: Alert = serde_json::from_str(&spec.input).map_err(|e| e.to_string())?;
            self.mailed.lock().unwrap().push(alert);
            Ok("sent".into())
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

fn epoch_s() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// The two rows through the engine for an hour of virtual time, over a run directory no backup
/// timer touches, whose drill passed now: what each effect answered, and every mail the watcher
/// sent. `stamp_age` is how old the one store's backup stamp is, none when it has none.
fn run_hour(up: bool, halted: bool, stamp_age: Option<u64>) -> (Said, Vec<Alert>) {
    let store = LcStore::serving("host-backup-age-engine-path");
    let root = testkit::TempDir::new("host-backup-age");
    let run = root.path().join("run");
    std::fs::create_dir_all(run.join("lc-backup/a")).unwrap();
    let now = epoch_s();
    if let Some(age) = stamp_age {
        std::fs::write(run.join("lc-backup.a.ok"), format!("{}\n", now - age)).unwrap();
    }
    std::fs::write(run.join("lc-backup/a/drill.ok"), format!("{now}\n")).unwrap();
    let max_age = MAX_AGE_S.to_string();
    let toml = spira_config::process::fixture_toml(
        root.path(),
        &[
            ("SPIRA_RUN", &run.to_string_lossy()),
            ("SPIRA_LC_SOCKET", &store.socket().to_string_lossy()),
            ("SPIRA_LC_BACKUP_URL", "s3-backups"),
            ("SPIRA_LC_BACKUP_DB", "a"),
            ("SPIRA_LC_BACKUP_MAX_AGE", &max_age),
            ("SPIRA_LC_STORE_PATH", ""),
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
    let settings = settings_with(&[("SPIRA_LC_BACKUP_MAX_AGE", &max_age)]);
    let registrations: Vec<_> = spira_runtime::registrations(&settings)
        .into_iter()
        .filter(|r| r.name == backup_age::NAME || r.name == OTHER_TASK)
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
        mailed: Default::default(),
    });
    let clock = VirtualClock::new(1_000_000);
    let start = clock.now_ms();
    let journal = MemJournal::new();
    let mut engine = Engine::open(journal.clone(), Arc::new(clock.clone()), registrations, 7)
        .expect("the engine opens")
        .with_sweep(60_000, Arc::new(Rev))
        .with_facts(Arc::new(crate::WithQueue::alone()));
    if halted {
        engine
            .submit(
                "halt",
                runtime::HALT_STREAM,
                runtime::EventKind::new(runtime::SCHEDULER_HALTED, "test"),
            )
            .expect("the halt is taken");
    }
    spira_runtime::start_causes(&mut engine, &settings, 0);
    let mut driver = VirtualDriver::new(engine, clock, logged.clone());
    let until = start + 3_600_000;
    loop {
        let more = driver.step(until).expect("the loop runs");
        for name in [backup_age::NAME, OTHER_TASK] {
            driver.engine_mut().wake(name);
        }
        if !more {
            break;
        }
    }
    let said = logged.said.lock().unwrap().clone();
    let mailed = logged.mailed.lock().unwrap().clone();
    (said, mailed)
}

#[test_id(tzcenz1)]
#[test]
fn a_stale_backup_stamp_read_by_the_running_program_mails_red_once() {
    let (said, mailed) = run_hour(true, false, Some(MAX_AGE_S + 600));
    let observes = said
        .iter()
        .filter(|(n, r)| n == backup_age::OBSERVE && r.is_ok())
        .count();
    assert!(observes > 1, "{said:#?}");
    let [red] = &mailed[..] else {
        panic!("one mail: {mailed:#?}")
    };
    assert_eq!(red.mailbox, backup_age::MAILBOX);
    assert!(
        red.subject.contains(&format!(
            "RED: a store has no good backup within {MAX_AGE_S}s"
        )),
        "{}",
        red.subject
    );
    assert!(red.subject.contains("a: stale"), "{}", red.subject);
}

#[test_id(tfuggd4)]
#[test]
fn with_the_backup_timer_never_started_and_spira_halted_the_report_is_still_mailed() {
    for (stamp_age, measured) in [(None, "a: never"), (Some(MAX_AGE_S + 600), "a: stale")] {
        let (_, mailed) = run_hour(true, true, stamp_age);
        let [red] = &mailed[..] else {
            panic!("one mail for {stamp_age:?}: {mailed:#?}")
        };
        assert!(red.subject.contains("no good backup"), "{}", red.subject);
        assert!(red.subject.contains(measured), "{}", red.subject);
        assert!(
            red.subject.contains("test-registry: never"),
            "{}",
            red.subject
        );
    }
}

#[test_id(tiqtooj)]
#[test]
fn with_the_program_not_running_the_observe_fails_naming_it_nothing_is_mailed_and_another_row_runs()
{
    let (said, mailed) = run_hour(false, false, Some(MAX_AGE_S + 600));
    let observe = said
        .iter()
        .position(|(n, _)| n == backup_age::OBSERVE)
        .expect("the observe was asked");
    let why = said[observe].1.as_ref().unwrap_err();
    assert!(why.contains(PROGRAM), "{why}");
    assert!(mailed.is_empty(), "{mailed:#?}");
    assert!(
        said[observe..]
            .iter()
            .any(|(n, r)| n == OTHER_EFFECT && r.is_ok()),
        "the other task's row ran after the observe failed: {said:#?}"
    );
}
