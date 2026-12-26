//! `dwarves set` / `unset` / `pool` through the binary, against the lock every config writer takes.

use std::process::{Command, Stdio};

const TARGET: &str = "# the operator's note\n[spira]\nid_prefix = \"sp\"\n";
const SENTINEL: &str =
    "\n[repo.held]\npath = \"/held\"\nmode = \"queue.local\"\nbase = \"local/main\"\n";

/// Runs the verb while this process holds the lock, writes as the holder, then releases it.
fn verb_behind_the_lock(before: &str, args: &[&str]) -> String {
    let d = testkit::TempDir::new("dwarves-config-lock");
    let target = d.path().join("target.toml");
    std::fs::write(&target, before).unwrap();
    let held = spira_config::lock_config(&target).unwrap();

    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let mut child = Command::new(testkit::bin_exe("dwarves"))
        .env_clear()
        .env(
            "SPIRA_TOML",
            spira_config::process::fixture_toml(d.path(), &[]),
        )
        .env("SPIRA_HOME", home)
        .env("SPIRA_TOML_FILE", &target)
        .args(args)
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    while child.try_wait().unwrap().is_none()
        && !testkit::flock_has_waiter(&d.path().join(".target.toml.lock"))
    {
        std::thread::yield_now();
    }
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        before,
        "written while the lock was held"
    );
    spira_config::write_atomic(&target, &format!("{before}{SENTINEL}")).unwrap();
    drop(held);
    assert!(child.wait().unwrap().success());
    std::fs::read_to_string(&target).unwrap()
}

#[test_id(tnbxk1e)]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "only Linux lists who waits for a lock"
)]
#[test]
fn pool_waits_for_the_lock_and_keeps_the_holders_write_and_the_comments() {
    let after = verb_behind_the_lock(TARGET, &["pool", "3"]);
    assert!(
        after.contains("max_dwarves = 3") && after.contains("[repo.held]"),
        "{after}"
    );
    assert!(after.contains("# the operator's note"), "{after}");
}

#[test_id(tixnvyh)]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "only Linux lists who waits for a lock"
)]
#[test]
fn set_waits_for_the_lock_and_keeps_what_its_holder_wrote() {
    let after = verb_behind_the_lock(TARGET, &["set", "2"]);
    assert!(
        after.contains("max_live_dwarves = 2") && after.contains("[repo.held]"),
        "{after}"
    );
}

#[test_id(tbgz5y8)]
#[test]
fn set_records_the_fleet_ceiling_as_the_operators_write() {
    let d = testkit::TempDir::new("dwarves-config-writer");
    let target = d.path().join("target.toml");
    std::fs::write(&target, TARGET).unwrap();
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let status = Command::new(testkit::bin_exe("dwarves"))
        .env_clear()
        .env(
            "SPIRA_TOML",
            spira_config::process::fixture_toml(d.path(), &[]),
        )
        .env("SPIRA_HOME", home)
        .env("SPIRA_TOML_FILE", &target)
        .args(["set", "2"])
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        spira_config::writers::writer_of(std::slice::from_ref(&target), "spira.max_live_dwarves")
            .unwrap(),
        Some(spira_config::writers::Writer::Operator)
    );
}

#[test_id(t2hg03c)]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "only Linux lists who waits for a lock"
)]
#[test]
fn unset_waits_for_the_lock_and_keeps_what_its_holder_wrote() {
    let after = verb_behind_the_lock(&format!("{TARGET}max_live_dwarves = 5\n"), &["unset"]);
    assert!(
        !after.contains("max_live_dwarves") && after.contains("[repo.held]"),
        "{after}"
    );
}

#[test_id(tfdgxcu)]
#[test]
fn pool_records_the_task_pool_as_the_operators_write() {
    let d = testkit::TempDir::new("dwarves-pool-writer");
    let target = d.path().join("target.toml");
    std::fs::write(&target, TARGET).unwrap();
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let status = Command::new(testkit::bin_exe("dwarves"))
        .env_clear()
        .env(
            "SPIRA_TOML",
            spira_config::process::fixture_toml(d.path(), &[]),
        )
        .env("SPIRA_HOME", home)
        .env("SPIRA_TOML_FILE", &target)
        .args(["pool", "3"])
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        spira_config::writers::writer_of(std::slice::from_ref(&target), "spira.max_dwarves")
            .unwrap(),
        Some(spira_config::writers::Writer::Operator)
    );
}
