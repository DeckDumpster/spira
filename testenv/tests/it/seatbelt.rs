//! The Mac sandbox around a real command, through `tools/test-sandbox/runner`.

use std::fs;
use std::process::Command;
use std::time::{Duration, Instant};

use spira_test_id::test_id;
use testenv::seatbelt::PROGRAM_ENV;

fn runs(pid: u32) -> bool {
    spira_provider_sdk::process::info(pid).is_some_and(|i| !i.ended)
}

#[test_id(tkfq653)]
#[test]
fn a_run_whose_caller_is_killed_ends_and_nothing_else_does() {
    if testenv::sandbox::usable(testenv::sandbox::PROGRAM).is_err() {
        return;
    }
    let dir = testkit::TempDir::new("sandbox-orphan");
    let pids = dir.join("pids");
    let runner = testkit::manifest_dir().join("../tools/test-sandbox/runner");
    let testenv = testkit::bin_exe("testenv");
    // The caller waits for its sandbox, which tells of a process in it through its output.
    let script = format!(
        "{} --around /bin/sh -c 'sleep 60 & echo $!; wait' > {}; true",
        runner.display(),
        pids.display()
    );
    let mut bystander = Command::new("sleep").arg("60").spawn().unwrap();
    let mut caller = Command::new(system_paths::BIN_SH)
        .args(["-c", &script])
        .env(PROGRAM_ENV, &testenv)
        .spawn()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    let inside: u32 = loop {
        if let Ok(pid) = fs::read_to_string(&pids).unwrap_or_default().trim().parse() {
            break pid;
        }
        assert!(Instant::now() < until, "the sandbox never started");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(runs(inside));
    caller.kill().unwrap();
    caller.wait().unwrap();
    while runs(inside) {
        assert!(Instant::now() < until, "it outlived its caller");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(runs(bystander.id()));
    bystander.kill().unwrap();
    bystander.wait().unwrap();
}
