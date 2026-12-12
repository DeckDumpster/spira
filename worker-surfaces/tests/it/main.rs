// The engine path of the surfaces worker: mail.wake's row booted on the engine, its effects run
// by the service's `Effects`, which sends them to the program the host starts. The program is the
// built binary and the mailbox a temporary maildir.

#[macro_use]
extern crate spira_test_id;

mod cr_cadence;
mod margin_comments;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use runtime::host::{Submit, VirtualDriver};
use runtime::ports::{Clock, VirtualClock};
use runtime::{Engine, MemJournal};
use runtime_host::programs::{Child, Hosted, Spawn, Started};
use spira_runtime::{Effects, Settings};

const WORKER: &str = "worker-surfaces";
const TASK: &str = "mail.wake";
const OTHER_TASK: &str = runtime::heartbeat::CHECK;
const MAILBOX: &str = "operator";
const SESSION_MAILBOX: &str = "session-box";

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
    world_with(&[])
}

/// [`world`] with `extra` config over its own.
fn world_with(extra: &[(&str, &str)]) -> World {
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
    let kinds = testkit::manifest_dir().join("../spira/mail/kinds");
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
    let (run, mail_dir) = (run.to_string_lossy(), mail.to_string_lossy());
    let store = root.path().join("no-store.sock");
    let store = store.to_string_lossy();
    let kinds = kinds.to_string_lossy();
    let mut pairs = vec![
        ("SPIRA_RUN", &*run),
        ("SPIRA_LC_SOCKET", &*store),
        ("SPIRA_MAIL", &*mail_dir),
        ("SPIRA_MAIL_SESSION_MAILBOX", SESSION_MAILBOX),
        ("SPIRA_MAIL_KINDS", &*kinds),
        ("SPIRA_METRICS_ENDPOINT", ""),
    ];
    pairs.extend_from_slice(extra);
    let toml = spira_config::process::fixture_toml(root.path(), &pairs);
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

/// The program as the service hosts it for a run on `clock`: started once with `w`'s config, or
/// never when `running` is false.
fn hosted(w: &World, clock: VirtualClock, running: bool) -> Hosted {
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    host(
        clock,
        vec![
            (
                spira_config::process::TOML_ENV,
                w.toml.to_string_lossy().into_owned(),
            ),
            ("SPIRA_HOME", home.to_string_lossy().into_owned()),
            ("HOME", w.root.path().to_string_lossy().into_owned()),
            ("PATH", std::env::var("PATH").unwrap_or_default()),
        ],
        running,
    )
}

/// The two rows run through the engine for ten minutes of virtual time, with the program running
/// or never started.
fn run_rows(w: &World, running: bool) -> Said {
    let settings = settings(w);
    let registrations: Vec<_> = spira_runtime::registrations(&settings)
        .into_iter()
        .filter(|r| r.name == TASK || r.name == OTHER_TASK)
        .collect();
    assert_eq!(registrations.len(), 2);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let clock = VirtualClock::new(now_ms);
    let programs = hosted(w, VirtualClock::clone(&clock), running);
    let logged = Arc::new(Logged {
        effects: Effects {
            programs: Some(Arc::new(programs)),
            ..Effects::default()
        },
        said: Default::default(),
    });
    let mut engine = Engine::open(MemJournal::new(), Arc::new(clock.clone()), registrations, 7)
        .expect("the engine opens")
        .with_sweep(60_000, Arc::new(Rev));
    spira_runtime::start_causes(&mut engine, &settings, 0);
    let mut driver = VirtualDriver::new(engine, clock, logged.clone());
    let until = now_ms + 600_000;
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

#[test_id(thtgn0p)]
#[test]
fn the_service_wakes_a_reader_once_through_the_running_program_and_fails_naming_it_when_it_is_not_running(
) {
    let w = world();
    let said = run_rows(&w, true);
    let woken = asked(&said, deciders::mail_wake::WAKE);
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
    let looked = asked(&said, deciders::mail_wake::OBSERVE);
    let why = looked
        .first()
        .and_then(|(_, _, r)| r.as_ref().err())
        .unwrap_or_else(|| panic!("{said:#?}"));
    assert!(why.contains(WORKER), "{why}");
    assert!(asked(&said, deciders::mail_wake::WAKE).is_empty());
    assert!(!w.marker.exists(), "nothing ran the wake command");
    assert!(
        !asked(&said, runtime::heartbeat::PING).is_empty(),
        "the other task's row still ran: {said:#?}"
    );
}

/// What an effect the test keeps instead of sending answers: `None` leaves it to the service.
pub(crate) type Keep = dyn Fn(&runtime::EffectSpec) -> Option<Result<String, String>> + Send + Sync;

struct Kept {
    effects: Effects,
    said: std::sync::Mutex<Said>,
    keep: Box<Keep>,
}

impl runtime::host::EffectRunner for Kept {
    fn run(&self, key: &str, spec: &runtime::EffectSpec) -> Result<String, String> {
        let said = (self.keep)(spec).unwrap_or_else(|| self.effects.run(key, spec));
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

pub(crate) fn fixture(key: &str) -> String {
    let fixture: toml::Table = spira_config::process::complete_fixture_text()
        .parse()
        .expect("complete.toml parses");
    fixture["spira"][spira_config::registry::field_of(key)]
        .as_str()
        .unwrap_or_else(|| panic!("{key} has no value in the complete fixture"))
        .to_string()
}

/// 01:46:40 UTC, hours from any hour of the day a row under test is due at.
pub(crate) const START_MS: u64 = 1_000_000_000_000;

/// The task `task` and another run through the engine for ten minutes of virtual time from
/// [`START_MS`] with the program running or never started. `config` is what both the scheduler
/// and the program read for each key it names.
pub(crate) fn hour_of(
    task: &str,
    running: bool,
    run: &std::path::Path,
    config: &[(&str, &str)],
    keep: Box<Keep>,
) -> Said {
    hour_with(START_MS, task, running, run, config, keep, vec![])
}

/// The program's environment for a run: `config` in a file under `root`, and a `PATH` that names
/// only an empty directory, so no effect can resolve a program.
pub(crate) fn program_env(
    root: &std::path::Path,
    run: &std::path::Path,
    config: &[(&str, &str)],
) -> Vec<(&'static str, String)> {
    let mut pairs = vec![
        ("SPIRA_RUN", run.to_string_lossy().into_owned()),
        (
            "SPIRA_LC_SOCKET",
            root.join("no-store.sock").to_string_lossy().into_owned(),
        ),
        ("SPIRA_METRICS_ENDPOINT", String::new()),
    ];
    pairs.extend(config.iter().map(|(k, v)| (*k, v.to_string())));
    let borrowed: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let toml = spira_config::process::fixture_toml(root, &borrowed);
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let no_programs = root.join("no-programs");
    std::fs::create_dir_all(&no_programs).unwrap();
    vec![
        (
            spira_config::process::TOML_ENV,
            toml.to_string_lossy().into_owned(),
        ),
        ("SPIRA_HOME", home.to_string_lossy().into_owned()),
        ("HOME", root.to_string_lossy().into_owned()),
        ("PATH", no_programs.to_string_lossy().into_owned()),
    ]
}

/// The running program hosted for a run on `clock`, off the wall clock: the host judges each
/// reply's deadline on `clock`, and the program's own now stands where `clock` does here.
pub(crate) fn host(
    clock: VirtualClock,
    mut env: Vec<(&'static str, String)>,
    running: bool,
) -> Hosted {
    env.push((
        spira_config::vtime::VAR,
        (clock.now_ms() / 1000).to_string(),
    ));
    let bin = testkit::bin_exe(WORKER);
    let once = Once {
        dir: bin.parent().unwrap().to_path_buf(),
        env,
        started: AtomicBool::new(!running),
    };
    let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
    let ours = declared.into_iter().find(|d| d.program == WORKER).unwrap();
    Hosted::new([WORKER.to_string()], Arc::new(once))
        .running(WORKER, ours.effects)
        .on_virtual_clock(clock)
}

/// [`hour_of`] from `now_ms`, with `heard` submitted to the engine as the sources would:
/// (stream, event).
pub(crate) fn hour_with(
    now_ms: u64,
    task: &str,
    running: bool,
    run: &std::path::Path,
    config: &[(&str, &str)],
    keep: Box<Keep>,
    heard: Vec<(&str, runtime::EventKind)>,
) -> Said {
    let root = testkit::TempDir::new("surfaces-engine-path");
    let env = program_env(root.path(), run, config);
    let settings = Settings::from_lookup(&|k| {
        if let Some((_, v)) = config.iter().find(|(key, _)| *key == k) {
            return Ok(v.to_string());
        }
        Ok(match k {
            "SPIRA_TASK_MODE_OVERRIDES" => String::new(),
            "SPIRA_POOL_CAP_CONTAINER" => "2".into(),
            "SPIRA_LC_LIFECYCLE_ON_STORE" => "0".into(),
            "SPIRA_RUNTIME_HEARTBEAT_URL" => String::new(),
            "SPIRA_ASK_LABEL" => fixture(k),
            k if k.ends_with("_CALENDAR") => fixture(k),
            _ => "300".into(),
        })
    })
    .expect("the settings resolve");
    let registrations: Vec<_> = spira_runtime::registrations(&settings)
        .into_iter()
        .filter(|r| r.name == task || r.name == OTHER_TASK)
        .collect();
    assert_eq!(registrations.len(), 2, "{task} and {OTHER_TASK} are rows");
    let clock = VirtualClock::new(now_ms);
    let programs = host(VirtualClock::clone(&clock), env, running);
    let kept = Arc::new(Kept {
        effects: Effects {
            world: task_kernel::world::World {
                run_dir: run.to_path_buf(),
                ..Default::default()
            },
            programs: Some(Arc::new(programs)),
            ..Effects::default()
        },
        said: Default::default(),
        keep,
    });
    let mut engine = Engine::open(MemJournal::new(), Arc::new(clock.clone()), registrations, 7)
        .expect("the engine opens")
        .with_sweep(60_000, Arc::new(Rev));
    spira_runtime::start_causes(&mut engine, &settings, 0);
    let mut driver = VirtualDriver::new(engine, clock, kept.clone());
    for (n, (stream, kind)) in heard.into_iter().enumerate() {
        driver
            .submit(Submit::new(&format!("heard/{n}"), stream, kind))
            .expect("the source's event is accepted");
    }
    let until = now_ms + 600_000;
    loop {
        let more = driver.step(until).expect("the loop runs");
        for name in [task, OTHER_TASK] {
            driver.engine_mut().wake(name);
        }
        if !more {
            break;
        }
    }
    let said = kept.said.lock().unwrap().clone();
    said
}

/// That the other task's row asked for its ping after the entry at `from`.
pub(crate) fn other_task_ran_after(said: &Said, from: usize) -> bool {
    said[from..]
        .iter()
        .any(|(n, _, _)| n == runtime::heartbeat::PING)
}

/// The service's effects over the program, started on its first request or never.
fn effects_over(w: &World, running: bool) -> Effects {
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let bin = testkit::bin_exe(WORKER);
    let once = Once {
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
            ("HOME", w.root.path().to_string_lossy().into_owned()),
            ("PATH", std::env::var("PATH").unwrap_or_default()),
        ],
        started: AtomicBool::new(!running),
    };
    let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
    let ours = declared.into_iter().find(|d| d.program == WORKER).unwrap();
    let programs = Hosted::new([WORKER.to_string()], Arc::new(once))
        .on_virtual_clock(VirtualClock::new(0))
        .running(WORKER, ours.effects);
    Effects {
        programs: Some(Arc::new(programs)),
        ..Effects::default()
    }
}

fn ask(effects: &Effects, name: &str, input: &str) -> Result<String, String> {
    use runtime::host::EffectRunner;
    effects.run(name, &runtime::EffectSpec::keyed(name, name, input, 10_000))
}

#[test_id(tg8m3sd)]
#[test]
fn the_running_program_reads_the_mail_answers_observe_from_the_maildir_and_keeps_its_ledger() {
    let w = world();
    let effects = effects_over(&w, true);
    let observe = |mail_only: bool| {
        let input =
            serde_json::json!({"mail_only": mail_only, "readers": format!("{MAILBOX}=wake")})
                .to_string();
        let said = ask(&effects, deciders::mail_answers::OBSERVE, &input)
            .expect("the observe is answered");
        serde_json::from_str::<serde_json::Value>(&said).unwrap()
    };
    let seen = observe(true);
    assert_eq!(seen["replies"], serde_json::json!([]));
    let unread = seen["unread"][MAILBOX]
        .as_object()
        .expect("the mailbox is read");
    assert_eq!(unread.len(), 1, "{seen}");
    assert_eq!(unread["1.fixture"]["subject"], "one", "{seen}");
    assert_eq!(
        observe(false)["replies"],
        serde_json::json!([]),
        "no reply is owed an answer"
    );
    let job = serde_json::json!({"key": "m1", "step": "close"}).to_string();
    assert_eq!(
        ask(&effects, deciders::mail_answers::MARK, &job).unwrap(),
        "m1/close"
    );
    let ledger = w.root.path().join("run/mail-reconcile");
    assert!(
        std::fs::read_dir(&ledger).unwrap().next().is_some(),
        "the step is in the ledger"
    );
}

#[test_id(tr7c5ja)]
#[test]
fn with_the_program_not_running_each_mail_answers_request_fails_naming_it_and_another_request_runs()
{
    let w = world();
    let effects = effects_over(&w, false);
    for name in [
        deciders::mail_answers::OBSERVE,
        deciders::mail_answers::NOTE,
        deciders::mail_answers::CLOSE,
        deciders::mail_answers::LIFT,
        deciders::mail_answers::ANSWER,
        deciders::mail_answers::INBOX,
        deciders::mail_answers::MARK,
    ] {
        let why = ask(&effects, name, r#"{"key":"m1","step":"s"}"#).unwrap_err();
        assert!(why.contains(WORKER), "{name}: {why}");
    }
    let ran = ask(&effects, runtime::heartbeat::PING, "");
    assert!(
        !ran.as_ref().is_err_and(|e| e.contains(WORKER)),
        "a request no program serves still runs: {ran:?}"
    );
}

#[test_id(tj3qv8d)]
#[test]
fn the_throughput_filing_and_close_are_answered_by_the_running_program_and_fail_naming_it_when_it_is_not(
) {
    for name in [
        deciders::watch_throughput::FILE,
        deciders::watch_throughput::CLOSE,
    ] {
        let answered = ask(&effects_over(&world(), true), name, "not a request").unwrap_err();
        assert!(
            answered.contains(name),
            "the program's own refusal names the effect: {answered}"
        );
        assert!(!answered.contains("not running"), "{answered}");
        let down = ask(&effects_over(&world(), false), name, "not a request").unwrap_err();
        assert!(
            down.contains(WORKER) && down.contains("not running"),
            "{down}"
        );
    }
}

#[test_id(twqliuk)]
#[test]
fn the_notes_the_queue_step_and_publish_ask_are_mailed_by_the_running_program_and_fail_naming_it_when_it_is_not(
) {
    let w = world();
    let up = effects_over(&w, true);
    for name in [deciders::queue_step::NOTIFY, deciders::publish::NOTIFY] {
        let input = r#"{"repo":"spira","subject":"held","body":"waiting on a check"}"#;
        ask(&up, name, input).unwrap_or_else(|e| panic!("{name}: {e}"));
    }
    let sent: Vec<_> = std::fs::read_dir(w.mail.join(SESSION_MAILBOX).join("cur"))
        .expect("the note reached the session mailbox")
        .map(|f| std::fs::read_to_string(f.unwrap().path()).unwrap())
        .collect();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(
        sent.iter()
            .all(|m| m.contains("Repository: spira") && m.contains("waiting on a check")),
        "{sent:?}"
    );

    let down = effects_over(&world(), false);
    for name in [deciders::queue_step::NOTIFY, deciders::publish::NOTIFY] {
        let why = ask(&down, name, "{}").unwrap_err();
        assert!(why.contains(WORKER), "{name}: {why}");
    }
}

#[test_id(t48df37)]
#[test]
fn the_archive_the_publish_decider_asks_moves_that_episodes_notes_read_or_not_to_the_archive_and_keeps_anothers(
) {
    let w = world_with(&[("SPIRA_MAIL_MUTE", "false")]);
    let up = effects_over(&w, true);
    for (episode, body) in [
        ("spira/fetch/1000", "the first failure"),
        ("spira/fetch/2000", "the later failure"),
        ("spira/fetch/1000", "the failure read"),
    ] {
        let input = serde_json::json!({
            "repo": "spira", "subject": "publish fetch failed for spira",
            "body": body, "episode": episode,
        });
        ask(&up, deciders::publish::NOTIFY, &input.to_string()).expect("the note is sent");
    }
    let notes = |mailbox: &str, sub: &str| -> Vec<String> {
        std::fs::read_dir(w.mail.join(mailbox).join(sub))
            .into_iter()
            .flatten()
            .map(|f| std::fs::read_to_string(f.unwrap().path()).unwrap())
            .collect()
    };
    let session = w.mail.join(SESSION_MAILBOX);
    let read = std::fs::read_dir(session.join("new"))
        .unwrap()
        .map(|f| f.unwrap().path())
        .find(|p| {
            std::fs::read_to_string(p)
                .unwrap()
                .contains("the failure read")
        })
        .expect("the note is unread");
    mail::maildir::mark_seen(&session, &read).unwrap();
    assert_eq!(notes(SESSION_MAILBOX, "new").len(), 2, "two are unread");

    let input = r#"{"repo":"spira","episode":"spira/fetch/1000"}"#;
    for _ in 0..2 {
        ask(&up, deciders::publish::ARCHIVE_NOTES, input).expect("the archive is answered");
    }

    let left = notes(SESSION_MAILBOX, "new");
    assert_eq!(left.len(), 1, "{left:?}");
    assert!(left[0].contains("the later failure"), "{left:?}");
    let archived = notes("archive", "cur");
    assert_eq!(archived.len(), 2, "{archived:?}");
    assert!(
        archived.iter().all(|m| !m.contains("the later failure")),
        "{archived:?}"
    );
    assert!(notes(SESSION_MAILBOX, "cur").is_empty());
}

#[test_id(tnerjxk)]
#[test]
fn an_archive_that_cannot_read_a_note_fails_so_that_it_is_asked_again() {
    use std::os::unix::fs::PermissionsExt;
    let w = world_with(&[("SPIRA_MAIL_MUTE", "false")]);
    let up = effects_over(&w, true);
    let note = serde_json::json!({
        "repo": "spira", "subject": "publish fetch failed for spira",
        "body": "the failure", "episode": "spira/fetch/1000",
    });
    ask(&up, deciders::publish::NOTIFY, &note.to_string()).expect("the note is sent");
    let new = w.mail.join(SESSION_MAILBOX).join("new");
    let path = std::fs::read_dir(&new)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mode = |m| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(m)).unwrap();

    let input = r#"{"repo":"spira","episode":"spira/fetch/1000"}"#;
    mode(0o000);
    let refused = ask(&up, deciders::publish::ARCHIVE_NOTES, input);
    assert!(
        refused.as_ref().is_err_and(|e| e.contains("cannot read")),
        "{refused:?}"
    );
    assert!(path.exists());
    mode(0o600);
    ask(&up, deciders::publish::ARCHIVE_NOTES, input).expect("the archive is answered");
    assert!(!path.exists());
}

#[test_id(tu3wxxv)]
#[test]
fn the_refusals_filing_is_answered_by_the_running_program_and_fails_naming_it_when_it_is_not() {
    let name = deciders::watch_refusals::FILE;
    let answered = ask(&effects_over(&world(), true), name, "not a request").unwrap_err();
    assert!(
        answered.contains(name) && !answered.contains("not running"),
        "{answered}"
    );
    let down = ask(&effects_over(&world(), false), name, "not a request").unwrap_err();
    assert!(
        down.contains(WORKER) && down.contains("not running"),
        "{down}"
    );
}

#[test_id(tjis87w)]
#[test]
fn the_config_value_the_running_program_fills_in_is_recorded_as_a_programs_write() {
    use spira_config::writers::{writer_of, Writer};
    let w = world();
    let input = r#"{"key":"spira.submission_cert","value":"box/cert.pem"}"#;

    ask(
        &effects_over(&w, true),
        deciders::submission_provision::CONFIG_SET,
        input,
    )
    .expect("the empty key is set");

    assert_eq!(
        writer_of(std::slice::from_ref(&w.toml), "spira.submission_cert").unwrap(),
        Some(Writer::Program)
    );
}
