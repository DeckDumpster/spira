// The requests the intake tasks make of the GitHub program, through the service's `Effects`: with
// the built program running each is answered by it, and with it not running each fails naming it
// while a request no program hosts still runs.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use runtime::host::EffectRunner;
use runtime::ports::VirtualClock;
use runtime::EffectSpec;
use runtime_host::programs::Hosted;
use spira_runtime::Effects;
use worker_github::intake_gh::{observe, ObservePorts, ReadRecord};

use super::{once_over, world, HOME_REPO, WORKER};

use deciders::intake_gh::Snapshot;

const HOSTED: &[&str] = &[
    "intake.gh.observe",
    "intake.gh.file_work",
    "intake.gh.file_untrusted",
    "intake.gh.digest",
    "intake.gh.unverifiable",
    "intake.gh_closeout.observe",
    "intake.gh_closeout.drain",
];

pub(crate) fn effects(running: bool) -> (Effects, super::World) {
    let w = world();
    let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
    let ours = declared.into_iter().find(|d| d.program == WORKER).unwrap();
    let once = once_over(&w, AtomicBool::new(!running));
    let programs = Hosted::new([WORKER.to_string()], Arc::new(once))
        .on_virtual_clock(VirtualClock::new(0))
        .running(WORKER, ours.effects);
    let e = Effects {
        programs: Some(Arc::new(programs)),
        ..Effects::default()
    };
    (e, w)
}

pub(crate) fn ask(e: &Effects, name: &str, input: &str) -> Result<String, String> {
    e.run("k", &EffectSpec::keyed(name, "k", input, 30_000))
}

#[test_id(tz3d8vq)]
#[test]
fn each_intake_request_that_leaves_the_store_is_answered_by_the_running_program() {
    let (e, _w) = effects(true);
    assert_eq!(
        ask(&e, "intake.gh_closeout.observe", "{}"),
        Ok(r#"{"halted":false}"#.into())
    );
    for name in HOSTED {
        if let Err(why) = ask(&e, name, "not an input") {
            assert!(
                !why.contains("runs no effect") && !why.contains("not running"),
                "{name}: {why}"
            );
        }
    }
}

#[test_id(tm8s4jc)]
#[test]
fn with_the_program_not_running_each_such_request_fails_naming_it_and_a_request_no_program_hosts_still_runs(
) {
    let (e, _w) = effects(false);
    for name in HOSTED {
        let why = ask(&e, name, "{}").unwrap_err();
        assert!(why.contains(WORKER), "{name}: {why}");
    }
    let other = ask(&e, runtime::heartbeat::PING, "");
    assert!(
        other.as_ref().err().is_none_or(|why| !why.contains(WORKER)),
        "{other:?}"
    );
}

thread_local! {
    static ANSWERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn counted(_: &str, _: Option<u16>) {
    ANSWERS.with(|a| a.set(a.get() + 1));
}

/// Every open-issue page is empty; the first `down` asks get no answer.
struct Pages {
    down: std::cell::Cell<usize>,
}

impl gh_intake::ports::Http for Pages {
    fn get(&self, _: &str, _: u64) -> Result<(u16, Vec<u8>), String> {
        if self.down.get() > 0 {
            self.down.set(self.down.get() - 1);
            return Err("connection refused".into());
        }
        Ok((200, b"[]".to_vec()))
    }
}

/// The answers one observe asked offline over two targets gets from GitHub, and what it said.
fn offline_ask(
    root: &testkit::TempDir,
    record: &std::sync::Mutex<ReadRecord>,
    http: &Pages,
) -> (usize, Snapshot) {
    let home = root.path().join(HOME_REPO);
    let map = format!("{HOME_REPO}|{}|local|local/main\n", home.display());
    let repos = || {
        Ok((
            home.clone(),
            spira_config::repos::Registry::new(Some(&map), &Default::default(), &home),
        ))
    };
    let input = serde_json::json!({
        "cfg": { "SPIRA_GH_INTAKE_REPO": "org/other", "SPIRA_GH_INTAKE_API": "https://api.test" },
        "offline": true,
        "seen": { "org/app": [], "org/other": [] },
    });
    let before = ANSWERS.with(std::cell::Cell::get);
    let said = observe(
        &ObservePorts {
            run: &root.path().join("run"),
            repos: &repos,
            stamp: &|_| String::new(),
            http,
            tally: counted,
            now_secs: &|| 1_000,
            record,
        },
        &input.to_string(),
    )
    .expect("the observe answers");
    let snap = serde_json::from_str(&said).expect("a snapshot");
    (ANSWERS.with(std::cell::Cell::get) - before, snap)
}

fn checkout() -> testkit::TempDir {
    let root = testkit::TempDir::new("github-intake-start");
    let git = root.path().join(HOME_REPO).join(".git");
    std::fs::create_dir_all(&git).unwrap();
    std::fs::write(
        git.join("config"),
        "[remote \"origin\"]\n\turl = https://github.com/org/app.git\n",
    )
    .unwrap();
    root
}

#[test_id(tdm4w7q)]
#[test]
fn an_offline_ask_reads_each_target_its_process_has_not_read_and_then_none() {
    let (root, record) = (checkout(), Default::default());
    let http = Pages { down: 0.into() };
    let (calls, snap) = offline_ask(&root, &record, &http);
    assert_eq!(calls, 2);
    assert!(snap.offline && snap.was_read("org/app") && snap.was_read("org/other"));
    let (calls, snap) = offline_ask(&root, &record, &http);
    assert_eq!(calls, 0);
    assert!(!snap.was_read("org/app") && !snap.was_read("org/other"));
}

#[test_id(th6rq2n)]
#[test]
fn a_first_read_that_failed_is_asked_again_by_the_next_offline_ask() {
    let (root, record) = (checkout(), Default::default());
    let http = Pages { down: 1.into() };
    let (calls, snap) = offline_ask(&root, &record, &http);
    assert_eq!(calls, 2);
    assert!(matches!(
        snap.pages["org/other"],
        deciders::intake_gh::Pages::Error(_)
    ));
    let (calls, snap) = offline_ask(&root, &record, &http);
    assert_eq!(calls, 1);
    assert!(snap.was_read("org/other") && !snap.was_read("org/app"));
}
