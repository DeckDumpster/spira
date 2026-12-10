// The engine path of the git worker: gate.worker's row booted on the engine, its effects run by the
// service's `Effects`, which sends the queue's reads and moves to the program the host starts. The
// program is the built binary and the gate queue a temporary run directory; only the clock is
// virtual.

#[macro_use]
extern crate spira_test_id;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use runtime::host::VirtualDriver;
use runtime::ports::VirtualClock;
use runtime::{Engine, MemJournal};
use runtime_host::programs::{Child, Hosted, Spawn, Started};
use spira_runtime::{Effects, Settings};

const WORKER: &str = "worker-git";
const HOME_REPO: &str = "fixture-home";
const TASK: &str = tasks_sentinel::gate_worker::NAME;
const OTHER_TASK: &str = runtime::heartbeat::NAME;

fn settings() -> Settings {
    let fixture: toml::Table = spira_config::process::complete_fixture_text()
        .parse()
        .expect("complete.toml parses");
    Settings::from_lookup(&|k| {
        Ok(match k {
            "SPIRA_TASK_MODE_OVERRIDES" => String::new(),
            "SPIRA_POOL_CAP_CONTAINER" => "2".into(),
            "SPIRA_LC_LIFECYCLE_ON_STORE" => "0".into(),
            "SPIRA_RUNTIME_HEARTBEAT_URL" => String::new(),
            "SPIRA_CERTIFY_PAR" => "1".into(),
            k if k.ends_with("_CALENDAR") => fixture["spira"][spira_config::registry::field_of(k)]
                .as_str()
                .ok_or_else(|| format!("{k} has no value in the complete fixture"))?
                .to_string(),
            _ => "300".into(),
        })
    })
    .expect("the settings resolve")
}

type Said = Vec<(String, String, Result<String, String>)>;

/// The service's effects, with what each was asked and answered kept.
struct Logged {
    effects: Effects,
    said: std::sync::Mutex<Said>,
}

impl runtime::host::EffectRunner for Logged {
    fn run(&self, key: &str, spec: &runtime::EffectSpec) -> Result<String, String> {
        let said = self.effects.run(key, spec);
        self.said
            .lock()
            .unwrap()
            .push((spec.name.clone(), spec.input.clone(), said.clone()));
        said
    }

    fn class(&self, spec: &runtime::EffectSpec) -> runtime::pools::EffectClass {
        self.effects.class(spec)
    }
}

/// Starts the program once with the config the test names, or never when `running` is false.
struct Once {
    dir: std::path::PathBuf,
    env: Vec<(&'static str, String)>,
    started: AtomicBool,
}

struct Watched(std::process::Child);

impl Child for Watched {
    fn exited(&mut self) -> Option<String> {
        self.0.try_wait().ok().flatten().map(|s| s.to_string())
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
            .env_clear()
            .envs(self.env.iter().map(|(k, v)| (*k, v.as_str())))
            .stdin(std::process::Stdio::from(std::os::fd::OwnedFd::from(
                theirs,
            )))
            .stdout(std::process::Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        Ok(Started {
            socket: ours,
            child: Box::new(Watched(child)),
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
    root: testkit::TempDir,
    toml: std::path::PathBuf,
}

impl World {
    fn gate(&self, dir: &str) -> Vec<String> {
        let mut v: Vec<String> =
            std::fs::read_dir(self.root.path().join("run/gate-worker").join(dir))
                .map(|rd| {
                    rd.flatten()
                        .map(|e| e.file_name().to_string_lossy().into_owned())
                        .collect()
                })
                .unwrap_or_default();
        v.sort();
        v
    }
}

/// A run directory whose gate queue holds one job, and the program's config naming it.
fn world() -> World {
    let root = testkit::TempDir::new("git-engine-path");
    let run = root.path().join("run");
    std::fs::create_dir_all(&run).unwrap();
    let job = landing_pass::gateq::Job::new(HOME_REPO, "feature", "sp-queued", "abc123", false);
    assert!(landing_pass::gateq::GateQueue::new(&run)
        .enqueue(&job)
        .unwrap());
    let repos = root.path().join("repos");
    std::fs::create_dir_all(repos.join(HOME_REPO)).unwrap();
    let map = spira_config::process::fixture_repo_map(&repos, &[HOME_REPO]);
    let toml = spira_config::process::fixture_toml(
        root.path(),
        &[
            ("SPIRA_RUN", &run.to_string_lossy()),
            (
                "SPIRA_LC_SOCKET",
                &root.path().join("no-store.sock").to_string_lossy(),
            ),
            ("SPIRA_REPO_MAP", &map.to_string_lossy()),
            ("SPIRA_HOME_REPO", HOME_REPO),
            ("SPIRA_CERTIFY_PAR", "1"),
            (runtime::units::UNITS_KEY, "scripted"),
            ("SPIRA_METRICS_ENDPOINT", ""),
        ],
    );
    World { root, toml }
}

/// The two rows run through the engine for an hour of virtual time, with the program running or
/// never started.
fn run_rows(w: &World, running: bool) -> Said {
    drive(w, running, &[TASK, OTHER_TASK], None)
}

/// `rows` run through the engine for an hour of virtual time, after the service is asked for
/// `asked`, with the program running or never started.
fn drive(w: &World, running: bool, rows: &[&str], asked: Option<runtime::EffectSpec>) -> Said {
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let settings = settings();
    let registrations: Vec<_> = spira_runtime::registrations(&settings)
        .into_iter()
        .filter(|r| rows.contains(&r.name.as_str()))
        .collect();
    assert_eq!(registrations.len(), rows.len());
    let bin = testkit::bin_exe(WORKER);
    let once = Once {
        dir: bin.parent().unwrap().to_path_buf(),
        env: vec![
            (
                spira_config::process::TOML_ENV,
                w.toml.to_string_lossy().into_owned(),
            ),
            ("SPIRA_HOME", home.to_string_lossy().into_owned()),
            ("PATH", std::env::var("PATH").unwrap_or_default()),
        ],
        started: AtomicBool::new(!running),
    };
    let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
    let ours = declared.into_iter().find(|d| d.program == WORKER).unwrap();
    let programs = Hosted::new([WORKER.to_string()], Arc::new(once)).running(WORKER, ours.effects);
    let logged = Arc::new(Logged {
        effects: Effects {
            programs: Some(Arc::new(programs)),
            ..Effects::default()
        },
        said: Default::default(),
    });
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let clock = VirtualClock::new(now_ms);
    let journal = MemJournal::new();
    let mut engine = Engine::open(journal, Arc::new(clock.clone()), registrations, 7)
        .expect("the engine opens")
        .with_sweep(60_000, Arc::new(Rev));
    spira_runtime::start_causes(&mut engine, &settings, 0);
    if let Some(spec) = asked {
        let _ = runtime::host::EffectRunner::run(&*logged, &spec.key, &spec);
    }
    let mut driver = VirtualDriver::new(engine, clock, logged.clone());
    let until = now_ms + 3_600_000;
    loop {
        let more = driver.step(until).expect("the loop runs");
        for name in rows {
            driver.engine_mut().wake(name);
        }
        if !more {
            break;
        }
    }
    let said = logged.said.lock().unwrap().clone();
    said
}

fn asked<'a>(said: &'a Said, name: &str) -> Vec<&'a (String, String, Result<String, String>)> {
    said.iter().filter(|(n, _, _)| n == name).collect()
}

#[test_id(tcboqas)]
#[test]
fn the_service_claims_a_queued_gate_job_through_the_running_program_and_fails_the_read_naming_it_when_it_is_not_running(
) {
    use tasks_sentinel::gate_worker::{CLAIM, OBSERVE};

    let w = world();
    let queued = w.gate("inbox");
    assert_eq!(queued.len(), 1);
    let said = run_rows(&w, true);
    assert!(
        asked(&said, OBSERVE)
            .first()
            .is_some_and(|(_, _, r)| r.is_ok()),
        "{said:#?}"
    );
    let claimed = asked(&said, CLAIM);
    assert!(
        claimed
            .first()
            .is_some_and(|(_, _, r)| r.as_ref().is_ok_and(|s| s.starts_with("slot 0 claimed"))),
        "{said:#?}"
    );
    assert!(w.gate("inbox").is_empty(), "the program moved the job");

    let w = world();
    let said = run_rows(&w, false);
    let why = asked(&said, OBSERVE)
        .first()
        .and_then(|(_, _, r)| r.as_ref().err())
        .unwrap_or_else(|| panic!("{said:#?}"))
        .clone();
    assert!(why.contains(WORKER), "{why}");
    assert!(asked(&said, CLAIM).is_empty(), "{said:#?}");
    assert_eq!(w.gate("inbox"), queued, "the queue is untouched");
    assert!(
        !asked(&said, runtime::heartbeat::PING).is_empty(),
        "the other task's row still ran: {said:#?}"
    );
}

/// What batcher.local asks to keep a certify leg's output, as its machine asks it.
fn keep_certify_output() -> runtime::EffectSpec {
    use tasks_batcher::batcher_local as bl;
    let kept = bl::certify_output_file("round-1", 2);
    let leg = bl::Leg {
        repo: HOME_REPO.into(),
        key: kept.clone(),
        why: "gate: no verdict, no suite\n".into(),
        ..Default::default()
    };
    runtime::EffectSpec::keyed(
        bl::KEEP_CERTIFY_OUTPUT,
        kept,
        serde_json::to_string(&leg).unwrap(),
        5_000,
    )
}

#[test_id(t2u2uox)]
#[test]
fn batcher_local_keeps_a_certify_output_through_the_running_program_and_fails_naming_it_when_it_is_not_running(
) {
    use tasks_batcher::batcher_local::KEEP_CERTIFY_OUTPUT;

    let w = world();
    let kept = w.root.path().join("run/rounds/round-1.certify-2.out");
    let said = drive(&w, true, &[OTHER_TASK], Some(keep_certify_output()));
    assert_eq!(
        asked(&said, KEEP_CERTIFY_OUTPUT)
            .first()
            .map(|(_, _, r)| r.clone()),
        Some(Ok("{}".into())),
        "{said:#?}"
    );
    assert_eq!(
        std::fs::read_to_string(&kept).unwrap(),
        "gate: no verdict, no suite\n"
    );

    let w = world();
    let kept = w.root.path().join("run/rounds/round-1.certify-2.out");
    let said = drive(&w, false, &[OTHER_TASK], Some(keep_certify_output()));
    let why = asked(&said, KEEP_CERTIFY_OUTPUT)
        .first()
        .and_then(|(_, _, r)| r.as_ref().err())
        .unwrap_or_else(|| panic!("{said:#?}"))
        .clone();
    assert!(why.contains(WORKER), "{why}");
    assert!(!kept.exists(), "nothing is written");
    assert!(
        !asked(&said, runtime::heartbeat::PING).is_empty(),
        "the other task's row still ran: {said:#?}"
    );
}
