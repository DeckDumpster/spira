// The requests the intake and trigger tasks make of the host program, through the service's
// `Effects`: with the built program running each is answered by it, and with it not running each
// fails naming it while a store write the scheduler runs itself still answers.

use std::sync::Arc;

use runtime::host::EffectRunner;
use runtime::ports::VirtualClock;
use runtime::EffectSpec;
use runtime_host::programs::Hosted;
use spira_runtime::Effects;
use testkit::lc_store::LcStore;

use crate::{Program, PROGRAM};

const HOSTED: &[&str] = &[
    "intake.filings.file",
    "intake.filings.append",
    "incident.file.observe",
    "incident.file.run",
    "duties.release",
    "trigger.groom.observe",
    "trigger.groom.file",
    "trigger.mimir.observe",
    "trigger.mimir.file",
    "trigger.warden.observe",
    "trigger.warden.file",
];

pub(crate) fn effects(up: bool, store: &LcStore, root: &testkit::TempDir) -> Effects {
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
    let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
    let named = declared
        .into_iter()
        .find(|d| d.program == PROGRAM)
        .map(|d| d.effects)
        .unwrap_or_default();
    Effects {
        world: task_kernel::world::World {
            lc_socket: store.socket().to_path_buf(),
            run_dir: run,
            ..Default::default()
        },
        programs: Some(Arc::new(
            Hosted::new([PROGRAM.to_string()], Arc::new(program))
                .on_virtual_clock(VirtualClock::new(0))
                .running(PROGRAM, named),
        )),
        ..Effects::default()
    }
}

pub(crate) fn ask(e: &Effects, name: &str, input: &str) -> Result<String, String> {
    e.run("k", &EffectSpec::keyed(name, "k", input, 30_000))
}

#[test_id(tk9v3xn)]
#[test]
fn each_intake_and_trigger_request_that_leaves_the_store_is_answered_by_the_running_program() {
    let store = LcStore::serving("host-intake-up");
    let root = testkit::TempDir::new("host-intake-up");
    let e = effects(true, &store, &root);
    assert_eq!(
        ask(&e, "trigger.warden.observe", "{}"),
        Ok(r#"{"halted":false}"#.into())
    );
    assert_eq!(
        ask(&e, "incident.file.observe", r#"{"config":{},"rows":[]}"#),
        Ok("{}".into())
    );
    for name in HOSTED {
        let said = ask(&e, name, "not an input");
        let why = said.expect_err(name);
        assert!(
            !why.contains("runs no effect") && !why.contains("not running"),
            "{name}: {why}"
        );
    }
}

#[test_id(tb6y1hr)]
#[test]
fn with_the_program_not_running_each_such_request_fails_naming_it_and_a_store_write_the_scheduler_runs_still_answers(
) {
    let store = LcStore::serving("host-intake-down");
    let root = testkit::TempDir::new("host-intake-down");
    let e = effects(false, &store, &root);
    for name in HOSTED {
        let why = ask(&e, name, "{}").unwrap_err();
        assert!(why.contains(PROGRAM), "{name}: {why}");
    }
    let listed = ask(&e, "store.call", r#"{"argv":["list-duties"]}"#);
    assert!(listed.is_ok(), "{listed:?}");
}
