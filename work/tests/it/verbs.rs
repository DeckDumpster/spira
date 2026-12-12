use std::process::Command;

const DISPATCHED: &str = "\
    ack ask blocked census checks cite-check close-other crates dep-add done fence file \
    file-followup groom hel help incident label-add label-remove landing-pass law list logs \
    mender note note-on open-items pass-done prime queue read relate reopen review search show \
    sop source-verdict split stack-on statute-check strand submit superseded-by test verdict";

#[test_id(trh8mt8)]
#[test]
fn verbs_are_stated_with_no_config_or_socket_and_nothing_is_written() {
    let dir = testkit::TempDir::new("work-verbs");
    let o = Command::new(testkit::bin_exe("work"))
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
