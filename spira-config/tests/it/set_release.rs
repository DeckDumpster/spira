//! `spira-config set|unset --release <home>` types a write against a staged release's registry
//! while an older release is the one in force.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use testkit::ClearedEnv as _;

fn key(home: &Path, name: &str, ty: &str) {
    let dir = home.join("conf.d");
    std::fs::create_dir_all(home.join("conf.toml.d")).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(name),
        format!("TYPE={ty}\nDOC=d\nSCHEMA=REQUIRED: d\nDEFAULT<<'SPIRA_CONF_DEFAULT_EOF'\n    # NO DEFAULT\nSPIRA_CONF_DEFAULT_EOF\n"),
    )
    .unwrap();
}

struct Box_ {
    _d: testkit::TempDir,
    installed: PathBuf,
    staged: PathBuf,
    toml: PathBuf,
}

fn setup(name: &str) -> Box_ {
    let d = testkit::TempDir::new(name);
    let installed = d.path().join("installed");
    let staged = d.path().join("staged");
    key(&installed, "SPIRA_OLD_KEY", "string");
    key(&installed, "SPIRA_RETIRING_KEY", "string");
    key(&staged, "SPIRA_OLD_KEY", "string");
    key(&staged, "SPIRA_NEW_BOX_PATH", "string");
    key(&staged, "SPIRA_NEW_COUNT", "u32");
    let toml = d.path().join("spira.toml");
    std::fs::write(&toml, "[spira]\nold_key = \"x\"\nretiring_key = \"y\"\n").unwrap();
    Box_ {
        _d: d,
        installed,
        staged,
        toml,
    }
}

fn run(b: &Box_, args: &[&str]) -> Output {
    Command::new(testkit::bin_exe("spira-config"))
        .env_cleared()
        .env("SPIRA_HOME", &b.installed)
        .args(args)
        .output()
        .unwrap()
}

fn text(b: &Box_) -> String {
    std::fs::read_to_string(&b.toml).unwrap()
}

#[test_id(t55xmdp)]
#[test]
fn a_key_only_the_staged_release_declares_is_written_through_set_release() {
    let b = setup("set-release-new");
    let (staged, toml) = (b.staged.to_str().unwrap(), b.toml.to_str().unwrap());
    let refused = run(&b, &["set", "spira.new_box_path", "box/p", toml]);
    assert!(
        !refused.status.success(),
        "control: the installed registry does not declare it"
    );
    assert!(!text(&b).contains("new_box_path"));

    let ok = run(
        &b,
        &[
            "set",
            "--release",
            staged,
            "spira.new_box_path",
            "box/p",
            toml,
        ],
    );
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    assert!(
        text(&b).contains("new_box_path = \"box/p\""),
        "{}",
        text(&b)
    );
    assert!(text(&b).contains("old_key = \"x\""), "other lines survive");
    assert!(
        std::fs::read_dir(b.toml.parent().unwrap())
            .unwrap()
            .any(|e| e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("spira.toml.bak")),
        "a backup is kept"
    );

    let again = run(
        &b,
        &["set", "--release", staged, "spira.new_count", "7", toml],
    );
    assert!(
        again.status.success(),
        "{}",
        String::from_utf8_lossy(&again.stderr)
    );
    assert!(
        text(&b).contains("new_box_path = \"box/p\"") && text(&b).contains("new_count = 7"),
        "{}",
        text(&b)
    );
}

#[test_id(t38eqz4)]
#[test]
fn set_release_types_the_value_against_the_staged_registry() {
    let b = setup("set-release-type");
    let out = run(
        &b,
        &[
            "set",
            "--release",
            b.staged.to_str().unwrap(),
            "spira.new_count",
            "many",
            b.toml.to_str().unwrap(),
        ],
    );
    assert!(!out.status.success());
    assert!(!text(&b).contains("new_count"));
}

#[test_id(ty9nnvm)]
#[test]
fn set_release_refuses_a_key_the_staged_release_does_not_declare() {
    let b = setup("set-release-undeclared");
    let (staged, toml) = (b.staged.to_str().unwrap(), b.toml.to_str().unwrap());
    let before = text(&b);
    let out = run(
        &b,
        &["set", "--release", staged, "spira.nowhere", "v", toml],
    );
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("nowhere"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let retired = run(
        &b,
        &["set", "--release", staged, "spira.retiring_key", "v", toml],
    );
    assert!(
        !retired.status.success(),
        "a key the staged release drops is not writable through it"
    );
    assert_eq!(text(&b), before);
}

#[test_id(twml049)]
#[test]
fn a_key_the_staged_release_retires_is_unset_by_the_installed_registry_that_still_declares_it() {
    let b = setup("unset-retired");
    let toml = b.toml.to_str().unwrap();
    let out = run(&b, &["unset", "spira.retiring_key", toml]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !text(&b).contains("retiring_key") && text(&b).contains("old_key"),
        "{}",
        text(&b)
    );
}

#[test_id(tozws1o)]
#[test]
fn unset_release_removes_a_key_only_the_staged_release_declares() {
    let b = setup("unset-release");
    let (staged, toml) = (b.staged.to_str().unwrap(), b.toml.to_str().unwrap());
    assert!(run(
        &b,
        &[
            "set",
            "--release",
            staged,
            "spira.new_box_path",
            "box/p",
            toml
        ]
    )
    .status
    .success());
    let out = run(
        &b,
        &["unset", "--release", staged, "spira.new_box_path", toml],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!text(&b).contains("new_box_path"), "{}", text(&b));
}

#[test_id(t9zhwxr)]
#[test]
fn a_plain_set_keeps_a_staged_key_already_written_to_the_file() {
    let b = setup("plain-set-after-staged");
    let (staged, toml) = (b.staged.to_str().unwrap(), b.toml.to_str().unwrap());
    assert!(run(
        &b,
        &[
            "set",
            "--release",
            staged,
            "spira.new_box_path",
            "box/p",
            toml
        ]
    )
    .status
    .success());
    let out = run(&b, &["set", "spira.old_key", "z", toml]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text(&b).contains("old_key = \"z\"") && text(&b).contains("new_box_path = \"box/p\""),
        "{}",
        text(&b)
    );
}

#[test_id(tbotvrp)]
#[test]
fn unset_release_removes_a_key_the_staged_release_drops_since_it_is_in_the_file() {
    let b = setup("unset-release-dropped");
    let out = run(
        &b,
        &[
            "unset",
            "--release",
            b.staged.to_str().unwrap(),
            "spira.retiring_key",
            b.toml.to_str().unwrap(),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!text(&b).contains("retiring_key"));
}

const FIXTURE_DEADLINE: (u64, u64) = (1, 2);

/// A fixture crate holding `lib` as its lib and `tests` as its one `tests/` target, built, with
/// the wrapper installed and the config of `nextest_config` at `FIXTURE_DEADLINE` written.
fn fixture(tag: &str, lib: &str, tests: &str) -> (testkit::TempDir, std::path::PathBuf) {
    let tmp = testkit::TempDir::new(tag);
    let dir = tmp.path().to_path_buf();
    let manifest = "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n[features]\nintegration = []\n";
    for (path, text) in [
        ("Cargo.toml", manifest),
        ("src/lib.rs", lib),
        ("tests/starved.rs", tests),
    ] {
        std::fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
        std::fs::write(dir.join(path), text).unwrap();
    }
    testkit::stall::install_wrapper(&dir, "debug");
    let config = dir.join("nextest.toml");
    let text = spira_config::unit_tier::nextest_config(
        FIXTURE_DEADLINE,
        FIXTURE_DEADLINE,
        &Default::default(),
        "debug",
    );
    std::fs::write(&config, outwaiting_the_capture(&text)).unwrap();
    (tmp, config)
}

/// Nextest's default grace SIGKILLs a capture a stalled host has not finished. The wrapper exits
/// as soon as its capture is written, so the longer grace costs an unstalled run nothing.
fn outwaiting_the_capture(config: &str) -> String {
    let out: String = config
        .lines()
        .map(|l| match l.strip_suffix(" }") {
            Some(head) if l.starts_with("slow-timeout") => {
                format!("{head}, grace-period = \"60s\" }}\n")
            }
            _ => format!("{l}\n"),
        })
        .collect();
    assert_eq!(out.matches("grace-period").count(), 2, "{out}");
    out
}

fn nextest(dir: &Path, config: &Path, args: &[&str]) -> String {
    let cargo_home = std::env::var("CARGO_HOME")
        .unwrap_or_else(|_| format!("{}/.cargo", std::env::var("HOME").unwrap()));
    let runner = testkit::manifest_dir().join("../tools/test-sandbox/runner");
    let mut cmd = Command::new(&runner);
    let out = cmd
        .args(["--around", "cargo", "nextest", "run", "--config-file"])
        .arg(config)
        .args(["--no-fail-fast", "--features", "integration"])
        .args(args)
        .current_dir(dir)
        .env_cleared()
        .env("HOME", std::env::var("HOME").unwrap())
        .env(
            "PATH",
            format!(
                "{cargo_home}/bin:{}:/usr/local/bin:/usr/bin:/bin",
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .envs(std::env::var_os("TEST_SANDBOX_PROGRAM").map(|p| ("TEST_SANDBOX_PROGRAM", p)))
        .env("CARGO_HOME", &cargo_home)
        .env("RUSTC_WRAPPER", "")
        .envs(
            ["RUSTUP_TOOLCHAIN", "RUSTUP_HOME"]
                .iter()
                .filter_map(|k| std::env::var_os(k).map(|v| (*k, v))),
        )
        .output()
        .unwrap();
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn assert_hung_timeout_with_cpu_wait(log: &str, test: &str) {
    testkit::stall::assert_capture(log, test);
    let block = testkit::stall::timeout_block(log, test).unwrap();
    let line = block
        .lines()
        .find(|l| l.contains("stall-capture: cpu-wait: "))
        .unwrap_or_else(|| panic!("no cpu-wait line: {log}"));
    let secs: Vec<f64> = line
        .split_whitespace()
        .filter_map(|w| w.strip_suffix('s')?.parse().ok())
        .collect();
    assert!(
        matches!(secs[..], [waited, wall] if waited <= wall),
        "{line}"
    );
}

#[test_id(tlw690z)]
#[test]
fn a_hung_test_is_still_a_timeout_and_its_capture_says_how_long_it_waited_for_a_cpu() {
    let (tmp, config) = fixture("hung-lib", testkit::stall::HUNG_LIB, "");
    let log = nextest(tmp.path(), &config, &["--lib"]);
    assert_hung_timeout_with_cpu_wait(&log, "t::hangs");
}

#[test_id(tra1tkz)]
#[test]
fn a_hung_tests_target_test_is_still_a_timeout_and_its_capture_says_how_long_it_waited_for_a_cpu() {
    let (tmp, config) = fixture("hung-tests", "", testkit::stall::HUNG_LIB);
    let log = nextest(tmp.path(), &config, &["--test", "starved"]);
    assert_hung_timeout_with_cpu_wait(&log, "t::hangs");
}
