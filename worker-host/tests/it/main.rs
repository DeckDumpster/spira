// The engine path of the host program: the scheduler's own rows booted on the engine, their effects
// run by the service's `Effects`, which sends a request for an effect the program declares to the
// program the host starts. The program is the built binary; only the clock is virtual. The asks
// live in the content database, which has no throwaway instance here: the ask is listed from a
// table in place of the store's content list, its close is answered from the table, and the other
// row reads a throwaway lifecycle store.

#[macro_use]
extern crate spira_test_id;

mod apart;
mod attempts;
mod backup_age;
mod bead_sweep;
mod flow_watch;
mod hold_sweep;
mod intake;
mod off_box;
mod overrides;
mod pending;
mod reconcile;
mod sentinel_call;
mod slay_attempts;
mod watchers;
mod writer_grants;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use runtime::host::VirtualDriver;
use runtime::ports::{Clock, VirtualClock};
use runtime::{Engine, MemJournal};

use deciders::asks_verify;
use runtime_host::programs::{Child, Hosted, Spawn, Started};
use spira_runtime::{Effects, Settings};
use testkit::lc_store::LcStore;

pub(crate) const PROGRAM: &str = "worker-host";
const ASK: &str = "sp-ask1";
pub(crate) const OTHER_TASK: &str = "broker.exec";
/// The other task's request: one the scheduler-side harness answers itself, so it runs whichever
/// program is up.
pub(crate) const OTHER_EFFECT: &str = deciders::broker_exec::RUN;

pub(crate) fn fixture(key: &str) -> String {
    let fixture: toml::Table = spira_config::process::complete_fixture_text()
        .parse()
        .expect("complete.toml parses");
    fixture["spira"][spira_config::registry::field_of(key)]
        .as_str()
        .unwrap_or_else(|| panic!("{key} has no value in the complete fixture"))
        .to_string()
}

pub(crate) fn settings() -> Settings {
    settings_with(&[])
}

/// [`settings`], the scheduler's reading of the keys in `pinned` being the value given.
pub(crate) fn settings_with(pinned: &[(&str, &str)]) -> Settings {
    Settings::from_lookup(&|k| {
        if let Some((_, v)) = pinned.iter().find(|(key, _)| *key == k) {
            return Ok(v.to_string());
        }
        Ok(match k {
            "SPIRA_TASK_MODE_OVERRIDES" => String::new(),
            "SPIRA_POOL_CAP_CONTAINER" => "2".into(),
            "SPIRA_LC_LIFECYCLE_ON_STORE" => "0".into(),
            "SPIRA_ASK_LABEL" => fixture(k),
            k if k.ends_with("_CALENDAR") => fixture(k),
            _ => "300".into(),
        })
    })
    .expect("the settings resolve")
}

type Said = Vec<(String, Result<String, String>)>;

/// The service's effects, with what each answered kept, and one open ask held in a table.
struct Logged {
    effects: Effects,
    said: Mutex<Said>,
    closed: AtomicBool,
}

impl Logged {
    fn asks(&self, spec: &runtime::EffectSpec) -> Option<Result<String, String>> {
        match spec.name.as_str() {
            asks_verify::CLOSE => {
                self.closed.store(true, Ordering::SeqCst);
                Some(Ok(ASK.into()))
            }
            _ => None,
        }
    }
}

/// The store's facts with the ask the table holds, listed while it is open.
struct Listed(Arc<Logged>);

impl runtime::facts::FactSource for Listed {
    fn fetch(&self, _: &str, _: &[decider::Ask]) -> Result<decider::Facts, String> {
        let open = !self.0.closed.load(Ordering::SeqCst);
        let rows: Vec<serde_json::Value> = open
            .then(|| {
                serde_json::json!({
                    "id": ASK,
                    "issue_type": "task",
                    "labels": [fixture("SPIRA_ASK_LABEL")],
                    "description": "VERIFY: true",
                })
            })
            .into_iter()
            .collect();
        Ok(decider::Facts {
            reads: [(
                asks_verify::ASKS.to_string(),
                serde_json::Value::from(rows).to_string(),
            )]
            .into(),
            ..decider::Facts::default()
        })
    }
}

impl runtime::host::EffectRunner for Logged {
    fn run(&self, key: &str, spec: &runtime::EffectSpec) -> Result<String, String> {
        let said = (spec.name == OTHER_EFFECT)
            .then(|| Ok("{}".to_string()))
            .or_else(|| self.asks(spec))
            .unwrap_or_else(|| self.effects.run(key, spec));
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

/// Starts the built program with the config the test names, or, when `up` is false, cannot.
pub(crate) struct Program {
    pub(crate) env: Vec<(&'static str, String)>,
    pub(crate) up: bool,
}

struct Running(std::process::Child);

impl Child for Running {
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

impl Spawn for Program {
    fn start(&self, program: &str) -> Result<Started, String> {
        if !self.up {
            return Err("it is not running".into());
        }
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().map_err(|e| e.to_string())?;
        #[allow(
            clippy::disallowed_methods,
            reason = "test scaffolding: the host's own spawn is what the test replaces"
        )]
        let child = std::process::Command::new(testkit::bin_exe(program))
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
            child: Box::new(Running(child)),
        })
    }
}

/// `inner`'s facts, and for the other task one queued work request.
pub(crate) struct WithQueue(
    pub(crate) Arc<dyn runtime::facts::FactSource>,
    std::sync::atomic::AtomicUsize,
);

/// How many looks at the queue find the request: enough to run after any first failure.
const QUEUE_LOOKS: usize = 50;

struct Empty;

impl runtime::facts::FactSource for Empty {
    fn fetch(&self, _: &str, _: &[decider::Ask]) -> Result<decider::Facts, String> {
        Ok(decider::Facts::default())
    }
}

impl WithQueue {
    pub(crate) fn over(inner: Arc<dyn runtime::facts::FactSource>) -> Self {
        WithQueue(inner, Default::default())
    }

    /// For a test whose own task reads no facts.
    pub(crate) fn alone() -> Self {
        WithQueue::over(Arc::new(Empty))
    }
}

impl runtime::facts::FactSource for WithQueue {
    fn fetch(&self, task: &str, asks: &[decider::Ask]) -> Result<decider::Facts, String> {
        if task != OTHER_TASK {
            return self.0.fetch(task, asks);
        }
        let waiting = self.1.fetch_add(1, Ordering::SeqCst) < QUEUE_LOOKS;
        let queued = if waiting {
            r#"[{"id":"sp-w1","bound_ms":1000}]"#
        } else {
            "[]"
        };
        let reads = [
            (deciders::broker_exec::QUEUED, queued),
            (deciders::broker_exec::RUNNING, "[]"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()));
        Ok(decider::Facts {
            reads: reads.into(),
            ..decider::Facts::default()
        })
    }
}

pub(crate) struct Rev;

impl runtime::changes::Changes for Rev {
    fn rev(&self) -> Option<u64> {
        Some(1)
    }
}

/// The two rows run through the engine for an hour of virtual time, the program's effects
/// answered by the program `up` says is running: what each effect answered, and whether the ask
/// was closed.
fn run_hour(up: bool) -> (Said, bool) {
    let store = LcStore::serving("host-worker-engine-path");
    let root = testkit::TempDir::new("host-worker-program");
    let run = root.path().join("run");
    std::fs::create_dir_all(&run).unwrap();
    let toml = spira_config::process::fixture_toml(
        root.path(),
        &[
            ("SPIRA_RUN", &run.to_string_lossy()),
            ("SPIRA_LC_SOCKET", &store.socket().to_string_lossy()),
            (runtime::units::UNITS_KEY, "scripted"),
        ],
    );
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let settings = settings();
    let registrations: Vec<_> = spira_runtime::registrations(&settings)
        .into_iter()
        .filter(|r| r.name == "asks.verify" || r.name == OTHER_TASK)
        .collect();
    assert_eq!(registrations.len(), 2);
    let program = Program {
        env: vec![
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
        ],
        up,
    };
    let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
    let effects = declared
        .into_iter()
        .find(|d| d.program == PROGRAM)
        .map(|d| d.effects)
        .unwrap_or_default();
    let programs = Hosted::new([PROGRAM.to_string()], Arc::new(program))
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
        closed: AtomicBool::new(false),
    });
    let clock = VirtualClock::new(1_000_000);
    let start = clock.now_ms();
    let journal = MemJournal::new();
    let mut engine = Engine::open(journal.clone(), Arc::new(clock.clone()), registrations, 7)
        .expect("the engine opens")
        .with_sweep(60_000, Arc::new(Rev))
        .with_facts(Arc::new(WithQueue::over(Arc::new(Listed(logged.clone())))));
    spira_runtime::start_causes(&mut engine, &settings, 0);
    let mut driver = VirtualDriver::new(engine, clock, logged.clone());
    let until = start + 3_600_000;
    loop {
        let more = driver.step(until).expect("the loop runs");
        for name in ["asks.verify", OTHER_TASK] {
            driver.engine_mut().wake(name);
        }
        if !more {
            break;
        }
    }
    let said = logged.said.lock().unwrap().clone();
    (said, logged.closed.load(Ordering::SeqCst))
}

#[test_id(t80duk8)]
#[test]
fn an_ask_whose_check_passes_is_closed_through_the_running_program() {
    let (said, closed) = run_hour(true);
    assert!(
        said.iter()
            .any(|(n, r)| n == "asks.verify.check"
                && r.as_ref().is_ok_and(|b| b.contains("\"rc\":0"))),
        "{said:#?}"
    );
    assert!(closed, "{said:#?}");
}

#[test_id(t8rw2ek)]
#[test]
fn with_the_program_not_running_the_check_fails_naming_it_the_ask_stays_open_and_another_row_runs()
{
    let (said, closed) = run_hour(false);
    let check = said
        .iter()
        .position(|(n, _)| n == "asks.verify.check")
        .expect("the check was asked");
    let why = said[check].1.as_ref().unwrap_err();
    assert!(why.contains(PROGRAM), "{why}");
    assert!(!closed, "{said:#?}");
    assert!(
        said[check..]
            .iter()
            .any(|(n, r)| n == OTHER_EFFECT && r.is_ok()),
        "the other task's row ran after the check failed: {said:#?}"
    );
}

/// What an effect the test keeps instead of sending answers: `None` leaves it to the service.
pub(crate) type Keep = dyn Fn(&runtime::EffectSpec) -> Option<Result<String, String>> + Send + Sync;

/// The effects of one row's hour, each answer kept.
struct Kept {
    effects: Effects,
    said: Mutex<Said>,
    keep: Box<Keep>,
}

impl runtime::host::EffectRunner for Kept {
    fn run(&self, key: &str, spec: &runtime::EffectSpec) -> Result<String, String> {
        let said = (spec.name == OTHER_EFFECT)
            .then(|| Ok("{}".to_string()))
            .or_else(|| (self.keep)(spec))
            .unwrap_or_else(|| self.effects.run(key, spec));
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

/// The task `task` and another one run through the engine for an hour of virtual time over `run`,
/// with the scheduler's config naming `pinned`, the program's effects answered by the program `up`
/// says is running and the facts by `facts`; what every effect answered, in order.
pub(crate) fn hour_of(
    task: &str,
    up: bool,
    run: &std::path::Path,
    pinned: &[(&str, &str)],
    facts: Arc<dyn runtime::facts::FactSource>,
    keep: Box<Keep>,
) -> Said {
    hour_staged(task, up, run, pinned, facts, keep, &Stage::default())
}

/// What [`hour_staged`] sets up beyond [`hour_of`].
#[derive(Default)]
pub(crate) struct Stage<'a> {
    /// The served store the program reads; its own when none.
    pub(crate) store: Option<&'a LcStore>,
    /// Judge each reply's deadline on the wall clock, as production does.
    pub(crate) wall_clock: bool,
    /// Text appended to the program's config file.
    pub(crate) config: String,
    /// Run when the hour is over and the program still runs.
    pub(crate) before_end: Option<&'a dyn Fn()>,
    /// Environment the program starts with beyond what the hour sets.
    pub(crate) env: Vec<(&'static str, String)>,
    /// What the scheduler reads beyond `pinned`, which the program's config file does not hold.
    pub(crate) scheduler: Vec<(&'a str, &'a str)>,
}

/// [`hour_of`] as `stage` sets it up.
pub(crate) fn hour_staged(
    task: &str,
    up: bool,
    run: &std::path::Path,
    pinned: &[(&str, &str)],
    facts: Arc<dyn runtime::facts::FactSource>,
    keep: Box<Keep>,
    stage: &Stage,
) -> Said {
    let own;
    let store = match stage.store {
        Some(s) => s,
        None => {
            own = LcStore::serving("host-engine-path");
            &own
        }
    };
    let root = testkit::TempDir::new("host-engine-path");
    let mut pairs = vec![
        ("SPIRA_RUN", run.to_string_lossy().into_owned()),
        (
            "SPIRA_LC_SOCKET",
            store.socket().to_string_lossy().into_owned(),
        ),
        (runtime::units::UNITS_KEY, "scripted".to_string()),
    ];
    pairs.extend(pinned.iter().map(|(k, v)| (*k, v.to_string())));
    let borrowed: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let toml = spira_config::process::fixture_toml(root.path(), &borrowed);
    if !stage.config.is_empty() {
        let mut text = std::fs::read_to_string(&toml).unwrap();
        text.push_str(&stage.config);
        std::fs::write(&toml, text).unwrap();
    }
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
    ]
    .into_iter()
    .chain(stage.env.clone())
    .collect::<Vec<_>>();
    let named: std::collections::BTreeMap<String, String> = env
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    spira_config::process::config_with(&named).expect("the scheduler's config resolves");
    let read: Vec<(&str, &str)> = pinned.iter().chain(&stage.scheduler).copied().collect();
    let settings = settings_with(&read);
    let registrations: Vec<_> = spira_runtime::registrations(&settings)
        .into_iter()
        .filter(|r| r.name == task || r.name == OTHER_TASK)
        .collect();
    assert_eq!(registrations.len(), 2, "{task} and {OTHER_TASK} are rows");
    let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
    let effects = declared
        .into_iter()
        .find(|d| d.program == PROGRAM)
        .map(|d| d.effects)
        .unwrap_or_default();
    let hosted = Hosted::new([PROGRAM.to_string()], Arc::new(Program { env, up }));
    let programs = if stage.wall_clock {
        hosted
    } else {
        hosted.on_virtual_clock(VirtualClock::new(0))
    }
    .running(PROGRAM, effects);
    let world = task_kernel::world::World {
        lc_socket: store.socket().to_path_buf(),
        run_dir: run.to_path_buf(),
        ..Default::default()
    };
    let kept = Arc::new(Kept {
        effects: Effects {
            world,
            programs: Some(Arc::new(programs)),
            ..Effects::default()
        },
        said: Default::default(),
        keep,
    });
    let clock = VirtualClock::new(1_000_000);
    let start = clock.now_ms();
    let mut engine = Engine::open(MemJournal::new(), Arc::new(clock.clone()), registrations, 7)
        .expect("the engine opens")
        .with_sweep(60_000, Arc::new(Rev))
        .with_facts(Arc::new(WithQueue::over(facts)));
    spira_runtime::start_causes(&mut engine, &settings, 0);
    let mut driver = VirtualDriver::new(engine, clock, kept.clone());
    let until = start + 3_600_000;
    loop {
        let more = driver.step(until).expect("the loop runs");
        for name in [task, OTHER_TASK] {
            driver.engine_mut().wake(name);
        }
        if !more {
            break;
        }
    }
    if let Some(wait) = stage.before_end {
        wait();
    }
    let said = kept.said.lock().unwrap().clone();
    said
}

/// That `said` holds the other task's row answering after the entry at `from`.
pub(crate) fn other_task_ran_after(said: &Said, from: usize) -> bool {
    said[from..]
        .iter()
        .any(|(n, r)| n == OTHER_EFFECT && r.is_ok())
}
