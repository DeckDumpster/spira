//! A tier entry that reaches the test-only daemon holds it, as a round's daemon tests do.

use spira_test_id::test_id;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use testenv::runtime::RunRequest;
use testenv::tierhost::{env_of_needs, RoundVm, TierHost};

/// A `round-vm` that runs the entry here, against the daemon in `sock`, its stderr into `said`.
const ROUND_VM: &str = r#"#!/bin/bash
here="$(dirname "$0")"
while [ $# -gt 0 ]; do
    case "$1" in --ci-entry) entry="$2" ;; --results-dir) res="$2" ;; esac
    shift
done
mkdir -p "$res"
ROUND_TEST_DOCKER_HOST="unix://$here/sock/spira-test-docker.sock" bash -c "$entry" 2> "$here/said"
echo "ok 1 1 - - - $?" > "$res/ci.result"
"#;

#[test_id(t47m8vf)]
#[test]
fn a_tier_needing_docker_rootless_waits_for_the_daemons_holder_and_then_runs() {
    let dir = testkit::TempDir::new("tier-daemon-lock");
    let sock = dir.mkdir("sock");
    let said = dir.join("said");
    let path = std::ffi::CString::new(said.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: a NUL-terminated path, read only during the call.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    testkit::write_exe(dir.path().join("round-vm"), ROUND_VM);
    let ran = dir.join("ran");
    let req = RunRequest {
        name: "n".into(),
        image: "i".into(),
        mount: dir.join("tree"),
        workdir: "work".into(),
        env: env_of_needs(&["docker-rootless".into()]),
        mounts: vec![],
        ro_mounts: vec![],
        overlays: vec![],
        argv: vec!["touch".into(), ran.display().to_string()],
        timeout: None,
        deadline: None,
        output: dir.join("tier.log"),
        cpus: None,
        pids_limit: None,
        ends_itself: false,
        offline: false,
        rootfs: false,
        tmpfs: Vec::new(),
    };
    let vm = RoundVm {
        round_vm: Ok(dir.join("round-vm")),
    };
    let held = File::open(&sock).unwrap();
    held.lock().unwrap();

    std::thread::scope(|s| {
        let tier = s.spawn(|| vm.run_once(&req, "repo"));
        let mut lines = BufReader::new(File::open(&said).unwrap());
        let mut line = String::new();
        lines.read_line(&mut line).unwrap();
        let ran_while_held = ran.exists();
        held.unlock().unwrap();
        let mut rest = String::new();
        lines.read_to_string(&mut rest).unwrap();

        assert_eq!(tier.join().unwrap().rc, 0, "{line}{rest}");
        assert!(
            line.contains("waiting for") && !ran_while_held,
            "the tier ran at once: {line}{rest}"
        );
        assert!(ran.exists(), "{line}{rest}");
    });
}
