use spira_test_id::test_id;
use std::process::Command;

const DISPATCHED: &str = "\
    brief-check look machinery overrule rule";

#[test_id(ts90bfu)]
#[test]
fn verbs_are_stated_with_no_config_or_socket_and_nothing_is_written() {
    let dir = testkit::TempDir::new("steward-verbs");
    let o = Command::new(testkit::bin_exe("steward"))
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
