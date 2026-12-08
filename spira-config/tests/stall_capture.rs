#[macro_use]
extern crate spira_test_id;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, Command, Stdio};

fn wrapper(path: &std::ffi::OsStr) -> Command {
    let mut c = Command::new(testkit::bin_exe("stall-capture"));
    c.env_clear().env("PATH", path).stdin(Stdio::null());
    c
}

/// A wrapper running a child that prints `ready` and then blocks reading a pipe nobody writes.
/// The write end of its stdin comes back too: `Child::wait` closes the one it holds, and the read would end.
fn blocked(
    path: &std::ffi::OsStr,
) -> (
    Child,
    std::process::ChildStdin,
    BufReader<std::process::ChildStderr>,
) {
    let mut child = wrapper(path)
        .args([system_paths::BIN_SH, "-c", "echo ready >&2; read line"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut err = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    err.read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    let stdin = child.stdin.take().unwrap();
    (child, stdin, err)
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
    text.split("test process ")
        .nth(1)
        .and_then(|s| s.split_whitespace().next())
        .and_then(|p| p.parse().ok())
        .expect(text)
}

#[test_id(t5pg5zj)]
#[test]
fn the_childs_exit_code_and_signal_are_the_wrappers_own() {
    let code = wrapper(system_paths::NONEXISTENT.as_ref())
        .args([system_paths::BIN_SH, "-c", "exit 7"])
        .status()
        .unwrap();
    assert_eq!(code.code(), Some(7));
    let sig = wrapper(system_paths::NONEXISTENT.as_ref())
        .args([system_paths::BIN_SH, "-c", "kill -SEGV $$"])
        .status()
        .unwrap();
    assert_eq!(sig.signal(), Some(libc::SIGSEGV));
    let missing = wrapper(system_paths::NONEXISTENT.as_ref())
        .arg("no-such-test")
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(127));
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("stall-capture: cannot run no-such-test")
    );
}

#[test_id(toa6hol)]
#[test]
fn a_sigterm_prints_what_the_one_child_was_blocked_on_then_kills_it_and_names_a_missing_backtrace_program(
) {
    let empty = testkit::TempDir::new("stall-capture-empty-path");
    let (mut child, _stdin, err) = blocked(empty.path().as_os_str());
    term(&child);
    let status = child.wait().unwrap();
    let text = rest(err);
    assert_eq!(status.signal(), Some(libc::SIGKILL), "{text}");
    for want in [
        "stall-capture: wchan: thread ",
        "stall-capture: kernel stack: ",
        "stall-capture: io: rchar: ",
        "stall-capture: pressure io: some ",
        "stall-capture: pressure cpu: some ",
    ] {
        assert!(text.contains(want), "{want}: {text}");
    }
    assert_eq!(
        text.matches("stall-capture: backtrace: unavailable: eu-stack is not on PATH")
            .count(),
        1,
        "{text}"
    );
    assert!(
        !std::path::Path::new(&format!("{}/{}", system_paths::PROC, pid_of(&text))).exists(),
        "the test process is gone: {text}"
    );
}

#[test_id(t03536u)]
#[test]
fn a_backtrace_program_that_hangs_is_given_up_on_and_the_kill_still_comes() {
    let bin = testkit::TempDir::new("stall-capture-slow-bt");
    testkit::write_exe(bin.path().join("eu-stack"), "#!/bin/sh\nexec sleep 60\n");
    let (mut child, _stdin, err) =
        blocked(format!("{}:{}", system_paths::SYSTEM_PATH_MIN, bin.path().display()).as_ref());
    term(&child);
    let status = child.wait().unwrap();
    let text = rest(err);
    assert_eq!(status.signal(), Some(libc::SIGKILL), "{text}");
    assert!(
        text.contains("stall-capture: backtrace: unavailable: eu-stack did not finish in 2s"),
        "{text}"
    );
}

#[test_id(txwuqn0)]
#[test]
fn a_backtrace_is_printed_line_by_line_and_capped() {
    let bin = testkit::TempDir::new("stall-capture-bt");
    testkit::write_exe(
        bin.path().join("eu-stack"),
        "#!/bin/sh\nfor i in $(seq 1 100); do echo \"#$i frame_$i\"; done\n",
    );
    let (mut child, _stdin, err) =
        blocked(format!("{}:{}", system_paths::SYSTEM_PATH_MIN, bin.path().display()).as_ref());
    term(&child);
    child.wait().unwrap();
    let text = rest(err);
    assert!(
        text.contains("stall-capture: backtrace: #1 frame_1\n")
            && text.contains("stall-capture: backtrace: #80 frame_80\n"),
        "{text}"
    );
    assert!(
        !text.contains("frame_81")
            && text.contains("stall-capture: backtrace: 20 more lines not shown"),
        "{text}"
    );
}

#[test_id(tw51vqh)]
#[test]
fn a_sigterm_kill_takes_the_tests_descendants_with_it() {
    let empty = testkit::TempDir::new("stall-capture-descendants");
    // The descendant blocks on the pipe this test holds open. It closes stdout and stderr, so a
    // survivor cannot hold `rest` open, and only the shell can write the pid.
    let mut child = wrapper(empty.path().as_os_str())
        .args([
            system_paths::BIN_SH,
            "-c",
            "exec 3<&0; (exec >&- 2>&-; read line <&3) & echo $!; read line",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let grandchild: u32 = line.trim().parse().expect(&line);
    let err = BufReader::new(child.stderr.take().unwrap());
    let _stdin = child.stdin.take().unwrap();
    // SAFETY: pidfd_open takes a pid and flags and returns a new descriptor or -1.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, grandchild as libc::pid_t, 0) } as i32;
    assert!(fd >= 0, "pidfd_open: {}", std::io::Error::last_os_error());
    let exited = |timeout_ms: i32| {
        let mut p = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd.
        unsafe { libc::poll(&mut p, 1, timeout_ms) == 1 }
    };
    assert!(!exited(0), "the descendant is not alive before the SIGTERM");
    term(&child);
    child.wait().unwrap();
    let text = rest(err);
    assert!(
        exited(30_000),
        "the test's background child outlived the kill: {text}"
    );
}
