// The reconcile tasks' requests that leave the store, asked through the service's own effect
// path: answered by the running host program, and failing by naming it when it is not running
// while a request no program serves still runs.

use std::sync::Arc;

use runtime::ports::VirtualClock;
use runtime::programs::declared;
use runtime::EffectSpec;
use runtime_host::programs::Hosted;
use spira_runtime::Effects;
use testkit::lc_store::LcStore;

use crate::{Program, PROGRAM};

pub(crate) struct World {
    pub(crate) effects: Effects,
    pub(crate) run: std::path::PathBuf,
    _root: testkit::TempDir,
    _store: LcStore,
}

pub(crate) fn world(up: bool) -> World {
    let store = LcStore::serving("host-reconcile-requests");
    let root = testkit::TempDir::new("host-reconcile");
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
    let effects = declared(&testkit::manifest_dir().join(".."))
        .unwrap()
        .into_iter()
        .find(|d| d.program == PROGRAM)
        .map(|d| d.effects)
        .unwrap_or_default();
    let programs = Hosted::new([PROGRAM.to_string()], Arc::new(program))
        .on_virtual_clock(VirtualClock::new(0))
        .running(PROGRAM, effects);
    let world = task_kernel::world::World {
        lc_socket: store.socket().to_path_buf(),
        run_dir: run.clone(),
        ..Default::default()
    };
    World {
        effects: Effects {
            world,
            programs: Some(Arc::new(programs)),
            ..Effects::default()
        },
        run,
        _root: root,
        _store: store,
    }
}

pub(crate) fn ask(w: &World, name: &str, input: &str) -> Result<String, String> {
    use runtime::host::EffectRunner;
    w.effects
        .run(name, &EffectSpec::keyed(name, name, input, 10_000))
}

const ASK_JOB: &str = r#"{"id":"sp-ask1","work":"sp-work1","reason":"done"}"#;

#[test_id(tn6j4vc)]
#[test]
fn the_running_program_answers_each_request_the_incident_and_content_and_ask_rows_make() {
    let w = world(true);
    let log = w.run.join("settle.log");
    let said = ask(&w, "incident.alarms.observe", "{}").expect("the alarms observe is answered");
    assert!(said.contains("\"attempts\""), "{said}");
    let attempt = r#"{"id":"m1","delivered":true,"at":5,"caller":"c","kind":"k","reference":"r"}"#;
    assert_eq!(
        ask(&w, "incident.alarms.attempt", attempt).unwrap(),
        "recorded"
    );
    assert_eq!(
        ask(&w, "incident.settle.observe", r#"{"incidents":[]}"#).unwrap(),
        r#"{"incidents":[]}"#
    );
    let line = serde_json::json!({"text": "settle: waiting sp-i: why", "log": log}).to_string();
    assert_eq!(ask(&w, "incident.settle.log", &line).unwrap(), "logged");
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        "settle: waiting sp-i: why\n"
    );
    let head = ask(&w, "content.close.observe", "head:7").expect("the head is answered");
    assert!(head.contains("\"through_seq\":7"), "{head}");
    let refused = ask(&w, "content.close.close", r#"{"id":"-x"}"#).unwrap_err();
    assert!(refused.contains("not a bead id"), "{refused}");
    for name in ["asks.verify.close", "asks.verify.withdraw"] {
        let why = ask(&w, name, ASK_JOB).unwrap_err();
        assert!(why.contains("sp-ask1"), "{name}: {why}");
        assert!(
            !why.contains("not running"),
            "{name}: the program ran it: {why}"
        );
    }
}

#[test_id(tz1x8fm)]
#[test]
fn with_the_program_not_running_each_request_fails_naming_it_and_a_request_no_program_serves_still_runs(
) {
    let w = world(false);
    for (name, input) in [
        ("incident.alarms.observe", "{}"),
        ("incident.alarms.attempt", r#"{"delivered":true}"#),
        ("incident.settle.observe", r#"{"incidents":[]}"#),
        ("incident.settle.log", r#"{"text":"x"}"#),
        ("content.close.observe", "head:7"),
        ("content.close.close", r#"{"id":"sp-b"}"#),
        ("asks.verify.close", ASK_JOB),
        ("asks.verify.withdraw", ASK_JOB),
    ] {
        let why = ask(&w, name, input).unwrap_err();
        assert!(why.contains(PROGRAM), "{name}: {why}");
    }
    let other = "store.call";
    let ran = ask(&w, other, r#"{"argv":["list-duties"]}"#);
    assert!(
        !ran.as_ref().is_err_and(|e| e.contains(PROGRAM)),
        "{other}: {ran:?}"
    );
}

#[test_id(tj5d8wq)]
#[test]
fn the_content_observe_reads_a_halted_world_as_halted_refuses_an_unknown_input_and_asks_the_served_store_for_the_dry_run(
) {
    let w = world(true);
    let dry = ask(&w, "content.close.observe", "since:3 sp-a").unwrap_or_else(|e| e);
    assert!(
        dry.contains("reconcile-content"),
        "the served store was asked for the dry run: {dry}"
    );
    for bad in ["nonsense", "since:x", "since:3 -r"] {
        let why = ask(&w, "content.close.observe", bad).unwrap_err();
        assert!(why.contains("unknown input"), "{bad}: {why}");
    }
    std::fs::write(w.run.join("world.halted"), "").unwrap();
    let halted = ask(&w, "content.close.observe", "since:3").expect("a halted world is answered");
    assert!(halted.contains("\"world_halted\":true"), "{halted}");
}
