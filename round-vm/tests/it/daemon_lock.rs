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

pub(crate) fn functions(names: &[&str]) -> String {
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

#[test_id(taf4pff)]
#[test]
fn a_rounds_daemon_probe_waits_for_the_holder_before_it_calls_the_daemon() {
    let daemon = Daemon::new();
    std::fs::create_dir_all(daemon.dir.join("round-vm")).unwrap();
    std::fs::write(
        daemon.dir.join("round-vm/Cargo.toml"),
        "docker-rootless = []\n",
    )
    .unwrap();
    testkit::write_exe(
        daemon.dir.path().join("docker"),
        "#!/bin/bash\necho called >> \"$HOME/calls\"\n[ \"$3\" = run ] && echo '50000 100000' || echo '[name=rootless]'\n",
    );
    let held = File::open(daemon.socket_dir()).unwrap();
    held.lock().unwrap();
    let fns =
        functions(&LOCK) + &script_fn("test_daemon_unready") + &script_fn("test_docker_ready");
    let endpoint = format!(
        "unix://{}/spira-test-docker.sock",
        daemon.socket_dir().display()
    );

    let mut probe = daemon
        .round("first", &format!("{fns}\ntest_docker_ready"))
        .env("ROUND_TEST_DOCKER_HOST", endpoint)
        .env("ROUND_TEST_DOCKER_BIN", daemon.dir.path())
        .spawn()
        .unwrap();
    let mut said = BufReader::new(probe.stderr.take().unwrap());
    let mut line = String::new();
    said.read_line(&mut line).unwrap();
    let early = daemon.dir.join("calls").exists();
    held.unlock().unwrap();
    said.read_to_string(&mut line).unwrap();

    assert!(probe.wait().unwrap().success(), "{line}");
    assert!(line.contains("waiting for") && !early, "{line}");
    assert!(daemon.dir.join("calls").exists(), "{line}");
}

/// The bound over the integration job, on a clock that jumps 1000s at every sleep.
#[test_id(t1kpjca)]
#[test]
fn the_wait_for_the_daemon_is_not_counted_against_the_integration_phase_bound() {
    let daemon = Daemon::new();
    let release = fifo(daemon.dir.join("release"));
    fifo(daemon.dir.join("said"));
    let held = File::open(daemon.socket_dir()).unwrap();
    held.lock().unwrap();
    let fns = functions(&LOCK) + &script_fn("daemon_tests") + &script_fn("test_phase_bound");
    let mut round = daemon
        .round(
            "second",
            &format!(
                r#"test_env() {{ :; }}
last_binary() {{ :; }}
log_line() {{ echo "$2" >> "$1"; }}
now=0 sleeps=0
date() {{ echo "$now"; }}
sleep() {{
    sleeps=$(( sleeps + 1 )); now=$(( now + 1000 ))
    [ "$sleeps" -lt 2 ] || {{ echo release >&2; read -r _ < "$HOME/release"; wait "$job"; }}
}}
test_daemon_waiting=$HOME/waiting
{fns}
daemon_tests 2> "$HOME/said" &
job=$!
exec 3< "$HOME/said"
read -r line <&3
test_phase_bound "$job" 10 "$HOME/log" "$HOME/hung" INTEGRATION-TESTS integration-post
wait "$job""#
            ),
        )
        .spawn()
        .unwrap();
    let mut said = BufReader::new(round.stderr.take().unwrap());
    let mut line = String::new();
    while !line.contains("release") && said.read_line(&mut line).unwrap() > 0 {}
    held.unlock().unwrap();
    if line.contains("release") {
        std::fs::write(release, "go\n").unwrap();
    }
    said.read_to_string(&mut line).unwrap();

    assert!(round.wait().unwrap().success(), "{line}");
    assert!(
        line.contains("release"),
        "the bound ran out during the wait: {line}"
    );
    let hung = std::fs::read_to_string(daemon.dir.join("hung")).unwrap_or_default();
    assert_eq!(hung, "", "a job waiting on the daemon was killed: {line}");
}

/// The piece of the round script from `from` through `to`.
pub(crate) fn script_part(from: &str, to: &str) -> &'static str {
    let a = REMOTE_SCRIPT.find(from).unwrap();
    let b = a + REMOTE_SCRIPT[a..].find(to).unwrap() + to.len();
    &REMOTE_SCRIPT[a..b]
}

fn bash(script: &str) -> (Option<i32>, String) {
    let dir = TempDir::new("daemon-rc");
    let out = Command::new("bash")
        .args(["-c", &format!("set -uo pipefail\n{script}")])
        .env_clear()
        .env("HOME", dir.path())
        .env("PATH", std::env::var_os("PATH").unwrap())
        .output()
        .unwrap();
    let said = [out.stdout, out.stderr].concat();
    (
        out.status.code(),
        String::from_utf8_lossy(&said).into_owned(),
    )
}

#[test_id(t0v730o)]
#[test]
fn a_daemon_never_got_is_no_verdict_and_replaces_no_red() {
    let rule = script_fn("daemon_rc");
    let integ_cargo = script_part("\ninteg_cargo() {", "\n}\n");
    for (tests, daemons, expected) in [(0, 75, 75), (100, 75, 100), (0, 100, 100), (100, 0, 100)] {
        let (rc, said) = bash(&format!(
            "{rule}\ntest_env() {{ return {tests}; }}\ndaemon_tests() {{ return {daemons}; }}\n{integ_cargo}\ninteg_cargo"
        ));
        assert_eq!(rc, Some(expected), "{tests} {daemons}: {said}");
    }
    let wait = "wait \"$integ_pid\"; integ_rc=$?";
    let after = script_part(wait, "\nphase post\n").replace(wait, "");
    for (suites, expected) in [(0, "exit=3"), (1, "exit=0 rc=1")] {
        let (rc, said) = bash(&format!(
            "integ_rc=75 rc={suites} integ_t0=0 integ_total=0 sampler_pid=0\ninteg_end=none integ_load=none integ_hung=none integ_stream_pid= rdir=none\nphase() {{ :; }}\nphase_failed() {{ :; }}\nkill() {{ :; }}\nwrite_integration_timings() {{ :; }}\ntest_daemon_record_held() {{ :; }}\nunit_registry_skips() {{ :; }}\ntest_phase_red() {{ echo judged-red; }}\ntrap 'echo exit=$? rc=$rc' EXIT\n{after}\ntrap - EXIT\necho exit=0 rc=$rc"
        ));
        assert!(
            said.contains(expected) && !said.contains("judged-red"),
            "{suites}: {rc:?} {said}"
        );
    }
}
