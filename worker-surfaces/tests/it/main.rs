// The engine path of the surfaces worker: mail.wake's row booted on the engine, its effects run
// by the service's `Effects`, which sends them to the program the host starts. The program is the
// built binary and the mailbox a temporary maildir; only the engine's clock is virtual.

#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use runtime::host::VirtualDriver;
use runtime::ports::VirtualClock;
use runtime::programs::{Message, Programs, Reply};
use runtime::{Engine, MemJournal};
use runtime_host::programs::{Child, Hosted, Spawn, Started};
use spira_runtime::{Effects, Settings};

const WORKER: &str = "worker-surfaces";
const TASK: &str = "mail.wake";
const OTHER_TASK: &str = runtime::heartbeat::CHECK;
const MAILBOX: &str = "operator";

struct World {
    root: testkit::TempDir,
    toml: std::path::PathBuf,
    mail: std::path::PathBuf,
    marker: std::path::PathBuf,
    wake: std::path::PathBuf,
}

/// A maildir holding one unread message for `operator`, whose reader's wake command appends its
/// last word to a marker file.
fn world() -> World {
    let root = testkit::TempDir::new("surfaces-engine-path");
    let run = root.path().join("run");
    let mail = root.path().join("mail");
    let new = mail.join(MAILBOX).join("new");
    for dir in [&run, &new, &mail.join(MAILBOX).join("cur")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(
        new.join("1.fixture"),
        "From: fixture\nSubject: one\n\nunread\n",
    )
    .unwrap();
    let marker = root.path().join("woken");
    let wake = root.path().join("wake-me");
    testkit::write_exe(
        &wake,
        &format!(
            "#!{}\nfor w; do last=$w; done\nprintf '%s\\n' \"$last\" >> '{}'\n",
            system_paths::BIN_SH,
            marker.display()
        ),
    );
    let toml = spira_config::process::fixture_toml(
        root.path(),
        &[
            ("SPIRA_RUN", &run.to_string_lossy()),
            (
                "SPIRA_LC_SOCKET",
                &root.path().join("no-store.sock").to_string_lossy(),
            ),
            ("SPIRA_MAIL", &mail.to_string_lossy()),
            ("SPIRA_METRICS_ENDPOINT", ""),
        ],
    );
    World {
        root,
        toml,
        mail,
        marker,
        wake,
    }
}

fn settings(w: &World) -> Settings {
    let fixture: toml::Table = spira_config::process::complete_fixture_text()
        .parse()
        .expect("complete.toml parses");
    let readers = format!("{MAILBOX}={}", w.wake.display());
    let mail = w.mail.to_string_lossy().into_owned();
    Settings::from_lookup(&|k| {
        Ok(match k {
            "SPIRA_TASK_MODE_OVERRIDES" => String::new(),
            "SPIRA_POOL_CAP_CONTAINER" => "2".into(),
            "SPIRA_LC_LIFECYCLE_ON_STORE" => "0".into(),
            "SPIRA_RUNTIME_HEARTBEAT_URL" => String::new(),
            "SPIRA_MAIL_READERS" => readers.clone(),
            "SPIRA_MAIL" => mail.clone(),
            "SPIRA_MAIL_SETTLE" | "SPIRA_MAIL_SETTLE_EVENT" => "3600".into(),
            "SPIRA_MAIL_WAKE_BACKOFF" => "3600".into(),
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

/// The hosted program, but for the effects `once` answers in its place, each the first time it
/// is asked.
struct Canned {
    program: Hosted,
    once: Mutex<BTreeMap<String, String>>,
}

impl Programs for Canned {
    fn names(&self) -> Vec<String> {
        self.program.names()
    }

    fn runs(&self, program: &str, name: &str) -> bool {
        self.program.runs(program, name)
    }

    fn ask(&self, message: &Message) -> Reply {
        match self.once.lock().unwrap().remove(&message.fact) {
            Some(answer) => Reply::Answered(answer),
            None => self.program.ask(message),
        }
    }
}

/// The two rows run through the engine for ten minutes of virtual time, with the program running
/// or never started.
fn run_rows(w: &World, running: bool) -> Said {
    drive(w, running, &[TASK, OTHER_TASK], BTreeMap::new())
}

/// `rows` run through the engine for ten minutes of virtual time, with the program running or
/// never started; `once` answers in the program's place.
fn drive(w: &World, running: bool, rows: &[&str], once: BTreeMap<String, String>) -> Said {
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let settings = settings(w);
    let registrations: Vec<_> = spira_runtime::registrations(&settings)
        .into_iter()
        .filter(|r| rows.contains(&r.name.as_str()))
        .collect();
    assert_eq!(registrations.len(), rows.len());
    let bin = testkit::bin_exe(WORKER);
    let start = Once {
        dir: bin.parent().unwrap().to_path_buf(),
        env: vec![
            (
                spira_config::process::TOML_ENV,
                w.toml.to_string_lossy().into_owned(),
            ),
            ("SPIRA_HOME", home.to_string_lossy().into_owned()),
            ("HOME", w.root.path().to_string_lossy().into_owned()),
            ("PATH", std::env::var("PATH").unwrap_or_default()),
        ],
        started: AtomicBool::new(!running),
    };
    let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
    let ours = declared.into_iter().find(|d| d.program == WORKER).unwrap();
    let program = Hosted::new([WORKER.to_string()], Arc::new(start)).running(WORKER, ours.effects);
    let programs = Canned {
        program,
        once: Mutex::new(once),
    };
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
    let mut engine = Engine::open(MemJournal::new(), Arc::new(clock.clone()), registrations, 7)
        .expect("the engine opens")
        .with_sweep(60_000, Arc::new(Rev));
    spira_runtime::start_causes(&mut engine, &settings, 0);
    let mut driver = VirtualDriver::new(engine, clock, logged.clone());
    let until = now_ms + 600_000;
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

#[test_id(thtgn0p)]
#[test]
fn the_service_wakes_a_reader_once_through_the_running_program_and_fails_naming_it_when_it_is_not_running(
) {
    let w = world();
    let said = run_rows(&w, true);
    let woken = asked(&said, tasks_cockpit::mail_wake::WAKE);
    assert_eq!(woken.len(), 1, "{said:#?}");
    assert!(woken[0].2.is_ok(), "{said:#?}");
    let last_words = std::fs::read_to_string(&w.marker).unwrap();
    assert_eq!(last_words.lines().count(), 1, "{last_words}");
    assert!(
        last_words.contains("You have 1 unread messages in operator"),
        "{last_words}"
    );

    let w = world();
    let said = run_rows(&w, false);
    let looked = asked(&said, tasks_cockpit::mail_wake::OBSERVE);
    let why = looked
        .first()
        .and_then(|(_, _, r)| r.as_ref().err())
        .unwrap_or_else(|| panic!("{said:#?}"));
    assert!(why.contains(WORKER), "{why}");
    assert!(asked(&said, tasks_cockpit::mail_wake::WAKE).is_empty());
    assert!(!w.marker.exists(), "nothing ran the wake command");
    assert!(
        !asked(&said, runtime::heartbeat::PING).is_empty(),
        "the other task's row still ran: {said:#?}"
    );
}

/// What the observe finds on a tailnet whose certificate is due and whose settings are all set.
fn due_certificate() -> String {
    use tasks_sentinel::submission_provision::{Plan, Snapshot};
    let set = |s: &str| s.to_string();
    serde_json::to_string(&Snapshot {
        plan: Plan {
            port: set("587"),
            addr: set("100.64.0.9"),
            cert: set("c.pem"),
            key: set("k.pem"),
            password_file: set("pw"),
            from: set("f@x"),
            user: set("u"),
            rcpt_domain: set("x"),
            users_file: set("users"),
            unit: set("submission"),
        },
        tailnet_ip: Some(set("100.64.0.9")),
        dns_name: Some(set("host.ts.net")),
        cert_days: Some(1),
        iface: Some(set("tailscale0")),
        day: set("2026-12-09"),
        ..Snapshot::default()
    })
    .unwrap()
}

#[test_id(tc0v0k4)]
#[test]
fn the_service_reloads_the_submission_source_through_the_running_program_and_fails_the_restart_naming_it_when_it_is_not_running(
) {
    use tasks_sentinel::submission_provision::{CERT_RENEW, NAME, OBSERVE, UNIT_RESTART};
    let canned = || {
        BTreeMap::from([
            (OBSERVE.to_string(), due_certificate()),
            (CERT_RENEW.to_string(), "renewed".to_string()),
        ])
    };
    let rows = [NAME, OTHER_TASK];

    let w = world();
    let said = drive(&w, true, &rows, canned());
    let restarts = asked(&said, UNIT_RESTART);
    assert_eq!(restarts.len(), 1, "{said:#?}");
    assert!(restarts[0].2.is_ok(), "{said:#?}");
    let stamps: Vec<_> = std::fs::read_dir(task_kernel::submission::reload_dir(
        &w.root.path().join("run"),
    ))
    .expect("the program left a stamp for the source")
    .flatten()
    .collect();
    assert_eq!(stamps.len(), 1);

    let w = world();
    let said = drive(&w, false, &rows, canned());
    let why = asked(&said, UNIT_RESTART)
        .first()
        .and_then(|(_, _, r)| r.as_ref().err())
        .unwrap_or_else(|| panic!("{said:#?}"))
        .clone();
    assert!(why.contains(WORKER), "{why}");
    assert!(
        !w.root.path().join("run").join("submission-reload").exists(),
        "nothing reloaded the source"
    );
    assert!(
        !asked(&said, runtime::heartbeat::PING).is_empty(),
        "the other task's row still ran: {said:#?}"
    );
}
