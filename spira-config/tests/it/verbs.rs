use std::process::Command;

const DISPATCHED: &str = "\
    deps env-bootstrap export get init link-model-bin local-pass registry-index repo resolve \
    retire rune schema set unit unset validate";

#[test_id(tylbji0)]
#[test]
fn verbs_are_stated_with_no_config_or_socket_and_nothing_is_written() {
    let dir = testkit::TempDir::new("spira-config-verbs");
    let o = Command::new(testkit::bin_exe("spira-config"))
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
