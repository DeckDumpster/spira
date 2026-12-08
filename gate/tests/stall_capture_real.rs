//! The gate's composed unit command, run by real nextest against a tiny crate whose one test is
//! blocked: the test its slow timeout kills carries what it was blocked on.

#[macro_use]
extern crate spira_test_id;
use std::process::Command;

#[test_id(t966f7m)]
#[test]
fn a_test_killed_at_the_gates_slow_timeout_carries_what_it_was_blocked_on() {
    let cargo_home = std::env::var("CARGO_HOME")
        .unwrap_or_else(|_| format!("{}/.cargo", std::env::var("HOME").unwrap()));
    assert!(
        std::path::Path::new(&cargo_home)
            .join("bin/cargo-nextest")
            .exists(),
        "cargo-nextest is required and absent from {cargo_home}/bin"
    );
    let tmp = testkit::TempDir::new("gate-stall-capture");
    let dir = tmp.path();
    let manifest = "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[features]\nintegration = []\n";
    for (path, text) in [
        ("Cargo.toml", manifest),
        (
            "rust-toolchain.toml",
            include_str!("../../rust-toolchain.toml"),
        ),
        ("src/lib.rs", testkit::stall::HUNG_LIB),
    ] {
        std::fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
        std::fs::write(dir.join(path), text).unwrap();
    }
    testkit::stall::install_wrapper(dir, "debug");
    std::fs::create_dir_all(dir.join("target")).unwrap();
    std::fs::write(
        dir.join(gate::compose::NEXTEST_CONFIG),
        spira_config::unit_tier::nextest_config(
            testkit::stall::SLOW_TIMEOUT,
            (60, 2),
            &Default::default(),
            "debug",
        ),
    )
    .unwrap();

    let targets = gate::compose::Targets {
        lib: true,
        bin: false,
        test: false,
    };
    let [build, test] =
        gate::compose::unit_commands(&["tiny".to_string()], targets, 2, &Default::default());
    let runner = testkit::manifest_dir().join("../tools/test-sandbox/runner");
    let script = format!(
        "{} && {} && echo built >&2; {}",
        testkit::stall::outwait_a_slow_capture(gate::compose::NEXTEST_CONFIG),
        build.1,
        test.1
            .replace("tools/test-sandbox/runner", runner.to_str().unwrap())
    );
    let out = Command::new("bash")
        .args(["-c", &script])
        .current_dir(dir)
        .env_clear()
        .env("HOME", std::env::var("HOME").unwrap())
        .env(
            "PATH",
            format!("{cargo_home}/bin:/usr/local/bin:/usr/bin:/bin"),
        )
        .env("CARGO_HOME", &cargo_home)
        .env("RUSTC_WRAPPER", "")
        .envs(
            ["RUSTUP_TOOLCHAIN", "RUSTUP_HOME"]
                .iter()
                .filter_map(|k| std::env::var_os(k).map(|v| (*k, v))),
        )
        .output()
        .unwrap();
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        out.status.code(),
        Some(100),
        "a timed-out test is a red run: {log}"
    );
    testkit::stall::assert_capture(&log, "t::hangs");
}
