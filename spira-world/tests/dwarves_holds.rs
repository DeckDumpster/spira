//! `dwarves status`, `holds` and `lift` through the binary, over a run directory of their own.

#[macro_use]
extern crate spira_test_id;
use std::path::Path;
use std::process::Command;

use spira_config::holds::{self, Hold};

fn dwarves(d: &Path, run: &Path, args: &[&str]) -> (bool, String, String) {
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let target = d.join("target.toml");
    std::fs::write(&target, "[spira]\nid_prefix = \"sp\"\n").unwrap();
    let out = Command::new(testkit::bin_exe("dwarves"))
        .env_clear()
        .env(
            "SPIRA_TOML",
            spira_config::process::fixture_toml(d, &[("SPIRA_RUN", run.to_str().unwrap())]),
        )
        .env("SPIRA_HOME", home)
        .env("SPIRA_TOML_FILE", &target)
        .args(args)
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test_id(t8c3z0u)]
#[test]
fn status_shows_the_held_line_with_a_hold_standing_and_none_with_no_hold() {
    let d = testkit::TempDir::new("dwarves-holds-status");
    let run = d.path().join("run");
    std::fs::create_dir_all(&run).unwrap();
    let (ok, bare, err) = dwarves(d.path(), &run, &["status"]);
    assert!(
        ok && bare.contains("task pool"),
        "status did not print: {bare} {err}"
    );
    assert!(!bare.contains("held "), "{bare}");

    holds::place(
        &run,
        &Hold::overload("concierge", "sp-r084gb", 1_796_411_880_000),
    )
    .unwrap();
    let (_, held, _) = dwarves(d.path(), &run, &["status"]);
    let line = held
        .lines()
        .find(|l| l.trim_start().starts_with("held"))
        .unwrap_or_else(|| panic!("no held line: {held}"));
    assert!(
        line.contains(" 1 ") && line.contains("sp-r084gb") && line.contains("host/pressure"),
        "{line}"
    );
    let at = |needle: &str| {
        held.find(needle)
            .unwrap_or_else(|| panic!("{needle}: {held}"))
    };
    assert!(
        at("task pool") < at(line.trim()) && at(line.trim()) < at("reactive"),
        "the held line follows the task pool:\n{held}"
    );
}

#[test_id(tnvp6co)]
#[test]
fn holds_lists_each_standing_hold_and_lift_ends_one_by_explicit_act() {
    let d = testkit::TempDir::new("dwarves-holds-lift");
    let run = d.path().join("run");
    let (a, b) = (
        Hold::overload("concierge", "sp-a", 1_000),
        Hold::overload("concierge", "sp-b", 2_000),
    );
    holds::place(&run, &a).unwrap();
    holds::place(&run, &b).unwrap();
    let (_, listed, _) = dwarves(d.path(), &run, &["holds"]);
    assert!(listed.contains(&a.id) && listed.contains(&b.id), "{listed}");

    let (ok, said, _) = dwarves(d.path(), &run, &["lift", &a.id]);
    assert!(ok && said.contains("sp-a"), "{said}");
    assert_eq!(holds::standing(&run).unwrap(), std::slice::from_ref(&b));
    let lifted = holds::lifted(&run).unwrap();
    assert!(
        matches!(&lifted[..], [l] if l.hold == a && matches!(l.by, holds::LiftedBy::Explicit { .. })),
        "{lifted:?}"
    );

    let (ok, _, err) = dwarves(d.path(), &run, &["lift", &a.id]);
    assert!(
        !ok && err.contains("no standing hold"),
        "a hold already lifted is refused: {err}"
    );
    let (ok, _, _) = dwarves(d.path(), &run, &["lift"]);
    assert!(!ok, "lift names its hold");
}
