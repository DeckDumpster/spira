//! The round script's `daemon_tests` against the lock on the test daemon's socket directory.

use round_vm::run::REMOTE_SCRIPT;
use spira_test_id::test_id;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use testkit::TempDir;

fn script_fn(name: &str) -> String {
    let Some(a) = REMOTE_SCRIPT.find(&format!("{name}() {{")) else {
        return String::new();
    };
    let end = a + REMOTE_SCRIPT[a..].find("\n}\n").unwrap() + 3;
    REMOTE_SCRIPT[a..end].to_string()
}

fn functions(names: &[&str]) -> String {
    names.iter().copied().map(script_fn).collect()
}

const LOCK: [&str; 3] = [
    "test_daemon_holder",
    "test_daemon_lock",
    "test_daemon_unlock",
];

/// A daemon's socket directory and a `docker` client that logs where each call starts and ends.
struct Daemon {
    dir: TempDir,
}

impl Daemon {
    fn new() -> Daemon {
        let dir = TempDir::new("daemon-lock");
        dir.mkdir("sock");
        testkit::write_exe(
            dir.path().join("docker"),
            "#!/bin/bash\nshift 2\necho \"start $INV $1\" >> \"$HOME/calls\"\n\
             if [ \"$INV $1\" = 'first run-tests' ]; then echo in > \"$HOME/in\"; read -r _ < \"$HOME/go\"; fi\n\
             echo \"end $INV $1\" >> \"$HOME/calls\"\n",
        );
        Daemon { dir }
    }

    fn socket_dir(&self) -> PathBuf {
        self.dir.join("sock")
    }

    /// `body` with the round's daemon variables set, as `test_docker_ready` leaves them.
    fn round(&self, invocation: &str, body: &str) -> Command {
        let script = format!(
            "set -uo pipefail\nexport HOME={home}\ndaemon_host=unix://{sock}/spira-test-docker.sock daemon_bin=$HOME daemon_scope=--workspace\n{body}",
            home = self.dir.path().display(),
            sock = self.socket_dir().display(),
        );
        let mut c = Command::new("bash");
        c.args(["-c", &script])
            .current_dir(self.dir.path())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("INV", invocation)
            .stderr(Stdio::piped());
        c
    }

    fn daemon_tests(&self, invocation: &str, edit: impl Fn(String) -> String) -> Command {
        let fns = edit(functions(&LOCK) + &script_fn("daemon_tests"));
        self.round(
            invocation,
            &format!(
                "test_env() {{ \"$daemon_bin/docker\" -H x run-tests; }}\n{fns}\ndaemon_tests"
            ),
        )
    }
}

fn fifo(path: PathBuf) -> PathBuf {
    let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: a NUL-terminated path, read only during the call.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    path
}

#[test_id(t82ttxd)]
#[test]
fn a_second_rounds_daemon_tests_make_no_call_until_the_first_has_pruned() {
    let daemon = Daemon::new();
    let inside = fifo(daemon.dir.join("in"));
    let go = fifo(daemon.dir.join("go"));

    let mut first = daemon.daemon_tests("first", |f| f).spawn().unwrap();
    std::fs::read_to_string(inside).unwrap();
    let mut second = daemon.daemon_tests("second", |f| f).spawn().unwrap();
    let mut said = BufReader::new(second.stderr.take().unwrap());
    let mut line = String::new();
    while !line.contains("waiting for") && said.read_line(&mut line).unwrap() > 0 {}
    std::fs::write(go, "go\n").unwrap();
    let mut rest = String::new();
    said.read_to_string(&mut rest).unwrap();

    assert!(first.wait().unwrap().success());
    assert!(second.wait().unwrap().success(), "{line}{rest}");
    let calls = std::fs::read_to_string(daemon.dir.join("calls")).unwrap();
    let order: Vec<&str> = calls.lines().collect();
    assert_eq!(
        order,
        [
            "start first run-tests",
            "end first run-tests",
            "start first system",
            "end first system",
            "start second run-tests",
            "end second run-tests",
            "start second system",
            "end second system",
        ],
        "{line}{rest}"
    );
    assert!(
        line.contains("a round's daemon tests"),
        "names the holder: {line}"
    );
}

#[test_id(tuxcki4)]
#[test]
fn a_waiter_past_its_deadline_fails_naming_the_socket_directory_and_the_holder() {
    let daemon = Daemon::new();
    let held = File::open(daemon.socket_dir()).unwrap();
    held.lock().unwrap();
    let mut record = File::create(daemon.socket_dir().join(".lock-holder")).unwrap();
    writeln!(record, "the-other-client").unwrap();

    let out = daemon
        .daemon_tests("second", |f| f.replace("\" 1200 ||", "\" 1 ||"))
        .output()
        .unwrap();

    let said = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{said}");
    let gave_up = said
        .lines()
        .find(|l| l.contains("gave up on"))
        .unwrap_or_else(|| panic!("no line saying it gave up: {said}"));
    let dir = daemon.socket_dir().display().to_string();
    assert!(
        gave_up.contains(&dir)
            && gave_up.contains("the-other-client")
            && gave_up.contains("s, held"),
        "{gave_up}"
    );
    assert!(
        !daemon.dir.join("calls").exists(),
        "the daemon was called without the lock"
    );
}

#[test_id(tqu6rpw)]
#[test]
fn the_tests_daemon_tests_starts_are_covered_by_its_lock() {
    let daemon = Daemon::new();
    let tree = daemon.dir.mkdir("tree");
    std::fs::create_dir_all(tree.join("tools/test-sandbox")).unwrap();
    testkit::write_exe(
        tree.join("tools/test-sandbox/runner"),
        "#!/bin/bash\nshift\nexec \"$@\"\n",
    );
    std::fs::create_dir_all(daemon.dir.join("cargo/bin")).unwrap();
    std::fs::write(daemon.dir.join("fns"), functions(&LOCK)).unwrap();
    testkit::write_exe(
        daemon.dir.join("cargo/bin/cargo"),
        "#!/bin/bash\nset -e\n. \"$HOME/fns\"\ntest_daemon_lock \"$SPIRA_TEST_DOCKER_HOST\" nested 1\necho ran >> \"$HOME/nested\"\n",
    );
    let fns = functions(&LOCK) + &script_fn("test_env") + &script_fn("daemon_tests");

    let out = daemon
        .round(
            "first",
            &format!("export CARGO_HOME=$HOME/cargo\ncd $HOME/tree\n{fns}\ndaemon_tests"),
        )
        .output()
        .unwrap();

    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}");
    assert!(!said.contains("waiting for"), "{said}");
    assert_eq!(
        std::fs::read_to_string(daemon.dir.join("nested")).unwrap(),
        "ran\n",
        "{said}"
    );
}
