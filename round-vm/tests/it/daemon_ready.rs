//! What a round pass leaves behind when its test-only Docker daemon is not ready.

use round_vm::run::REMOTE_SCRIPT;
use spira_test_id::test_id;
use std::fs::{self, File};
use std::process::Command;
use testkit::TempDir;

/// The piece of the round script from `from` through `to`.
fn part(from: &str, to: &str) -> &'static str {
    let a = REMOTE_SCRIPT.find(from).unwrap();
    let b = a + REMOTE_SCRIPT[a..].find(to).unwrap() + to.len();
    &REMOTE_SCRIPT[a..b]
}

fn functions() -> String {
    [
        "test_daemon_holder",
        "test_daemon_lock",
        "test_daemon_unlock",
        "test_daemon_unready",
        "test_docker_ready",
        "daemon_tests",
        "test_daemon_record_held",
        "daemon_rc",
    ]
    .map(
        |name| match REMOTE_SCRIPT.contains(&format!("\n{name}() {{")) {
            true => part(&format!("\n{name}() {{"), "\n}\n"),
            false => "",
        },
    )
    .concat()
    .replace(" 1200 ||", " 0.1 ||")
}

#[derive(Clone, Copy, Debug)]
enum Path {
    IntegrationOnly,
    Full,
}

fn path_script(path: Path) -> String {
    match path {
        Path::IntegrationOnly => format!(
            "only=integration-tests\n{}",
            part("if [ -n \"$only\" ]; then", "\n    exit \"$rc\"\nfi\n")
        ),
        Path::Full => {
            let wait = "wait \"$integ_pid\"; integ_rc=$?";
            format!(
                "{}{}integ_cargo; integ_rc=$? rc=0\n{}\nexit \"$integ_rc\"",
                part("\ntest_docker_ready ||", "\ninteg_cargo() {"),
                part("\n    local rc=0\n    test_env ", "\n}\n"),
                part(wait, "\n    exit 3\nfi\n").replace(wait, ""),
            )
        }
    }
}

struct Pass {
    rc: Option<i32>,
    said: String,
    record: Option<String>,
}

/// One pass whose `docker info` runs `info`. `held_at` names who holds the daemon's lock: the
/// probe finds it `"before"` it starts, or the daemon tests find it after the `"suite"`.
fn pass(path: Path, info: &str, held_at: Option<&str>) -> Pass {
    let d = TempDir::new("daemon-ready");
    d.mkdir("sock");
    d.mkdir("round-vm");
    fs::write(d.join("round-vm/Cargo.toml"), "docker-rootless = []\n").unwrap();
    testkit::write_exe(
        d.path().join("docker"),
        &format!("#!/bin/bash\n[ \"$3\" = info ] || exit 0\n{info}\n"),
    );
    let held = File::open(d.join("sock")).unwrap();
    if held_at == Some("before") {
        held.lock().unwrap();
    }
    let hold_in_suite = match held_at {
        Some("suite") => "exec 8<\"$HOME/sock\"; flock 8",
        _ => ":",
    };
    let script = format!(
        "set -uo pipefail\nphase() {{ :; }}\nphase_failed() {{ :; }}\nkill() {{ :; }}\n\
         write_round_nextest_config() {{ :; }}\nwrite_integration_timings() {{ :; }}\n\
         test_env() {{ echo \"ran $* for=${{SPIRA_TEST_DOCKER_HOST:-}}\"; [ -n \"${{SPIRA_TEST_DOCKER_HOST:-}}\" ] || {{ {hold_in_suite}; }}; }}\n\
         sampler_pid=0\n{}\n{}\n",
        functions(),
        path_script(path),
    );
    let out = Command::new("bash")
        .args(["-c", &script])
        .current_dir(d.path())
        .env_clear()
        .env("HOME", d.path())
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env(
            "ROUND_TEST_DOCKER_HOST",
            format!("unix://{}/sock/docker.sock", d.path().display()),
        )
        .env("ROUND_TEST_DOCKER_BIN", d.path())
        .output()
        .unwrap();
    let mut said = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
    said += &fs::read_to_string(d.join("round-integration-tests.log")).unwrap_or_default();
    let record = d
        .join("round-work/.runtime/spira/batch-results")
        .join(round_codes::TEST_DAEMON_UNREADY_FILE);
    Pass {
        rc: out.status.code(),
        said,
        record: fs::read_to_string(record).ok(),
    }
}

const ROOTLESS: &str = "echo '[name=rootless]'";

#[test_id(t8oo1db)]
#[test]
fn a_pass_refused_by_its_test_daemon_records_the_probes_line() {
    let cases: [(&str, Option<&str>, &[&str]); 5] = [
        (
            "echo 'Cannot connect to the Docker daemon' >&2; exit 1",
            None,
            &["docker.sock", "Cannot connect to the Docker daemon"],
        ),
        ("exit 1", None, &["docker.sock", "no answer"]),
        (
            "echo '[name=seccomp]'",
            None,
            &["docker.sock", "[name=seccomp]"],
        ),
        (ROOTLESS, Some("before"), &["gave up on", "docker.sock"]),
        (ROOTLESS, Some("suite"), &["gave up on", "docker.sock"]),
    ];
    for path in [Path::IntegrationOnly, Path::Full] {
        for (info, held_at, line) in cases {
            let p = pass(path, info, held_at);
            let at = format!("{path:?} {info} {held_at:?}: {}", p.said);
            assert_eq!(p.rc, Some(3), "{at}");
            let record = p.record.unwrap_or_else(|| panic!("no record: {at}"));
            for want in line {
                assert!(record.contains(want), "{record:?} lacks {want}: {at}");
            }
        }
    }
}

#[test_id(tqof6em)]
#[test]
fn a_pass_whose_test_daemon_answers_rootless_runs_the_daemon_tests_and_records_nothing() {
    for path in [Path::IntegrationOnly, Path::Full] {
        let p = pass(path, ROOTLESS, None);
        assert_eq!(p.rc, Some(0), "{path:?}: {}", p.said);
        assert!(
            p.said
                .lines()
                .any(|l| l.starts_with("ran ") && l.contains("--features round-vm/docker-rootless")),
            "{path:?}: {}",
            p.said
        );
        assert_eq!(p.record, None, "{path:?}: {}", p.said);
    }
}
