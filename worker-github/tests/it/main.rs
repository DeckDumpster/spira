// The engine path of the GitHub worker: deploy.verdict's row booted on the engine, its effects run
// by the service's `Effects`, which sends the observe to the program the host starts. The program
// is the built binary and GitHub is a local listener; only the clock is virtual.

#[macro_use]
extern crate spira_test_id;

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use runtime::host::VirtualDriver;
use runtime::ports::VirtualClock;
use runtime::{Engine, MemJournal};
use runtime_host::programs::{Child, Hosted, Spawn, Started};
use spira_runtime::{Effects, Settings};

mod intake;
mod watch_runtime;

const WORKER: &str = "worker-github";
const HOME_REPO: &str = "fixture-home";
const TASK: &str = "deploy.verdict";
const OTHER_TASK: &str = runtime_watchers::checks::wake_audit::NAME;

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

/// GitHub as the forge client reads it: the home repo's newest daily acceptance run is red, and
/// every other route is not found. Each acceptance listing served is counted.
fn github(listed: Arc<AtomicUsize>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a local port");
    let api = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut request = String::new();
            let _ = reader.read_line(&mut request);
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                line.clear();
            }
            let (status, body) = if request.contains("acceptance-daily.yml/runs") {
                listed.fetch_add(1, Ordering::SeqCst);
                let run = serde_json::json!({ "workflow_runs": [{
                    "id": 7, "status": "completed", "conclusion": "failure",
                    "created_at": "2026-12-01T00:00:00Z", "updated_at": "2026-12-01T00:10:00Z",
                    "html_url": "run-7", "head_sha": "feedface"
                }]});
                ("200 OK", run.to_string())
            } else {
                ("404 Not Found", "{}".to_string())
            };
            let mut conn = conn;
            let _ = write!(
                conn,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    api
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
    listed: Arc<AtomicUsize>,
}

fn world() -> World {
    world_of(&[])
}

/// [`world`], with each of `more` (a repository name and its forge slug) registered beside the home.
fn world_of(more: &[(&str, &str)]) -> World {
    let root = testkit::TempDir::new("github-engine-path");
    let run = root.path().join("run");
    std::fs::create_dir_all(&run).unwrap();
    let repos = root.path().join("repos");
    let all: Vec<(&str, &str)> = [(HOME_REPO, "org/app")]
        .into_iter()
        .chain(more.iter().copied())
        .collect();
    let names: Vec<&str> = all.iter().map(|(name, _)| *name).collect();
    for (name, slug) in &all {
        let git = repos.join(name).join(".git");
        std::fs::create_dir_all(&git).unwrap();
        std::fs::write(
            git.join("config"),
            format!("[remote \"origin\"]\n\turl = https://github.com/{slug}.git\n"),
        )
        .unwrap();
    }
    let map = spira_config::process::fixture_repo_map(&repos, &names);
    let listed = Arc::new(AtomicUsize::new(0));
    let api = github(listed.clone());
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
            ("SPIRA_GH_API", &api),
            ("SPIRA_BROKER_GH_TOKEN", "fixture-token"),
            ("SPIRA_METRICS_ENDPOINT", ""),
        ],
    );
    World { root, toml, listed }
}

/// The two rows run through the engine for two hours of virtual time, with the program running
/// or never started.
/// The program started once over `w`'s config, or never when `started` is already set.
fn once_over(w: &World, started: AtomicBool) -> Once {
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let bin = testkit::bin_exe(WORKER);
    Once {
        dir: bin.parent().unwrap().to_path_buf(),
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
            ("PATH", std::env::var("PATH").unwrap_or_default()),
        ],
        started,
    }
}

fn run_rows(w: &World, running: bool) -> Said {
    let settings = settings();
    let registrations: Vec<_> = spira_runtime::registrations(&settings)
        .into_iter()
        .filter(|r| r.name == TASK || r.name == OTHER_TASK)
        .collect();
    assert_eq!(registrations.len(), 2);
    let once = once_over(w, AtomicBool::new(!running));
    let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
    let ours = declared.into_iter().find(|d| d.program == WORKER).unwrap();
    let programs = Hosted::new([WORKER.to_string()], Arc::new(once))
        .on_virtual_clock(VirtualClock::new(0))
        .running(WORKER, ours.effects);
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
    let mut driver = VirtualDriver::new(engine, clock, logged.clone());
    let until = now_ms + 2 * 3_600_000;
    loop {
        let more = driver.step(until).expect("the loop runs");
        for name in [TASK, OTHER_TASK] {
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

#[test_id(tnnkhp4)]
#[test]
fn the_service_judges_a_red_acceptance_run_through_the_running_program_and_fails_the_read_naming_it_when_it_is_not_running(
) {
    let w = world();
    let said = run_rows(&w, true);
    let observed = asked(&said, "deploy.verdict.observe");
    assert!(
        observed.first().is_some_and(|(_, _, r)| r.is_ok()),
        "{said:#?}"
    );
    assert!(w.listed.load(Ordering::SeqCst) >= 1);
    let red = asked(&said, task_kernel::answers::WATCH_PUBLISH);
    assert!(
        red.iter()
            .any(|(_, input, _)| input.contains("ACCEPTANCE RED [fixture-home]")),
        "{said:#?}"
    );

    let w = world();
    let said = run_rows(&w, false);
    let observed = asked(&said, "deploy.verdict.observe");
    let why = observed
        .first()
        .and_then(|(_, _, r)| r.as_ref().err())
        .unwrap_or_else(|| panic!("{said:#?}"));
    assert!(why.contains(WORKER), "{why}");
    assert_eq!(w.listed.load(Ordering::SeqCst), 0);
    assert!(
        !asked(&said, task_kernel::answers::WATCH_PUBLISH)
            .iter()
            .any(|(_, input, _)| input.contains("ACCEPTANCE RED [fixture-home]")),
        "{said:#?}"
    );
    assert!(
        !asked(&said, runtime_watchers::checks::wake_audit::READS).is_empty(),
        "the other task's row still ran: {said:#?}"
    );
}
