use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::Duration;

const UNFINISHED: &str = "stall-capture: backtrace: unavailable: eu-stack did not finish in 2s";

/// Runs `stall-capture` over a hung test with `eu_stack` as the backtrace program, and returns
/// its backtrace line with the pid that program recorded in `$pid`.
fn capture_with(eu_stack: &str) -> (Option<String>, libc::pid_t) {
    let tmp = testkit::TempDir::new("stall-unbounded");
    let pid = tmp.path().join("pid");
    testkit::write_exe(
        &tmp.path().join("eu-stack"),
        &format!("#!/bin/sh\npid={}\n{eu_stack}\n", pid.display()),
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
    let recorded = std::fs::read_to_string(pid).unwrap();
    (line.ok().flatten(), recorded.trim().parse().unwrap())
}

/// The program exits, but what it leaves behind keeps its output open: the same shape as one
/// that cannot be spawned or reaped in time, where only the capture's own wait ends it.
#[test_id(tj5yo9t)]
#[test]
fn a_backtrace_program_that_never_delivers_is_reported_as_unfinished() {
    let (line, holder) = capture_with("tail -f /dev/null &\necho $! >$pid");
    // SAFETY: ends the holder this test's own script started.
    unsafe { libc::kill(holder, libc::SIGKILL) };
    assert_eq!(line.as_deref(), Some(UNFINISHED));
}

#[test_id(tune260)]
#[test]
fn a_backtrace_program_still_running_at_the_bound_is_killed() {
    let (line, program) = capture_with("echo $$ >$pid\nexec tail -f /dev/null");
    // SAFETY: signal 0 only asks whether the process exists.
    let alive = unsafe { libc::kill(program, 0) } == 0;
    assert_eq!(line.as_deref(), Some(UNFINISHED));
    assert!(!alive, "eu-stack {program} outlived the capture");
}
