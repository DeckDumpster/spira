//! `spira-config set|unset --release <home>` types a write against a staged release's registry
//! while an older release is the one in force.

#[macro_use]
extern crate spira_test_id;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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
        .env_clear()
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
fn unset_release_leaves_a_key_the_staged_release_drops_for_the_installed_registry() {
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
    assert!(!out.status.success(), "the staged registry does not declare it; the installed one does, so unset without --release");
    assert!(text(&b).contains("retiring_key"));
}

const FIXTURE_DEADLINE: (u64, u64) = (1, 2);

const STARVED_TEST: &str = "use std::time::Duration;\nfn own_cpu() -> Duration {\n    let s = std::fs::read_to_string(\"/proc/thread-self/schedstat\").unwrap();\n    Duration::from_nanos(s.split_whitespace().next().unwrap().parse().unwrap())\n}\n#[test]\nfn needs_a_second_of_its_own_cpu() {\n    let start = own_cpu();\n    while own_cpu() - start < Duration::from_millis(1000) { std::hint::spin_loop(); }\n}\n";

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
    std::fs::write(
        &config,
        spira_config::unit_tier::nextest_config(
            FIXTURE_DEADLINE,
            FIXTURE_DEADLINE,
            &Default::default(),
            "debug",
        ),
    )
    .unwrap();
    (tmp, config)
}

/// Restricts `cmd` and everything it starts to CPU `cpu`.
fn pin(cmd: &mut Command, cpu: &str) {
    use std::os::unix::process::CommandExt;
    let cpu: usize = cpu.parse().unwrap();
    // SAFETY: only sched_setaffinity on the forked child, which is async-signal-safe.
    unsafe {
        cmd.pre_exec(move || {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            libc::CPU_SET(cpu, &mut set);
            match libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set) {
                0 => Ok(()),
                _ => Err(std::io::Error::last_os_error()),
            }
        });
    }
}

fn nextest(dir: &Path, config: &Path, args: &[&str], cpus: Option<&str>) -> String {
    let cargo_home = std::env::var("CARGO_HOME")
        .unwrap_or_else(|_| format!("{}/.cargo", std::env::var("HOME").unwrap()));
    let runner = testkit::manifest_dir().join("../tools/test-sandbox/runner");
    let mut cmd = Command::new(&runner);
    if let Some(c) = cpus {
        pin(&mut cmd, c);
    }
    let out = cmd
        .args(["--around", "cargo", "nextest", "run", "--config-file"])
        .arg(config)
        .args(["--no-fail-fast", "--features", "integration"])
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("HOME", std::env::var("HOME").unwrap())
        .env(
            "PATH",
            format!(
                "{cargo_home}/bin:{}:/usr/local/bin:/usr/bin:/bin",
                std::env::var("PATH").unwrap_or_default()
            ),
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
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The wall seconds nextest printed on `test`'s status line.
fn status_secs(log: &str, status: &str, test: &str) -> f64 {
    let line = log
        .lines()
        .find(|l| l.trim_start().starts_with(status) && l.contains(test))
        .unwrap_or_else(|| panic!("no {status} line for {test}: {log}"));
    line.split('[')
        .nth(1)
        .and_then(|r| r.split('s').next())
        .and_then(|n| n.trim().parse().ok())
        .unwrap_or_else(|| panic!("no seconds on {line}"))
}

/// The CPU that spent the larger part of a short sample idle.
fn idlest_cpu() -> String {
    let idle = || -> Vec<(String, u64, u64)> {
        std::fs::read_to_string(format!("{}/stat", system_paths::PROC))
            .unwrap()
            .lines()
            .filter(|l| l.starts_with("cpu") && !l.starts_with("cpu "))
            .map(|l| {
                let mut w = l.split_whitespace();
                let name = w.next().unwrap().trim_start_matches("cpu").to_string();
                let t: Vec<u64> = w.filter_map(|n| n.parse().ok()).collect();
                (name, t[3], t.iter().sum())
            })
            .collect()
    };
    let before = idle();
    let after = loop {
        let now = idle();
        if now[0].2 - before[0].2 >= 30 {
            break now;
        }
        // clock-safe: caps a wait for the kernel's tick counter to advance
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    before
        .iter()
        .zip(&after)
        .max_by_key(|(b, a)| (a.1 - b.1) * 1000 / (a.2 - b.2).max(1))
        .map(|(b, _)| b.0.clone())
        .unwrap()
}

/// Runs `args` of the fixture on one CPU shared with one busy loop.
fn starved(dir: &Path, config: &Path, args: &[&str]) -> String {
    nextest(dir, config, &["--no-run"], None);
    let cpu = idlest_cpu();
    let mut busy: Vec<_> = (0..1)
        .map(|_| {
            let mut busy = Command::new("sh");
            busy.args(["-c", "while :; do :; done"]);
            pin(&mut busy, &cpu);
            busy.spawn().unwrap()
        })
        .collect();
    let log = nextest(dir, config, args, Some(&cpu));
    busy.iter_mut().for_each(|b| {
        let _ = b.kill();
        let _ = b.wait();
    });
    log
}

#[test_id(tc1pmmy)]
#[test]
fn a_lib_test_that_waited_for_a_cpu_past_its_deadline_is_judged_on_its_own_time() {
    let (tmp, config) = fixture("starved-lib", STARVED_TEST, "");
    let log = starved(tmp.path(), &config, &["--lib"]);
    assert!(
        log.contains("1 test run: 1 passed"),
        "the starved test passes: {log}"
    );
    let wall = status_secs(&log, "PASS", "needs_a_second_of_its_own_cpu");
    assert!(
        wall > (FIXTURE_DEADLINE.0 * FIXTURE_DEADLINE.1) as f64,
        "the fixture was starved past its deadline ({wall}s): {log}"
    );
}

#[test_id(ti1wxnw)]
#[test]
fn a_tests_target_test_that_waited_for_a_cpu_past_its_deadline_is_judged_on_its_own_time() {
    let (tmp, config) = fixture("starved-tests", "", STARVED_TEST);
    let log = starved(tmp.path(), &config, &["--test", "starved"]);
    assert!(
        log.contains("1 test run: 1 passed"),
        "the starved test passes: {log}"
    );
    let wall = status_secs(&log, "PASS", "needs_a_second_of_its_own_cpu");
    assert!(
        wall > (FIXTURE_DEADLINE.0 * FIXTURE_DEADLINE.1) as f64,
        "the fixture was starved past its deadline ({wall}s): {log}"
    );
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
    let log = nextest(tmp.path(), &config, &["--lib"], None);
    assert_hung_timeout_with_cpu_wait(&log, "t::hangs");
}

#[test_id(tra1tkz)]
#[test]
fn a_hung_tests_target_test_is_still_a_timeout_and_its_capture_says_how_long_it_waited_for_a_cpu() {
    let (tmp, config) = fixture("hung-tests", "", testkit::stall::HUNG_LIB);
    let log = nextest(tmp.path(), &config, &["--test", "starved"], None);
    assert_hung_timeout_with_cpu_wait(&log, "t::hangs");
}
