#[macro_use]
extern crate spira_test_id;
use std::process::Command;

fn function(name: &str) -> String {
    let s = round_vm::run::REMOTE_SCRIPT;
    let f = s.find(&format!("{name}() {{")).unwrap();
    s[f..f + s[f..].find("\n}\n").unwrap() + 3].to_string()
}

// These build a tiny crate with real cargo: only real nextest shows which deadline each target gets.
fn tiny_crate(name: &str, files: &[(&str, &str)]) -> (testkit::TempDir, std::path::PathBuf) {
    let tmp = testkit::TempDir::new(name);
    let dir = tmp.path().to_path_buf();
    let manifest = "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[features]\nintegration = []\n[profile.unittest]\ninherits = \"dev\"\n";
    let fixed = [
        ("Cargo.toml", manifest),
        (
            "rust-toolchain.toml",
            include_str!("../../rust-toolchain.toml"),
        ),
    ];
    for (path, text) in fixed.iter().chain(files) {
        std::fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
        std::fs::write(dir.join(path), text).unwrap();
    }
    testkit::stall::install_wrapper(&dir, "unittest");
    (tmp, dir)
}

/// `body` in a cleared environment in `dir`, after the round script's `unit_env` and config writer.
fn round_bash(dir: &std::path::Path, body: &str) -> std::process::Output {
    let cargo_home = std::env::var("CARGO_HOME")
        .unwrap_or_else(|_| format!("{}/.cargo", std::env::var("HOME").unwrap()));
    if !std::path::Path::new(&cargo_home)
        .join("bin/cargo-nextest")
        .exists()
    {
        panic!("cargo-nextest is required (round-vm/ami-setup.sh installs it) and absent from {cargo_home}/bin");
    }
    let script = format!(
        "export CARGO_HOME={cargo_home:?} RUSTC_WRAPPER= SCCACHE_WEBDAV_ENDPOINT= SCCACHE_WEBDAV_KEY_PREFIX=\n{}\n{}\ntest_env() {{ : > entered-test-env; unit_env \"$@\"; }}\n{body}",
        function("unit_env"),
        function("write_unit_nextest_config"),
    );
    let mut cmd = Command::new("bash");
    cmd.arg("-c")
        .arg(&script)
        .current_dir(dir)
        .env_clear()
        .env("HOME", std::env::var("HOME").unwrap())
        .env(
            "PATH",
            format!("{cargo_home}/bin:/usr/local/bin:/usr/bin:/bin"),
        );
    for k in ["RUSTUP_TOOLCHAIN", "RUSTUP_HOME"] {
        if let Some(v) = std::env::var_os(k) {
            cmd.env(k, v);
        }
    }
    cmd.output().unwrap()
}

#[test_id(t9m8913)]
#[test]
fn a_hung_unit_test_is_terminated_at_its_deadline_and_named_while_the_other_tests_still_run() {
    let (_tmp, dir) = tiny_crate(
        "unit-deadline-real",
        &[("src/lib.rs", "#[cfg(test)]\nmod t {\n#[test] fn hangs() { std::thread::sleep(std::time::Duration::from_secs(300)); }\n#[test] fn quick() {}\n#[test] fn quick_too() {}\n}\n")],
    );
    let body = format!(
        "{}\n{}\n{}\nwrite_unit_nextest_config 1 2 60 2 \"$PWD/round-nextest.toml\"\nunit_cargo || exit 90\nunit_nextest > run.log 2>&1\nrc=$?\necho rc=$rc >&2\nunit_stream 3 progress < run.log\ncat run.log >&2\n",
        function("unit_cargo"),
        function("unit_nextest").replace("$HOME/round-nextest.toml", "$PWD/round-nextest.toml"),
        function("unit_stream"),
    );
    let out = round_bash(&dir, &body);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(
        dir.join("entered-test-env").exists(),
        "the round's unit run goes through test_env: {err}"
    );
    assert!(
        err.contains("rc=100\n"),
        "a terminated test is a red run: {err}"
    );
    assert!(
        err.contains("round-vm: UNIT-TEST t::hangs TIMEOUT"),
        "{err}"
    );
    assert!(
        err.contains("PASS") && err.matches("quick").count() >= 2,
        "the other tests ran to a result: {err}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("progress"))
            .unwrap()
            .trim_end()
            .rsplit_once(' ')
            .map(|x| x.1),
        Some("t::hangs"),
        "named in the progress record"
    );
}

#[test_id(t2hscjd)]
#[test]
fn a_tests_target_outlives_the_unit_deadline_under_the_rounds_nextest_config() {
    let (_tmp, dir) = tiny_crate(
        "integration-deadline-real",
        &[("src/lib.rs", ""), ("tests/long.rs", "#[test] fn outlives_the_unit_deadline() { std::thread::sleep(std::time::Duration::from_secs(3)); }\n")],
    );
    let body = format!(
        "write_unit_nextest_config 1 2 60 2 \"$PWD/round-nextest.toml\"\nunit_env {}\n",
        spira_config::unit_tier::integration_words(
            "\"$PWD/round-nextest.toml\"",
            Some("unittest"),
            "--workspace"
        ),
    );
    let out = round_bash(&dir, &body);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(
        err.contains("1 passed"),
        "the tests/ target ran to a pass: {err}"
    );
}

fn repo_root() -> std::path::PathBuf {
    testkit::manifest_dir().parent().unwrap().to_path_buf()
}

/// The round's own `unit_nextest` on a crate whose one test is blocked reading a pipe, under the
/// real sandbox runner and [`testkit::stall::SLOW_TIMEOUT`]; the run log is the output's stderr.
fn hung_run_under_the_sandbox(
    name: &str,
    without_backtrace_program: bool,
) -> (testkit::TempDir, std::process::Output) {
    let (tmp, dir) = tiny_crate(name, &[("src/lib.rs", testkit::stall::HUNG_LIB)]);
    if without_backtrace_program {
        testkit::stall::hide_backtrace_program(&dir, "unittest");
    }
    let runner = repo_root().join("tools/test-sandbox/runner");
    let (secs, periods) = testkit::stall::SLOW_TIMEOUT;
    let outwait = testkit::stall::outwait_a_slow_capture("\"$PWD/round-nextest.toml\"");
    let body = format!(
        "{}\n{}\n{}\nwrite_unit_nextest_config {secs} {periods} 60 2 \"$PWD/round-nextest.toml\"\n{outwait} || exit 91\nunit_cargo || exit 90\nunit_nextest > run.log 2>&1\nrc=$?\ncat run.log >&2\nexit $rc\n",
        function("unit_cargo"),
        function("test_env").replace("tools/test-sandbox/runner", runner.to_str().unwrap()),
        function("unit_nextest").replace("$HOME/round-nextest.toml", "$PWD/round-nextest.toml"),
    );
    let out = round_bash(&dir, &body);
    (tmp, out)
}

#[test_id(temct4o)]
#[test]
fn a_test_killed_at_the_rounds_slow_timeout_carries_what_it_was_blocked_on() {
    let (_tmp, out) = hung_run_under_the_sandbox("stall-capture-round", false);
    let log = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(100),
        "a timed-out test is a red run: {log}"
    );
    testkit::stall::assert_capture(&log, "t::hangs");
}

#[test_id(tmnorol)]
#[test]
fn a_capture_that_cannot_run_its_backtrace_program_changes_no_verdict() {
    let (_tmp, out) = hung_run_under_the_sandbox("stall-capture-missing", true);
    let log = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(100),
        "the exit code is the one a timed-out test always gave: {log}"
    );
    let block = testkit::stall::timeout_block(&log, "t::hangs")
        .unwrap_or_else(|| panic!("no TIMEOUT line: {log}"));
    assert_eq!(
        block
            .matches("stall-capture: backtrace: unavailable: eu-stack is not on PATH")
            .count(),
        1,
        "{log}"
    );
}
