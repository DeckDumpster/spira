//! An idle hour starts neither the concierge service nor a program; a dead holder is one start.
//! Its own binary: the cockpit config is pinned once per process, and the first fixture's would win.

#[macro_use]
extern crate spira_test_id;

#[path = "git_idle_fixture/mod.rs"]
mod fixture;

use fixture::*;
use std::process::Command;

fn scope(f: &Fixture, active: bool, invocation: &str) {
    let name = spira_runtime::tasks::g::concierge_ensure::SCOPE;
    f.units.install_detail(runtime::units::UnitDetail {
        name: name.into(),
        active_state: Some(if active { "active" } else { "inactive" }.into()),
        invocation_id: Some(invocation.into()),
        ..Default::default()
    });
}

fn concierge_starts(f: &Fixture) -> usize {
    f.units
        .calls()
        .iter()
        .filter(|c| *c == "start concierge.service")
        .count()
}

#[test_id(tx2g5qt)]
#[test]
fn an_idle_hour_starts_neither_the_concierge_service_nor_a_program_and_a_dead_holder_starts_it_once(
) {
    let f = fixture(testkit::env);
    spira_config::process::with_fresh(|| {
    let run = std::path::PathBuf::from(spira_config::process::cfg("SPIRA_RUN").unwrap());
    let brain = f.dir_path().join("brain");
    std::fs::create_dir_all(&brain).unwrap();
    std::fs::write(run.join("concierge-session"), format!("sess-1\n{}\n", brain.display())).unwrap();
    scope(&f, true, "aaa");
    for stub in ["concierge.sh", "release"] {
        Command::new(stub).output().unwrap();
        assert_eq!(started(&f, stub), 1, "the {stub} stub is what PATH resolves, so a started program is seen");
    }
    std::fs::remove_file(&f.started).unwrap();
    let (first, idle, killed, restored) = (START + 5 * MINUTE, START + 65 * MINUTE, START + 75 * MINUTE, START + 95 * MINUTE);
    let (mut at_first, mut at_idle, mut at_killed) = (0, 0, 0);
    run_hours_waking(&f, &["concierge.ensure.observe", "unit.start_installed"], (&[], 0), &[first, idle, killed, restored], true, &mut |t, _| match t {
        t if t == first => at_first = concierge_starts(&f),
        t if t == idle => {
            at_idle = concierge_starts(&f);
            scope(&f, false, "aaa");
        }
        t if t == killed => {
            at_killed = concierge_starts(&f);
            scope(&f, true, "bbb");
            std::fs::write(run.join("concierge-session"), format!("sess-2\n{}\n", brain.display())).unwrap();
        }
        _ => {}
    });
    assert_eq!(at_first, 1, "the first tick starts the service once");
    assert_eq!(at_idle, 1, "an idle hour started concierge.service again: {:?} {}", f.units.calls(), last_output(&f, "concierge.ensure.observe"));
    assert_eq!(at_killed, 1, "a dead holder alone moves nothing watched, so it is not looked for: {:?}", f.units.calls());
    assert_eq!(concierge_starts(&f), 2, "the pass the session record's change woke starts a dead holder once, and the holder it brought back is no change: {:?}", f.units.calls());
    for program in ["concierge.sh", "release"] {
        assert_eq!(started(&f, program), 0, "the task started {program}");
    }
    })
    .unwrap();
}
