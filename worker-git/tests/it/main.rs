// The engine path of the git worker: gate.worker's row booted on the engine, its effects run by the
// service's `Effects`, which sends the queue's reads and moves to the program the host starts. The
// program is the built binary and the gate queue a temporary run directory; only the clock is
// virtual.

#[macro_use]
extern crate spira_test_id;

mod abandon_refused;
mod batcher_executor;
mod batcher_gate_red;
mod ci_spill;
mod conflict_note;
mod gate_records;
mod landed_ancestry;
mod landing_published;
mod pr_track;
mod publish_fetch;
mod publish_push;
mod queue_publish;
mod sift_fetch;
mod sift_pass;
mod steward_change;
mod watch_skew;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use std::collections::BTreeMap;
use std::sync::Mutex;

use runtime::host::{Submit, VirtualDriver};
use runtime::ports::VirtualClock;
use runtime::programs::{Message, Programs, Reply};
use runtime::{Engine, MemJournal};
use runtime_host::programs::{Child, Hosted, Spawn, Started};
use spira_runtime::{Effects, Settings};

const WORKER: &str = "worker-git";
const HOME_REPO: &str = "fixture-home";
const TASK: &str = worker_git::gate_worker::NAME;
const OTHER_TASK: &str = runtime_watchers::checks::wake_audit::NAME;

pub(crate) fn settings() -> Settings {
    let fixture: toml::Table = spira_config::process::complete_fixture_text()
        .parse()
        .expect("complete.toml parses");
    Settings::from_lookup(&|k| {
        Ok(match k {
            "SPIRA_TASK_MODE_OVERRIDES" => String::new(),
            "SPIRA_POOL_CAP_CONTAINER" => "2".into(),
            "SPIRA_LC_LIFECYCLE_ON_STORE" => "0".into(),
            "SPIRA_CERTIFY_PAR" => "1".into(),
            "SPIRA_TRANSITIONS_TASK_BOUND" => "60".into(),
            "SPIRA_HOME_REPO_SHIPS_RELEASE" => "true".into(),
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

pub(crate) struct World {
    pub(crate) root: testkit::TempDir,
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
pub(crate) fn world() -> World {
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
    drive(
        w,
        running,
        &[TASK, OTHER_TASK],
        BTreeMap::new(),
        &mut |_| vec![],
    )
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

/// The program as the service hosts it: started once with `w`'s config, or never when `running` is false.
fn hosted(w: &World, running: bool) -> Hosted {
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let bin = testkit::bin_exe(WORKER);
    let start = Once {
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
        started: AtomicBool::new(!running),
    };
    let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
    let ours = declared.into_iter().find(|d| d.program == WORKER).unwrap();
    Hosted::new([WORKER.to_string()], Arc::new(start))
        .on_virtual_clock(VirtualClock::new(0))
        .running(WORKER, ours.effects)
}

/// `rows` run through the engine for an hour of virtual time, with the program running or never
/// started; `once` answers in the program's place, and `then` submits what the world says next
/// after each step.
fn drive(
    w: &World,
    running: bool,
    rows: &[&str],
    once: BTreeMap<String, String>,
    then: &mut dyn FnMut(&Said) -> Vec<Submit>,
) -> Said {
    drive_with(w, running, rows, vec![], once, then)
}

/// [`drive`], with `extra` registered beside the composed `rows`.
fn drive_with(
    w: &World,
    running: bool,
    rows: &[&str],
    extra: Vec<runtime::event::Registration>,
    once: BTreeMap<String, String>,
    then: &mut dyn FnMut(&Said) -> Vec<Submit>,
) -> Said {
    let settings = settings();
    let store = testkit::lc_store::LcStore::serving("worker-git-it");
    let mut registrations: Vec<_> = spira_runtime::registrations(&settings)
        .into_iter()
        .filter(|r| rows.contains(&r.name.as_str()))
        .collect();
    assert_eq!(registrations.len(), rows.len());
    let names: Vec<String> = rows
        .iter()
        .map(|r| r.to_string())
        .chain(extra.iter().map(|r| r.name.clone()))
        .collect();
    registrations.extend(extra);
    let program = hosted(w, running);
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
    let journal = MemJournal::new();
    let mut engine = Engine::open(journal, Arc::new(clock.clone()), registrations, 7)
        .expect("the engine opens")
        .with_sweep(60_000, Arc::new(Rev))
        .with_facts(Arc::new(runtime_host::facts::StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }));
    spira_runtime::start_causes(&mut engine, &settings, 0);
    let mut driver = VirtualDriver::new(engine, clock, logged.clone());
    let until = now_ms + 3_600_000;
    loop {
        let more = driver.step(until).expect("the loop runs");
        let next = then(&logged.said.lock().unwrap());
        for s in next {
            driver.submit(s).expect("the world's event is accepted");
        }
        for name in &names {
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
    use worker_git::gate_worker::{CLAIM, OBSERVE};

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
        !asked(&said, runtime_watchers::checks::wake_audit::READS).is_empty(),
        "the other task's row still ran: {said:#?}"
    );
}

/// An open round of the home repo that nothing drives, past the grace batcher.local waits before
/// adopting it, as the probe reads it at `now_ms`.
fn undriven_round(now_ms: u64) -> String {
    use deciders::batcher_local as bl;
    let repo = bl::Repo {
        pool: vec![bl::Member {
            id: "sp-b1".into(),
            state: "CERTIFIED".into(),
            tip: "tip-b1".into(),
            sifted_tip: Some("tip-b1".into()),
            ..Default::default()
        }],
        base_sha: "base0".into(),
        open_round: Some(bl::Round {
            id: "round-7".into(),
            members: vec!["sp-b1".into()],
            tips: vec!["tip-b1".into()],
            head: "h7".into(),
            base: "base0".into(),
            worktree: "wt7".into(),
            phase: "opened".into(),
            age_secs: bl::UNDRIVEN_GRACE_S,
            ..Default::default()
        }),
        ..Default::default()
    };
    serde_json::to_string(&bl::Snapshot {
        repos: [(HOME_REPO.to_string(), repo)].into(),
        now_ms,
        ..Default::default()
    })
    .unwrap()
}

/// batcher.local and the wake audit through the engine: batcher.local adopts the undriven round
/// and certifies it green, and the landing it then asks fails, so it asks to keep the landing's
/// output. The probe and the certify start are answered at the program's boundary; the certify
/// leg's end is the world's.
fn adopt_certify_and_land(w: &World, running: bool) -> Said {
    use deciders::batcher_local as bl;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let once = [
        (bl::OBSERVE.to_string(), undriven_round(now_ms)),
        (bl::CERTIFY.to_string(), "{}".to_string()),
    ]
    .into();
    let mut ended = false;
    drive(w, running, &[bl::NAME, OTHER_TASK], once, &mut |said| {
        let Some((_, input, _)) = said.iter().find(|(n, _, _)| n == bl::CERTIFY) else {
            return vec![];
        };
        if std::mem::replace(&mut ended, true) {
            return vec![];
        }
        let leg: bl::Leg = serde_json::from_str(input).unwrap();
        let ran = runtime::units::UnitRan {
            handle: runtime::units::UnitHandle::of(bl::NAME, &leg.unit).unwrap(),
            exit: runtime::units::Exit::Code(0),
            duration_ms: 1,
        };
        vec![Submit::new("certify-ran", bl::STREAM, ran.event_kind())]
    })
}

fn kept_outputs(w: &World) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(w.root.path().join("run/rounds"))
        .map(|rd| {
            rd.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

#[test_id(t2u2uox)]
#[test]
fn batcher_local_keeps_a_refused_landings_output_through_the_running_program_and_fails_naming_it_when_it_is_not_running(
) {
    use deciders::batcher_local::{KEEP_CERTIFY_OUTPUT, LAND};

    let w = world();
    let said = adopt_certify_and_land(&w, true);
    let land = asked(&said, LAND);
    let refused = land
        .first()
        .and_then(|(_, _, r)| r.as_ref().err())
        .unwrap_or_else(|| panic!("{said:#?}"))
        .clone();
    let kept = asked(&said, KEEP_CERTIFY_OUTPUT);
    assert_eq!(
        kept.first().map(|(_, _, r)| r.clone()),
        Some(Ok("{}".into())),
        "{said:#?}"
    );
    let file = kept_outputs(&w);
    assert_eq!(file.len(), 1, "{file:?}");
    assert!(file[0].starts_with("round-7.land-"), "{file:?}");
    let text = std::fs::read_to_string(w.root.path().join("run/rounds").join(&file[0])).unwrap();
    assert_eq!(text, refused);

    let w = world();
    let said = adopt_certify_and_land(&w, false);
    let why = asked(&said, KEEP_CERTIFY_OUTPUT)
        .first()
        .and_then(|(_, _, r)| r.as_ref().err())
        .unwrap_or_else(|| panic!("{said:#?}"))
        .clone();
    assert!(why.contains(WORKER), "{why}");
    assert!(kept_outputs(&w).is_empty(), "nothing is written");
    let failed_at = said
        .iter()
        .position(|(n, _, _)| n == KEEP_CERTIFY_OUTPUT)
        .unwrap();
    assert!(
        said[failed_at..]
            .iter()
            .any(|(n, _, _)| n == runtime_watchers::checks::wake_audit::READS),
        "the other task's row still ran after the failure: {said:#?}"
    );
}

/// One request for `name` run by the service's `Effects` over the program, running or not.
fn ask(running: bool, name: &str, input: &str) -> Result<String, String> {
    ask_in(&world(), running, name, input)
}

pub(crate) fn ask_in(w: &World, running: bool, name: &str, input: &str) -> Result<String, String> {
    let effects = Effects {
        programs: Some(Arc::new(hosted(w, running))),
        ..Effects::default()
    };
    runtime::host::EffectRunner::run(
        &effects,
        "k",
        &runtime::EffectSpec::keyed(name, "k", input, 30_000),
    )
}

#[test_id(tq0b6xe)]
#[test]
fn the_transitions_and_throughput_requests_are_answered_by_the_running_program_and_fail_naming_it_when_it_is_not(
) {
    use deciders::{watch_throughput as throughput, watch_transitions as transitions};
    for name in [
        transitions::OBSERVE,
        transitions::LOG_APPEND,
        transitions::UNANSWERED,
        throughput::OBSERVE,
        throughput::CLEAR,
    ] {
        let answered = ask(true, name, "not a request");
        if let Err(why) = &answered {
            assert!(!why.contains("not running"), "{name}: {why}");
        }
        let down = ask(false, name, "not a request").unwrap_err();
        assert!(
            down.contains(WORKER) && down.contains("not running"),
            "{name}: {down}"
        );
    }
}

#[test_id(tp5ys9k)]
#[test]
fn the_transitions_row_asks_its_observe_of_the_running_program_and_with_it_stopped_the_other_row_still_runs(
) {
    let rows = [deciders::watch_transitions::NAME, OTHER_TASK];
    let w = world();
    let named = BTreeMap::from([
        (
            spira_config::process::TOML_ENV.to_string(),
            w.toml.to_string_lossy().into_owned(),
        ),
        (
            "SPIRA_HOME".to_string(),
            spira_config::resolve::locate_home_for_process()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        ),
        (
            "PATH".to_string(),
            std::env::var("PATH").unwrap_or_default(),
        ),
    ]);
    spira_config::process::config_with(&named).expect("the scheduler's config resolves");
    let said = drive(&w, true, &rows, BTreeMap::new(), &mut |_| vec![]);
    let observe = asked(&said, deciders::watch_transitions::OBSERVE);
    assert!(!observe.is_empty(), "{said:#?}");
    if let Err(why) = &observe[0].2 {
        assert!(!why.contains("not running"), "{why}");
    }
    let said = drive(&w, false, &rows, BTreeMap::new(), &mut |_| vec![]);
    let why = asked(&said, deciders::watch_transitions::OBSERVE)
        .first()
        .and_then(|(_, _, r)| r.as_ref().err())
        .unwrap_or_else(|| panic!("{said:#?}"));
    assert!(why.contains(WORKER), "{why}");
    assert!(
        !asked(&said, runtime_watchers::checks::wake_audit::READS).is_empty(),
        "{said:#?}"
    );
}

#[test_id(tr8fd1w)]
#[test]
fn the_running_program_appends_a_log_line_and_answers_what_stood_when_an_observe_went_unanswered() {
    let w = world();
    let path = ask_in(
        &w,
        true,
        deciders::watch_transitions::LOG_APPEND,
        "one line",
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "one line\n",
        "{path}"
    );
    assert!(
        path.starts_with(&w.root.path().join("run").to_string_lossy().into_owned()),
        "{path}"
    );
    let asked = deciders::watch_transitions::Unasked {
        asked_at_ms: 1_000,
        at_ms: 2_000,
        why: "timed out".into(),
        timed_out: false,
    };
    let answer = ask_in(
        &w,
        true,
        deciders::watch_transitions::UNANSWERED,
        &serde_json::to_string(&asked).unwrap(),
    )
    .unwrap();
    let stood: deciders::watch_transitions::Unanswered = serde_json::from_str(&answer).unwrap();
    assert_eq!(stood.activation, None);
    assert_eq!(stood.maintenance, None);
}
