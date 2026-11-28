//! `spira-config set` / `unset` through the binary, against the lock every config writer takes.

#[macro_use]
extern crate spira_test_id;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Command, Stdio};

const REPO: &str = "[repo.r]\npath = \"/x\"\nmode = \"queue.local\"\nbase = \"local/main\"\n";

fn command(dir: &Path, args: &[&str]) -> Command {
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let mut c = Command::new(testkit::bin_exe("spira-config"));
    c.env_clear().env("SPIRA_TOML", spira_config::process::fixture_toml(dir, &[])).env("SPIRA_HOME", home).args(args);
    c
}

fn has_a_waiter(lock: &Path) -> bool {
    let inode = format!(":{}", std::fs::metadata(lock).unwrap().ino());
    let locks = std::fs::read_to_string(Path::new(system_paths::PROC).join("locks")).unwrap();
    locks.lines().any(|l| l.contains("->") && l.split_whitespace().any(|f| f.ends_with(&inode)))
}

/// Runs the verb while this process holds the lock, writes as the holder, then releases it.
fn verb_behind_the_lock(before: &str, args: &[&str]) -> String {
    let d = testkit::TempDir::new("config-lock-cli");
    let target = d.path().join("target.toml");
    std::fs::write(&target, before).unwrap();
    let held = spira_config::lock_config(&target).unwrap();

    let mut child = command(d.path(), args).arg(&target).stdout(Stdio::null()).spawn().unwrap();
    while child.try_wait().unwrap().is_none() && !has_a_waiter(&d.path().join(".target.toml.lock")) {
        std::thread::yield_now();
    }
    assert_eq!(std::fs::read_to_string(&target).unwrap(), before, "written while the lock was held");
    spira_config::write_atomic(&target, &format!("{before}format = \"held\"\n")).unwrap();
    drop(held);
    assert!(child.wait().unwrap().success());
    std::fs::read_to_string(&target).unwrap()
}

#[test_id(tcmmrid)]
#[test]
fn the_set_verb_waits_for_the_lock_and_keeps_what_its_holder_wrote() {
    let after = verb_behind_the_lock(REPO, &["set", "repo.r.lanes", r#"["plan"]"#]);
    assert!(after.contains("lanes") && after.contains("\"held\""), "{after}");
}

#[test_id(tch9v63)]
#[test]
fn the_unset_verb_waits_for_the_lock_and_keeps_what_its_holder_wrote() {
    let after = verb_behind_the_lock(REPO, &["unset", "repo.r.base"]);
    assert!(!after.contains("local/main") && after.contains("\"held\""), "{after}");
}

#[test_id(t3b0iae)]
#[test]
fn a_refused_fixture_write_leaves_no_lock_file_beside_the_fixture() {
    let d = testkit::TempDir::new("config-lock-fixture");
    let fixtures = d.path().join("tests/fixtures");
    std::fs::create_dir_all(&fixtures).unwrap();
    let target = fixtures.join("target.toml");
    std::fs::write(&target, REPO).unwrap();

    let out = command(d.path(), &["set", "repo.r.base", "local/other"]).arg(&target).output().unwrap();

    assert!(!out.status.success(), "{out:?}");
    assert_eq!(std::fs::read_dir(&fixtures).unwrap().count(), 1);
}
