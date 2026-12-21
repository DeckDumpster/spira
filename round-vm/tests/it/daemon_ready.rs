//! What a round pass leaves behind when its test-only Docker daemon is not ready.

use crate::daemon_lock::{self, script_part as part};
use round_vm::run::keep_top_files;
use spira_test_id::test_id;
use std::fs::{self, File};
use std::path::Path as Path_;
use std::process::Command;
use testkit::TempDir;

fn functions() -> String {
    daemon_lock::functions(&[
        "test_daemon_holder",
        "test_daemon_lock",
        "test_daemon_unlock",
        "test_daemon_unready",
        "test_docker_ready",
        "daemon_holds",
        "daemon_clear",
        "daemon_tests",
        "test_daemon_record_held",
        "daemon_rc",
        "listed_names",
        "container_step",
    ])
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
    cleaned: String,
}

/// One pass whose `docker info` runs `info`. `held_at` names who holds the daemon's lock: the
/// probe finds it `"before"` it starts, or the daemon tests find it after the `"suite"`.
fn pass(path: Path, info: &str, held_at: Option<&str>) -> Pass {
    pass_running(path, info, QUOTA, held_at)
}

fn pass_running(path: Path, info: &str, run: &str, held_at: Option<&str>) -> Pass {
    pass_probing(path, info, "true", run, held_at)
}

/// As `pass`, with a daemon whose `docker import` does `import` and whose `docker run` of the
/// probe container does `run`.
fn pass_probing(path: Path, info: &str, import: &str, run: &str, held_at: Option<&str>) -> Pass {
    assert!(
        std::env::var("PATH")
            .unwrap()
            .split(':')
            .any(|d| Path_::new(d).join("busybox").exists()),
        "need busybox on PATH: the daemon probe builds its image from it"
    );
    let d = TempDir::new("daemon-ready");
    d.mkdir("sock");
    d.mkdir("round-vm");
    fs::write(d.join("round-vm/Cargo.toml"), "docker-rootless = []\n").unwrap();
    testkit::write_exe(
        d.path().join("docker"),
        &format!("#!/bin/bash\ncase \"$3\" in\ninfo) {info} ;;\nimport) {import} ;;\nrun) {run} ;;\nrm|rmi) echo \"$*\" >> \"$HOME/cleaned\" ;;\nesac\nexit 0\n"),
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
    // What certify reads is what the host kept of the VM's results.
    let kept = d.join("kept");
    keep_top_files(&d.join("round-work/.runtime/spira/batch-results"), &kept);
    let record = kept.join(round_codes::TEST_DAEMON_UNREADY_FILE);
    Pass {
        rc: out.status.code(),
        said,
        record: fs::read_to_string(record).ok(),
        cleaned: fs::read_to_string(d.join("cleaned")).unwrap_or_default(),
    }
}

const ROOTLESS: &str = "echo '[name=rootless]'";
const QUOTA: &str = "echo '50000 100000'";

#[test_id(tf6a64p)]
#[test]
fn a_pass_whose_rootless_test_daemon_cannot_apply_a_cpu_quota_ends_unjudged_naming_the_cpu_controller(
) {
    let no_quota = "echo 'cat: /sys/fs/cgroup/cpu.max: No such file or directory' >&2; exit 1";
    for path in [Path::IntegrationOnly, Path::Full] {
        let p = pass_running(path, ROOTLESS, no_quota, None);
        let at = format!("{path:?}: {}", p.said);
        assert_eq!(p.rc, Some(3), "{at}");
        assert!(
            !p.said
                .lines()
                .any(|l| l.contains("--features round-vm/docker-rootless")),
            "{at}"
        );
        let record = p.record.unwrap_or_else(|| panic!("no record: {at}"));
        for want in ["docker.sock", "cpu", "cpu.max", "Delegate="] {
            assert!(record.contains(want), "{record:?} lacks {want}: {at}");
        }
        assert!(p.said.contains("round-vm: FAULT:"), "{at}");
        assert!(
            p.cleaned.contains("rm -f") && p.cleaned.contains("rmi -f"),
            "{at}"
        );
    }
}

#[test_id(t7916zd)]
#[test]
fn a_pass_whose_probe_image_the_daemon_refuses_ends_unjudged_with_no_quota_claim() {
    let refuse = "echo 'Error response from daemon: import refused' >&2; exit 1";
    for path in [Path::IntegrationOnly, Path::Full] {
        let p = pass_probing(path, ROOTLESS, refuse, QUOTA, None);
        assert_eq!(p.rc, Some(3), "{path:?}: {}", p.said);
        let record = p.record.unwrap();
        assert!(
            record.contains("docker.sock") && record.contains("cannot probe"),
            "{record}"
        );
        assert!(
            !p.said.contains("--features round-vm/docker-rootless"),
            "{}",
            p.said
        );
    }
}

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
