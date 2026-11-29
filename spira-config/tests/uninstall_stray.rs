//! `spira/uninstall.sh` is the subject: its stray sweep runs under `bash` against a throwaway
//! unit directory and a stub `systemctl`. The install-to-uninstall round trip on real systemd
//! stays acceptance's (`release/src/acceptance/phases.rs`).

#[macro_use]
extern crate spira_test_id;
use std::path::{Path, PathBuf};
use std::process::Command;

fn unit_dir(d: &Path) -> PathBuf {
    let units = d.join(".config/systemd/user");
    std::fs::create_dir_all(&units).unwrap();
    units
}

/// Runs `uninstall.sh --yes` for instance `t1` with `d` as HOME; returns its combined output.
fn uninstall_t1(d: &Path) -> String {
    let (code, out) = uninstall_t1_status(d);
    assert_eq!(code, Some(0), "{out}");
    out
}

fn uninstall_t1_status(d: &Path) -> (Option<i32>, String) {
    let spira = testkit::manifest_dir().parent().unwrap().join("spira");
    let release = d.join("release");
    std::fs::create_dir_all(release.join("bin")).unwrap();
    std::os::unix::fs::symlink(testkit::bin_exe("spira-config"), release.join("bin/spira-config")).unwrap();
    let install = testkit::manifest_dir().parent().unwrap().join("install");
    let units_install = testkit::built_beside(&install, &std::env::current_exe().unwrap(), "units-install");
    std::os::unix::fs::symlink(units_install, release.join("bin/units-install")).unwrap();
    testkit::write_exe(d.join("systemctl"), "#!/bin/bash\nexit 0\n");
    testkit::write_exe(d.join("loginctl"), "#!/bin/bash\nexit 0\n");
    let toml = spira_config::process::fixture_toml(d, &[("SPIRA_INSTANCE", "t1")]);
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let o = Command::new("bash")
        .env_clear()
        .arg(spira.join("uninstall.sh"))
        .arg("--yes")
        .env("PATH", format!("{}:{}:/usr/bin:/bin", release.join("bin").display(), spira.display()))
        .env("HOME", d)
        .env("SPIRA_RELEASE", &release)
        .env("SPIRA_HOME", home)
        .env("SPIRA_TOML", toml)
        .env("SPIRA_INSTANCE", "t1")
        .env("SPIRA_SYSTEMCTL", d.join("systemctl"))
        .env("SPIRA_LOGINCTL", d.join("loginctl"))
        .output()
        .unwrap();
    let out = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    assert!(out.contains("Spira instance: t1"), "{out}");
    (o.status.code(), out)
}

// covers: UC-instance-lifecycle-40
#[test_id(th7p4ec)]
#[test]
fn the_stray_sweep_reports_a_planted_unit_it_does_not_own_and_leaves_it_in_place() {
    let dir = testkit::TempDir::new("uninstall-stray");
    let d = dir.path();
    let units = unit_dir(d);
    std::fs::write(units.join("spira-legacy-stray.service"), "[Unit]\nDescription=stray\n").unwrap();
    std::fs::write(units.join("dolt-beads.service"), "[Unit]\nDescription=owned\n").unwrap();
    let out = uninstall_t1(d);
    assert!(out.contains("STRAY"), "{out}");
    assert!(out.contains("spira-legacy-stray.service"), "{out}");
    assert!(!out.contains("STRAY  dolt-beads.service"), "an owned unit is not a stray: {out}");
    assert!(units.join("spira-legacy-stray.service").exists(), "a stray is reported, never deleted");
}

const LEDGERS: [&str; 2] = [".spira-installed-units", ".spira-deferred-enable"];

#[test_id(t6qllj2)]
#[test]
fn uninstall_prunes_the_units_it_removed_from_both_ledgers_and_keeps_foreign_lines() {
    let dir = testkit::TempDir::new("uninstall-ledger-prune");
    let d = dir.path();
    let units = unit_dir(d);
    for ledger in LEDGERS {
        std::fs::write(units.join(ledger), "dolt-beads.service\nnot-spira.service\n").unwrap();
    }
    let out = uninstall_t1(d);
    for ledger in LEDGERS {
        let left = std::fs::read_to_string(units.join(ledger)).unwrap();
        assert_eq!(left, "not-spira.service\n", "{ledger}: {out}");
    }
}

#[test_id(te5x4zh)]
#[test]
fn uninstall_deletes_a_ledger_that_names_only_units_it_removed() {
    let dir = testkit::TempDir::new("uninstall-ledger-delete");
    let d = dir.path();
    let units = unit_dir(d);
    for ledger in LEDGERS {
        std::fs::write(units.join(ledger), "dolt-beads.service\nspira-runtime-t1.service\n").unwrap();
    }
    let out = uninstall_t1(d);
    let left: Vec<_> = std::fs::read_dir(&units).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert!(left.is_empty(), "the unit directory is back to empty, not {left:?}: {out}");
}

#[test_id(t7e25se)]
#[test]
fn uninstall_leaves_a_ledger_it_cannot_rewrite_and_exits_nonzero() {
    let dir = testkit::TempDir::new("uninstall-ledger-unwritable");
    let d = dir.path();
    let units = unit_dir(d);
    let body = "dolt-beads.service\nnot-spira.service\n";
    std::fs::write(units.join(LEDGERS[0]), body).unwrap();
    std::fs::create_dir(units.join(format!("{}.tmp", LEDGERS[0]))).unwrap();
    let (code, out) = uninstall_t1_status(d);
    assert_eq!(std::fs::read_to_string(units.join(LEDGERS[0])).unwrap_or_default(), body, "{out}");
    assert_eq!(code, Some(1), "{out}");
    assert!(out.contains("could not prune .spira-installed-units"), "{out}");
}
