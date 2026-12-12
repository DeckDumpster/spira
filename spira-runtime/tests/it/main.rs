// The engine path of the housekeeping worker: the service's own rows booted on the engine, their
// effects run by the service's `Effects`, which sends a request for an effect the worker declares
// to the program the host starts. The program is the built binary; only the clock is virtual.

#[macro_use]
extern crate spira_test_id;

use std::sync::Arc;

use runtime::host::{EffectRunner, VirtualDriver};
use runtime::ports::{Clock, VirtualClock};
use runtime::{Engine, MemJournal};
use std::sync::atomic::{AtomicBool, Ordering};

use runtime_host::programs::{Child, Hosted, Spawn, Started};
use spira_runtime::{tasks, Effects, Settings};

mod decider_facts;
mod engine_checks;
mod overrides;
#[path = "../support/settings.rs"]
mod settings;
mod sources_tailscale;
mod status_verbs;
mod store_ready;

const WORKER: &str = "worker-housekeeping";
const FAMILY: &str = "zz-engine-path";
const DAY_SECS: u64 = 86_400;
const OTHER_TASK: &str = "sweep.target";

fn settings() -> Settings {
    let fixture: toml::Table = spira_config::process::complete_fixture_text()
        .parse()
        .expect("complete.toml parses");
    Settings::from_lookup(&|k| {
        Ok(match k {
            "SPIRA_TASK_MODE_OVERRIDES" => String::new(),
            "SPIRA_POOL_CAP_CONTAINER" => "2".into(),
            "SPIRA_LC_LIFECYCLE_ON_STORE" => "0".into(),
            k if k.ends_with("_CALENDAR") => fixture["spira"][spira_config::registry::field_of(k)]
                .as_str()
                .ok_or_else(|| format!("{k} has no value in the complete fixture"))?
                .to_string(),
            _ => "300".into(),
        })
    })
    .expect("the settings resolve")
}

type Said = Vec<(String, Result<String, String>)>;

/// The service's effects, with what each answered kept, and the program taken away once the
/// observe has been answered when `drop_program` says so.
struct Logged {
    effects: Effects,
    said: std::sync::Mutex<Said>,
    gone: Arc<AtomicBool>,
    drop_program: bool,
}

impl runtime::host::EffectRunner for Logged {
    fn run(&self, key: &str, spec: &runtime::EffectSpec) -> Result<String, String> {
        let said = self.effects.run(key, spec);
        if self.drop_program && said.is_ok() && spec.name == "sweep.tsd.observe" {
            self.gone.store(true, Ordering::SeqCst);
        }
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

/// Starts the program once, with the config the test names; it then reads as exited when `gone` is set, and is not started again.
struct Once {
    dir: std::path::PathBuf,
    env: Vec<(&'static str, String)>,
    gone: Arc<AtomicBool>,
    started: AtomicBool,
}

struct Watched(std::process::Child, Arc<AtomicBool>);

impl Child for Watched {
    fn exited(&mut self) -> Option<String> {
        self.1
            .load(Ordering::SeqCst)
            .then(|| "taken away by the test".to_string())
            .or_else(|| self.0.try_wait().ok().flatten().map(|s| s.to_string()))
    }

    fn stop(&mut self, _: std::time::Duration) -> String {
        let _ = self.0.kill();
        self.0
            .wait()
            .map_or_else(|e| e.to_string(), |s| s.to_string())
    }
}

impl Spawn for Once {
    fn start(&self, program: &str) -> Result<Started, String> {
        if self.started.swap(true, Ordering::SeqCst) {
            return Err("it is not running".into());
        }
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().map_err(|e| e.to_string())?;
        let child = std::process::Command::new(self.dir.join(program))
            .envs(self.env.iter().map(|(k, v)| (*k, v.as_str())))
            .stdin(std::process::Stdio::from(std::os::fd::OwnedFd::from(
                theirs,
            )))
            .stdout(std::process::Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        Ok(Started {
            socket: ours,
            child: Box::new(Watched(child, self.gone.clone())),
        })
    }
}

struct Rev;

impl runtime::changes::Changes for Rev {
    fn rev(&self) -> Option<u64> {
        Some(1)
    }
}

struct World {
    _root: testkit::TempDir,
    family: std::path::PathBuf,
    toml: std::path::PathBuf,
    now_secs: u64,
}

fn world() -> World {
    let root = testkit::TempDir::new("housekeeping-engine-path");
    let run = root.path().join("run");
    std::fs::create_dir_all(run.join("tsd")).unwrap();
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let family = run.join("tsd").join(format!("{FAMILY}.jsonl"));
    let rows = [
        (now_secs - 20 * DAY_SECS, "old"),
        (now_secs - DAY_SECS, "young"),
    ]
    .map(|(ts, what)| format!("{{\"ts\":\"{}\",\"what\":\"{what}\"}}\n", tsd::iso_utc(ts)))
    .concat();
    std::fs::write(&family, rows).unwrap();
    let toml = spira_config::process::fixture_toml(
        root.path(),
        &[
            ("SPIRA_RUN", &run.to_string_lossy()),
            (
                "SPIRA_LC_SOCKET",
                &root.path().join("no-store.sock").to_string_lossy(),
            ),
            ("SPIRA_TSD_KEEP_DAYS", "7"),
            ("SPIRA_TSD_KEEP_DAYS_BY_FAMILY", ""),
        ],
    );
    World {
        _root: root,
        family,
        toml,
        now_secs,
    }
}

/// The two rows run through the engine for a day and a half of virtual time, their effects answered by `bin`'s program.
fn run_day(w: &World, bin: &std::path::Path, drop_program: bool) -> Said {
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let settings = settings();
    let registrations: Vec<_> = spira_runtime::registrations(&settings)
        .into_iter()
        .filter(|r| r.name == "sweep.tsd" || r.name == OTHER_TASK)
        .collect();
    assert_eq!(registrations.len(), 2);
    let gone = Arc::new(AtomicBool::new(false));
    let once = Once {
        dir: bin.to_path_buf(),
        env: vec![
            (
                spira_config::vtime::VAR,
                spira_config::vtime::wall_epoch().to_string(),
            ),
            (
                spira_config::process::TOML_ENV,
                w.toml.to_string_lossy().into_owned(),
            ),
            ("SPIRA_HOME", home.to_string_lossy().into_owned()),
        ],
        gone: gone.clone(),
        started: AtomicBool::new(false),
    };
    let programs =
        Hosted::new([WORKER.to_string()], Arc::new(once)).on_virtual_clock(VirtualClock::new(0));
    let programs = programs.running(
        WORKER,
        tasks::all()
            .flat_map(|t| t.effects.iter().map(|e| e.to_string()))
            .filter(|e| e.starts_with("sweep.tsd.") || e.starts_with("sweep.target.")),
    );
    let effects = Effects {
        programs: Some(Arc::new(programs)),
        ..Effects::default()
    };
    let logged = Arc::new(Logged {
        effects,
        said: Default::default(),
        gone,
        drop_program,
    });
    let clock = VirtualClock::new(w.now_secs * 1000);
    let start = clock.now_ms();
    let journal = MemJournal::new();
    let mut engine = Engine::open(journal.clone(), Arc::new(clock.clone()), registrations, 7)
        .expect("the engine opens")
        .with_sweep(60_000, Arc::new(Rev));
    spira_runtime::start_causes(&mut engine, &settings, 0);
    let mut driver = VirtualDriver::new(engine, clock, logged.clone());
    let until = start + 36 * 3_600_000;
    loop {
        let more = driver.step(until).expect("the loop runs");
        for name in ["sweep.tsd", OTHER_TASK] {
            driver.engine_mut().wake(name);
        }
        if !more {
            break;
        }
    }
    let said = logged.said.lock().unwrap().clone();
    said
}

#[test_id(tg6y1ru)]
#[test]
fn the_service_prunes_a_family_through_the_running_program_and_fails_the_request_naming_it_when_it_is_gone(
) {
    let w = world();
    let bin = testkit::bin_exe(WORKER);
    let bin = bin.parent().unwrap();

    let said = run_day(&w, bin, false);
    assert!(
        said.iter().any(|(n, r)| n == "sweep.tsd.prune"
            && r.as_deref() == Ok("zz-engine-path: kept 1, dropped 1")),
        "{said:#?}"
    );
    let kept = std::fs::read_to_string(&w.family).unwrap();
    assert!(
        kept.contains("young") && !kept.contains("\"old\""),
        "{kept}"
    );

    let w = world();
    let before = std::fs::read(&w.family).unwrap();
    let said = run_day(&w, bin, true);
    let prune = said
        .iter()
        .position(|(n, _)| n == "sweep.tsd.prune")
        .expect("the prune was asked");
    let why = said[prune].1.as_ref().unwrap_err();
    assert!(why.contains(WORKER), "{why}");
    assert_eq!(std::fs::read(&w.family).unwrap(), before);
    assert!(
        said[prune..]
            .iter()
            .any(|(n, _)| n == &format!("{OTHER_TASK}.observe")),
        "the other task's row was asked after the prune failed: {said:#?}"
    );
}

fn sweep_requests() -> [runtime::EffectSpec; 2] {
    let target = r#"{"repo":"no-such-repo","id":"sp-x","br":"spira/sp-x","tip":"abc"}"#;
    ["hel.sweep.content_on_base", "hel.sweep.close_on_land"]
        .map(|name| runtime::EffectSpec::keyed(name, "sp-x:abc", target, 5_000))
}

fn effects_over(w: &World, bin: &std::path::Path, start: bool) -> (Effects, Arc<AtomicBool>) {
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let gone = Arc::new(AtomicBool::new(false));
    let once = Once {
        dir: bin.to_path_buf(),
        env: vec![
            (
                spira_config::vtime::VAR,
                spira_config::vtime::wall_epoch().to_string(),
            ),
            (
                spira_config::process::TOML_ENV,
                w.toml.to_string_lossy().into_owned(),
            ),
            ("SPIRA_HOME", home.to_string_lossy().into_owned()),
        ],
        gone: gone.clone(),
        started: AtomicBool::new(!start),
    };
    let programs =
        Hosted::new([WORKER.to_string()], Arc::new(once)).on_virtual_clock(VirtualClock::new(0));
    let programs = programs.running(
        WORKER,
        tasks::all()
            .flat_map(|t| t.effects.iter().map(|e| e.to_string()))
            .filter(|e| e.starts_with("hel.sweep.")),
    );
    (
        Effects {
            programs: Some(Arc::new(programs)),
            ..Effects::default()
        },
        gone,
    )
}

#[test_id(thsw8pr)]
#[test]
fn hel_sweeps_two_scheduler_run_requests_are_answered_by_the_running_program_and_fail_naming_it_when_it_is_not(
) {
    let w = world();
    let bin = testkit::bin_exe(WORKER);
    let bin = bin.parent().unwrap();

    let (effects, _gone) = effects_over(&w, bin, true);
    for spec in sweep_requests() {
        let why = effects.run(&spec.key, &spec).unwrap_err();
        assert!(
            why.contains("no configured checkout"),
            "the program answered {}: {why}",
            spec.name
        );
    }

    let (effects, gone) = effects_over(&w, bin, false);
    gone.store(true, Ordering::SeqCst);
    for spec in sweep_requests() {
        let why = effects.run(&spec.key, &spec).unwrap_err();
        assert!(why.contains(WORKER), "{}: {why}", spec.name);
    }
}
