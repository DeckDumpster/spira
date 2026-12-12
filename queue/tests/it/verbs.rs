use std::process::Command;

const DISPATCHED: &str = "\
    abandon absolve backfill-carriers batch check-config claim eject flush forced-suites \
    hand-land help land-local mode-switch open-batch protect publish publish-settle \
    rebase-waiting regate release resubmit revert rework rollback-local round settle-landed \
    stats step submit to-forge to-local verdict";

#[test_id(tbs1b83)]
#[test]
fn verbs_are_stated_with_no_config_or_socket_and_nothing_is_written() {
    let dir = testkit::TempDir::new("queue-verbs");
    let o = Command::new(testkit::bin_exe("queue"))
        .arg("--verbs")
        .env_clear()
        .current_dir(dir.path())
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!((o.status.code(), err.as_ref()), (Some(0), ""));
    let said = String::from_utf8(o.stdout).unwrap();
    let listed: Vec<&str> = said.lines().collect();
    for verb in DISPATCHED.split_whitespace() {
        assert!(listed.contains(&verb), "{verb} is not listed:\n{said}");
    }
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}
