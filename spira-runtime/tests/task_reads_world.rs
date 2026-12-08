//! A look that reaches the store through `World`'s `lc_call` fallback is recorded under its row.
//!
//! Its own test target: the config door names one lifecycle socket for the whole process.

#[macro_use]
extern crate spira_test_id;

use spira_runtime::tasks::{self, Task};
use spira_runtime::Effects;

fn observe_of(name: &str) -> (&'static Task, runtime::EffectSpec) {
    let row = tasks::all().find(|t| t.name == name).unwrap();
    let effect = row
        .effects
        .iter()
        .find(|e| e.ends_with(".observe"))
        .unwrap();
    (
        row,
        runtime::EffectSpec::keyed(effect.to_string(), effect.to_string(), String::new(), 5_000),
    )
}

#[test_id(tisu9az)]
#[test]
fn a_look_read_through_the_world_fallback_is_recorded_under_its_row() {
    let dir = testkit::TempDir::new("task-reads-world");
    let sock = dir.path().join("lc.sock");
    let run = dir.path().join("run");
    std::fs::create_dir_all(&run).unwrap();
    let toml = spira_config::process::fixture_toml(
        &dir,
        &[
            ("SPIRA_LC_SOCKET", sock.to_str().unwrap()),
            ("SPIRA_RUN", run.to_str().unwrap()),
        ],
    );
    let _env = testkit::env(&[("SPIRA_TOML", toml.to_str())]);
    let door = spira_lc::door::MemoryDoor::serve(&sock).unwrap();
    let mut settings = spira_runtime::fixture::fixture();
    settings.world.lc_socket = sock.clone();
    let effects = Effects {
        world: settings.world.clone(),
        ..Effects::default()
    };
    let (row, spec) = observe_of("claim-count");
    let run_look = row.runners.iter().find(|r| r.0 == spec.name).unwrap().1;
    let unscoped = run_look(&effects, &spec.name, &spec);
    assert!(
        !door.task_reads().unwrap().contains_key("claim-count"),
        "a look made under no task scope records nothing"
    );
    let scoped =
        spira_store::lc_call::as_task("claim-count", || run_look(&effects, &spec.name, &spec));
    assert_eq!(
        (unscoped.is_ok(), scoped.is_ok()),
        (true, true),
        "both runs reached the door: {unscoped:?} {scoped:?}"
    );
    assert!(
        door.task_reads().unwrap().contains_key("claim-count"),
        "{:?}",
        door.task_reads().unwrap()
    );
}
