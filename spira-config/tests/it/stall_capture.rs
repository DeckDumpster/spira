use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::Duration;

/// The backtrace program exits, but what it leaves behind keeps its output open: the same shape as
/// one that cannot be spawned or reaped in time, where only the capture's own bound ends the wait.
#[test_id(tj5yo9t)]
#[test]
fn a_backtrace_program_that_never_delivers_is_reported_as_unfinished() {
    let tmp = testkit::TempDir::new("stall-unbounded");
    testkit::write_exe(
        &tmp.path().join("eu-stack"),
        "#!/bin/sh\necho frame\ntail -f /dev/null &\n",
    );
    let wrapper = testkit::built_beside(
        &testkit::manifest_dir(),
        &std::env::current_exe().unwrap(),
        "stall-capture",
    );
    let path = format!(
        "{}:{}",
        tmp.path().display(),
        std::env::var("PATH").unwrap()
    );
    let mut child = Command::new(wrapper)
        .args(["1", "1", "cat"])
        .env("PATH", path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    let stderr = BufReader::new(child.stderr.take().unwrap());
    let (found, backtrace) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let line = stderr
            .lines()
            .map_while(Result::ok)
            .find(|l| l.contains("stall-capture: backtrace: "));
        let _ = found.send(line);
    });
    // clock-safe: only caps the wait for the line
    let line = backtrace.recv_timeout(Duration::from_secs(30));
    // SAFETY: a negative pid names the group spawned above.
    unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
    child.wait().unwrap();
    assert_eq!(
        line.ok().flatten().as_deref(),
        Some("stall-capture: backtrace: unavailable: eu-stack did not finish in 2s")
    );
}
