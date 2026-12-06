#[macro_use]
extern crate spira_test_id;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn wrapper(path: &std::ffi::OsStr) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_stall-capture"));
    c.env_clear().env("PATH", path).stdin(Stdio::null());
    c
}

/// A wrapper running a child that prints `ready` and then blocks reading a pipe nobody writes.
fn blocked(path: &std::ffi::OsStr) -> (Child, BufReader<std::process::ChildStderr>) {
    let mut child = wrapper(path)
        .args(["/bin/sh", "-c", "echo ready >&2; exec /bin/sleep 300"])
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut err = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    err.read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    (child, err)
}

fn term(child: &Child) {
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
}

fn rest(mut err: BufReader<std::process::ChildStderr>) -> String {
    let mut t = String::new();
    err.read_to_string(&mut t).unwrap();
    t
}

fn pid_of(text: &str) -> u32 {
    text.split("test process ").nth(1).and_then(|s| s.split_whitespace().next()).and_then(|p| p.parse().ok()).expect(text)
}

#[test_id(tl4o74e)]
#[test]
fn the_childs_exit_code_and_signal_are_the_wrappers_own() {
    let code = wrapper("/nonexistent".as_ref()).args(["/bin/sh", "-c", "exit 7"]).status().unwrap();
    assert_eq!(code.code(), Some(7));
    let sig = wrapper("/nonexistent".as_ref()).args(["/bin/sh", "-c", "kill -SEGV $$"]).status().unwrap();
    assert_eq!(sig.signal(), Some(libc::SIGSEGV));
    let missing = wrapper("/nonexistent".as_ref()).arg("/no/such/test").output().unwrap();
    assert_eq!(missing.status.code(), Some(127));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("stall-capture: cannot run /no/such/test"));
}

#[test_id(teocc1h)]
#[test]
fn a_sigterm_prints_what_the_one_child_was_blocked_on_then_kills_it_and_names_a_missing_backtrace_program() {
    let empty = testkit::TempDir::new("stall-capture-empty-path");
    let (mut child, err) = blocked(empty.path().as_os_str());
    term(&child);
    let status = child.wait().unwrap();
    let text = rest(err);
    assert_eq!(status.signal(), Some(libc::SIGKILL), "{text}");
    for want in ["stall-capture: wchan: thread ", "stall-capture: kernel stack: ", "stall-capture: io: rchar: ", "stall-capture: pressure io: some ", "stall-capture: pressure cpu: some "] {
        assert!(text.contains(want), "{want}: {text}");
    }
    assert_eq!(text.matches("stall-capture: backtrace: unavailable: eu-stack is not on PATH").count(), 1, "{text}");
    assert!(!std::path::Path::new(&format!("/proc/{}", pid_of(&text))).exists(), "the test process is gone: {text}");
}

#[test_id(t2z0jee)]
#[test]
fn a_backtrace_program_that_hangs_costs_two_seconds_and_the_kill_still_comes() {
    let bin = testkit::TempDir::new("stall-capture-slow-bt");
    testkit::write_exe(bin.path().join("eu-stack"), "#!/bin/sh\nexec sleep 60\n");
    let (mut child, err) = blocked(&format!("/usr/bin:/bin:{}", bin.path().display()).as_ref());
    let started = Instant::now();
    term(&child);
    child.wait().unwrap();
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    let text = rest(err);
    assert!(text.contains("stall-capture: backtrace: unavailable: eu-stack did not finish in 2s"), "{text}");
}

#[test_id(tmi444o)]
#[test]
fn a_backtrace_is_printed_line_by_line_and_capped() {
    let bin = testkit::TempDir::new("stall-capture-bt");
    testkit::write_exe(bin.path().join("eu-stack"), "#!/bin/sh\nfor i in $(seq 1 100); do echo \"#$i frame_$i\"; done\n");
    let (mut child, err) = blocked(&format!("/usr/bin:/bin:{}", bin.path().display()).as_ref());
    term(&child);
    child.wait().unwrap();
    let text = rest(err);
    assert!(text.contains("stall-capture: backtrace: #1 frame_1\n") && text.contains("stall-capture: backtrace: #80 frame_80\n"), "{text}");
    assert!(!text.contains("frame_81") && text.contains("stall-capture: backtrace: 20 more lines not shown"), "{text}");
}
