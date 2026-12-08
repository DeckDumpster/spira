//! A run enters the test sandbox once, through `tools/test-sandbox/runner --around`, and every test
//! binary inside it is launched directly: the cargo config a test sees names no target runner. What
//! a test can reach inside is the test-sandbox suite's to prove with a probe binary; these tests
//! read files and spawn at most the runner itself.

#[macro_use]
extern crate spira_test_id;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

fn workspace() -> PathBuf {
    spira_config::resolve::checkout_root_for_process().unwrap()
}

/// The workspace's `.cargo/config.toml` as committed: a test sees the sandbox's runner-less
/// overlay at that path, so the file itself is read from the tree's own commit.
fn committed_cargo_config() -> toml::Table {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(workspace())
        .args(["show", "HEAD:.cargo/config.toml"])
        .output()
        .expect("git spawns");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .parse()
        .expect(".cargo/config.toml parses")
}

#[test_id(tx9xe9v)]
#[test]
fn cargo_names_the_sandbox_runner_outside_the_sandbox_and_the_overlay_is_that_config_without_it() {
    let ws = workspace();
    let overlay: toml::Table = fs::read_to_string(ws.join("tools/test-sandbox/cargo-config.toml"))
        .unwrap()
        .parse()
        .expect("cargo-config.toml parses");
    let mode = fs::metadata(ws.join("tools/test-sandbox/runner"))
        .expect("the runner exists")
        .permissions()
        .mode();
    assert_ne!(mode & 0o111, 0, "the runner is executable");
    let conf = committed_cargo_config();
    let target = conf
        .get("target")
        .and_then(toml::Value::as_table)
        .expect("a [target] table");
    for triple in ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"] {
        let runner = target
            .get(triple)
            .and_then(|t| t.get("runner"))
            .and_then(toml::Value::as_str);
        assert_eq!(
            runner,
            Some("tools/test-sandbox/runner"),
            "[target.{triple}] names the sandbox runner"
        );
    }
    assert!(
        target.keys().all(|k| !k.starts_with("cfg(")),
        "a cfg(...) key loses to a triple key in ~/.cargo/config.toml: {target:?}"
    );
    let mut without = conf.clone();
    without.remove("target");
    assert_eq!(
        overlay, without,
        "cargo-config.toml is .cargo/config.toml minus its target tables"
    );
}

#[test_id(tw5vhoi)]
#[test]
fn a_test_reads_no_target_runner_in_the_cargo_config_of_its_own_run() {
    let text = fs::read_to_string(workspace().join(".cargo/config.toml"))
        .expect("the workspace's .cargo/config.toml");
    let conf: toml::Table = text.parse().expect(".cargo/config.toml parses");
    let runners: Vec<_> = conf
        .get("target")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| v.get("runner").map(|r| format!("{k}: {r}")))
        .collect();
    assert!(
        runners.is_empty(),
        "cargo in the sandbox would launch each test through {runners:?}"
    );
}

#[test_id(tbf8ca5)]
#[test]
fn the_runner_called_as_a_target_runner_refuses_and_names_around() {
    let out = std::process::Command::new(workspace().join("tools/test-sandbox/runner"))
        .arg(system_paths::USR_BIN_TRUE)
        .output()
        .expect("the runner spawns");
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("--around"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test_id(ttrajft)]
#[test]
fn a_cargo_run_artifact_beside_fingerprint_runs_as_it_is_while_a_harness_in_deps_is_refused() {
    let tmp = testkit::TempDir::new("cargo-run-artifact");
    let profile = tmp.path().join("debug");
    fs::create_dir_all(profile.join(".fingerprint")).unwrap();
    fs::create_dir_all(profile.join("deps")).unwrap();
    let run = |bin: PathBuf| {
        testkit::write_exe(&bin, "#!/bin/sh\necho \"ran $1\"\n");
        std::process::Command::new(workspace().join("tools/test-sandbox/runner"))
            .arg(&bin)
            .arg("a")
            .output()
            .expect("the runner spawns")
    };
    let artifact = run(profile.join("tool"));
    assert_eq!(
        (artifact.status.code(), &artifact.stdout[..]),
        (Some(0), &b"ran a\n"[..]),
        "{}",
        String::from_utf8_lossy(&artifact.stderr)
    );
    let harness = run(profile.join("deps/tool-0123"));
    assert_eq!(
        (harness.status.code(), &harness.stdout[..]),
        (Some(2), &b""[..])
    );
}

#[test_id(trhutlx)]
#[test]
fn around_applies_the_environment_allow_list_once_keeping_rust_build_flags() {
    let printed = std::process::Command::new(workspace().join("tools/test-sandbox/runner"))
        .args(["--print-args", "--around", system_paths::USR_BIN_ENV])
        .env("SPIRA_RELEASE", "x")
        .env("RUSTFLAGS", "y")
        .env("CARGO_REGISTRY_TOKEN", "secret")
        .env("CARGO_REGISTRIES_X_TOKEN", "secret")
        .output()
        .expect("the runner spawns");
    let printed = String::from_utf8_lossy(&printed.stdout);
    assert!(
        printed.lines().any(|l| l == "RUSTFLAGS") && printed.lines().any(|l| l == "y"),
        "{printed}"
    );
    assert!(
        !printed.contains("SPIRA_RELEASE") && !printed.contains("secret"),
        "{printed}"
    );
    let out = std::process::Command::new(workspace().join("tools/test-sandbox/runner"))
        .args(["--around", system_paths::USR_BIN_ENV])
        .env("SPIRA_RELEASE", "x")
        .env("RUSTFLAGS", "y")
        .output()
        .expect("the runner spawns");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let env = String::from_utf8_lossy(&out.stdout);
    assert!(env.lines().any(|l| l == "RUSTFLAGS=y"), "{env}");
    assert!(!env.contains("SPIRA_RELEASE"), "{env}");
}

#[test_id(tqpbgk8)]
#[test]
fn a_test_in_the_sandbox_never_runs_as_uid_0() {
    let status = fs::read_to_string(Path::new(system_paths::PROC_SELF).join("status"))
        .expect("the process's own status");
    for key in ["Uid:", "Gid:"] {
        let line = status
            .lines()
            .find_map(|l| l.strip_prefix(key))
            .unwrap_or_else(|| panic!("no {key} line in {status}"));
        // The kernel's order: real, effective, saved, filesystem.
        let ids: Vec<u32> = line
            .split_whitespace()
            .map(|v| v.parse().unwrap())
            .collect();
        assert!(
            ids[0] != 0 && ids[1] != 0,
            "{key} a test runs with real {} and effective {}",
            ids[0],
            ids[1]
        );
    }
}

/// The repository's own git directory, which both sandboxes bind back read-only so a test can
/// run git against its checkout: a worktree's `.git` names `<common>/worktrees/<name>`.
fn git_common_dir() -> Option<PathBuf> {
    let dotgit = workspace().join(".git");
    let text = fs::read_to_string(&dotgit).ok()?;
    let gitdir = PathBuf::from(text.strip_prefix("gitdir:")?.trim());
    let gitdir = if gitdir.is_absolute() {
        gitdir
    } else {
        workspace().join(gitdir)
    };
    Some(match gitdir.parent() {
        Some(p) if p.file_name().is_some_and(|n| n == "worktrees") => p.parent()?.to_path_buf(),
        _ => gitdir,
    })
}

/// The object stores the checkout's repository borrows, as its alternates file names them.
fn borrowed_stores() -> Vec<PathBuf> {
    let objects = git_common_dir()
        .unwrap_or_else(|| workspace().join(".git"))
        .join("objects");
    let text = fs::read_to_string(objects.join("info/alternates")).unwrap_or_default();
    text.lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| objects.join(l))
        .collect()
}

/// Every path under `dir` a test can see, except the way down to each of `keep` and the kept
/// paths themselves.
fn visible_beyond(dir: &Path, keep: &[PathBuf], out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries {
        let p = e.unwrap().path();
        if keep.contains(&p) {
            continue;
        }
        if keep.iter().any(|k| k.starts_with(&p)) {
            visible_beyond(&p, keep, out);
        } else {
            out.push(p);
        }
    }
}

/// What the runner binds back on purpose: the git common dir and the object stores it borrows
/// (read-only), the workspace and CARGO_TARGET_DIR. When a checkout or its target lives under $HOME/spira (a worktree under
/// run/worktree/, a gate's own target under run/), the way down to it is mount scaffolding,
/// not the installation.
fn bound_back() -> Vec<PathBuf> {
    let canon = |p: PathBuf| fs::canonicalize(&p).unwrap_or(p);
    let mut keep: Vec<PathBuf> = git_common_dir().into_iter().map(canon).collect();
    keep.push(canon(workspace()));
    keep.extend(borrowed_stores().into_iter().map(canon));
    if let Some(t) = std::env::var_os("CARGO_TARGET_DIR") {
        keep.push(canon(PathBuf::from(t)));
    }
    keep
}

#[test_id(tev042r)]
#[test]
fn a_test_finds_no_installation_under_its_home() {
    let home = PathBuf::from(std::env::var_os("HOME").expect("the runner sets HOME"));
    let mut seen = Vec::new();
    visible_beyond(&home.join("spira"), &bound_back(), &mut seen);
    assert!(seen.is_empty(), "under $HOME/spira a test sees {seen:?}; only the repository's git directory, workspace and target are bound in");
    for p in [".config/spira", ".local/bin/work"] {
        assert!(
            !home.join(p).exists(),
            "$HOME/{p} is visible inside the sandbox"
        );
    }
}

fn print_args(args: &[&str]) -> Vec<String> {
    let out = std::process::Command::new(workspace().join("tools/test-sandbox/runner"))
        .arg("--print-args")
        .args(args)
        .output()
        .expect("the runner spawns");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(String::from)
        .collect()
}

#[test_id(tdbmfid)]
#[test]
fn around_binds_each_target_link_destination_writable_and_the_runner_less_cargo_config_over_the_workspaces(
) {
    let ws = workspace();
    let scratch = testkit::TempDir::new("around-dest");
    let dest = scratch.path().to_path_buf();
    let (target, link) = (ws.join("target"), ws.join("target/around-probe"));
    let made_target = !target.exists();
    fs::create_dir_all(&target).unwrap();
    let _ = fs::remove_file(&link);
    std::os::unix::fs::symlink(&dest, &link).unwrap();
    let args = print_args(&["--around", system_paths::USR_BIN_TRUE, "nextest", "run"]);
    fs::remove_file(&link).unwrap();
    if made_target {
        let _ = fs::remove_dir(&target);
    }
    let want = fs::canonicalize(&dest).unwrap().display().to_string();
    assert!(
        args.windows(3)
            .any(|w| w[0] == "--bind" && w[1] == want && w[2] == want),
        "{want} bound writable: {args:?}"
    );
    assert!(
        args.iter().any(|a| a == "--clearenv"),
        "the environment is cleared to the allow-list: {args:?}"
    );
    let overlay = ws
        .join("tools/test-sandbox/cargo-config.toml")
        .display()
        .to_string();
    let config = ws.join(".cargo/config.toml").display().to_string();
    assert!(
        args.windows(3)
            .any(|w| w[0] == "--ro-bind" && w[1] == overlay && w[2] == config),
        "the runner-less config is bound over the workspace's: {args:?}"
    );
    assert!(
        args.windows(3)
            .any(|w| w[0] == "--setenv" && w[1] == "GIT_CONFIG_SYSTEM"),
        "{args:?}"
    );
    assert_eq!(
        &args[args.len() - 4..],
        ["--", system_paths::USR_BIN_TRUE, "nextest", "run"]
    );
}

#[test_id(tdlszcq)]
#[test]
fn the_held_decision_comes_before_any_work_a_held_call_does_not_need() {
    let text = fs::read_to_string(workspace().join("tools/test-sandbox/runner")).unwrap();
    let held = text
        .find("[ -z \"$print\" ] && held")
        .expect("the runner decides held");
    for later in ["readlink -f", "gitdir:", "/bwrap"] {
        // not a path: a substring searched for in the runner script
        let first_use = text.find(later).unwrap();
        assert!(
            held < first_use,
            "`{later}` runs at byte {first_use}, before the held decision at {held}"
        );
    }
}

/// The runner `local/main` holds in `tree`, or `None` where the tree names no such ref.
fn landing_ref_runner(tree: &Path) -> Option<String> {
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(tree)
            .args(args)
            .output()
            .expect("git spawns")
    };
    let named = git(&["rev-parse", "--verify", "--quiet", "local/main"]);
    // A tree cloned without the landing branch holds no earlier runner to compare against, so
    // skipping it is legitimate. Git says that with exit 1 and nothing else; a broken ref warns.
    if named.status.code() == Some(1) && named.stderr.is_empty() {
        return None;
    }
    let show = git(&["show", "local/main:tools/test-sandbox/runner"]);
    assert!(
        show.status.success(),
        "local/main is named but its runner cannot be read: {}",
        String::from_utf8_lossy(&show.stderr)
    );
    Some(String::from_utf8(show.stdout).unwrap())
}

fn repo_with_one_commit(name: &str) -> testkit::TempDir {
    let tmp = testkit::TempDir::new(name);
    testkit::git(tmp.path(), &["init", "-q"]);
    testkit::git(tmp.path(), &["commit", "-q", "--allow-empty", "-m", "one"]);
    tmp
}

#[test_id(tgqy28d)]
#[test]
fn a_tree_that_names_no_landing_ref_has_no_runner_to_compare() {
    assert_eq!(
        landing_ref_runner(repo_with_one_commit("no-landing-ref").path()),
        None
    );
}

#[test_id(tzs4q8p)]
#[test]
#[should_panic(expected = "fatal:")]
fn a_landing_ref_whose_commit_cannot_be_read_fails_with_gits_stderr() {
    let tmp = repo_with_one_commit("unreadable-landing-ref");
    let refs = tmp.path().join(".git/refs/heads/local");
    fs::create_dir_all(&refs).unwrap();
    fs::write(refs.join("main"), format!("{}\n", "1".repeat(40))).unwrap();
    landing_ref_runner(tmp.path());
}

#[test_id(t7apa93)]
#[test]
#[should_panic(expected = "broken ref")]
fn a_broken_landing_ref_fails_rather_than_counting_as_absent() {
    let tmp = repo_with_one_commit("broken-landing-ref");
    let refs = tmp.path().join(".git/refs/heads/local");
    fs::create_dir_all(&refs).unwrap();
    fs::write(refs.join("main"), "junk\n").unwrap();
    landing_ref_runner(tmp.path());
}

#[test_id(t4iqnrz)]
#[test]
fn print_args_for_a_command_is_what_the_landing_ref_printed_but_for_the_environment_and_the_config_overlay(
) {
    let ws = workspace();
    let Some(old) = landing_ref_runner(&ws) else {
        eprintln!("skipped: this tree names no local/main");
        return;
    };
    let copy = ws.join("tools/test-sandbox/runner.landing-ref");
    testkit::write_exe(&copy, &old);
    let before = std::process::Command::new(&copy)
        .args([
            "--print-args",
            "--around",
            system_paths::USR_BIN_TRUE,
            "a",
            "b",
        ])
        .output();
    fs::remove_file(&copy).unwrap();
    let before = String::from_utf8(before.unwrap().stdout).unwrap();
    let landing_ref_kept_the_environment = !before.lines().any(|l| l == "--clearenv");
    let strip = |mut args: Vec<String>| {
        for name in [".cargo/config.toml", ".cargo/config"] {
            if let Some(i) = args
                .windows(3)
                .position(|w| w[0] == "--ro-bind" && w[1].ends_with(name) && w[1] == w[2])
            {
                args.drain(i..i + 3);
            }
        }
        if let Some(i) = args.windows(3).position(|w| {
            w[0] == "--ro-bind"
                && w[2].ends_with(".cargo/config.toml")
                && w[1].ends_with("test-sandbox/cargo-config.toml")
        }) {
            args.drain(i..i + 3);
        }
        while let Some(i) = args
            .windows(3)
            .position(|w| w[0] == "--bind" && w[1].contains("/around-dest"))
        {
            args.drain(i..i + 3);
        }
        if landing_ref_kept_the_environment {
            while let Some(i) = args.iter().position(|a| a == "--setenv") {
                args.drain(i..i + 3);
            }
            args.retain(|a| a != "--clearenv");
        }
        let home = fs::canonicalize(std::env::var_os("HOME").unwrap())
            .unwrap()
            .display()
            .to_string();
        let round_env = format!("{home}/spira-env");
        if let Some(i) = args
            .windows(3)
            .position(|w| w[0] == "--ro-bind" && w[1] == round_env && w[2] == round_env)
        {
            args.drain(i..i + 3);
        }
        // A landing ref's runner may carry over a broker directory, or print no round env.
        if let Some(i) = args
            .windows(3)
            .position(|w| w[0] == "--setenv" && w[1] == "PATH")
        {
            let kept: Vec<&str> = args[i + 2]
                .split(':')
                .filter(|d| !d.contains("-mosquitto-") && *d != format!("{round_env}/bin"))
                .collect();
            args[i + 2] = kept.join(":");
        }
        args
    };
    let now = strip(print_args(&[
        "--around",
        system_paths::USR_BIN_TRUE,
        "a",
        "b",
    ]));
    let before = strip(before.lines().map(String::from).collect());
    assert_eq!(now, before);
}

fn gate_environment_runner(
    fixture_home: &Path,
    release: &Path,
    tail: &str,
    args: &[&str],
) -> std::process::Output {
    let path = spira_config::release_path_from_env_with_tail(Some(release.to_str().unwrap()), tail)
        .unwrap();
    std::process::Command::new(workspace().join("tools/test-sandbox/runner"))
        .args(args)
        .env_clear()
        .env("PATH", path)
        .env("HOME", fixture_home)
        .output()
        .expect("the runner spawns")
}

const AROUND_CMD: &str = "spira-sandbox-fixture-cmd";

fn fixture_command(home: &Path) {
    let stub = home.join("toolchain/bin").join(AROUND_CMD);
    fs::create_dir_all(stub.parent().unwrap()).unwrap();
    fs::create_dir_all(home.join(".cargo/bin")).unwrap();
    testkit::write_exe(&stub, "#!/bin/sh\nexit 0\n");
    std::os::unix::fs::symlink(&stub, home.join(".cargo/bin").join(AROUND_CMD)).unwrap();
}

#[test_id(tg6blr3)]
#[test]
fn around_finds_the_command_the_gate_path_names_and_binds_its_toolchain_under_a_hidden_home() {
    let tmp = testkit::TempDir::new("around-gate-env");
    let home = fs::canonicalize(tmp.path()).unwrap().join("home");
    let release = tmp.path().join("release");
    fs::create_dir_all(&release).unwrap();
    fixture_command(&home);
    let tail = format!("{}/.cargo/bin", home.display());
    let out = gate_environment_runner(
        &home,
        &release,
        &tail,
        &["--print-args", "--around", AROUND_CMD, "--version"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let args: Vec<String> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    let cmd = format!("{}/.cargo/bin/{AROUND_CMD}", home.display());
    assert_eq!(
        &args[args.len() - 3..],
        ["--", cmd.as_str(), "--version"],
        "{args:?}"
    );
    let hidden = home.display().to_string();
    let shadow = args
        .windows(2)
        .position(|w| w[0] == "--tmpfs" && w[1] == hidden)
        .expect("the home is shadowed");
    let root = format!("{hidden}/toolchain");
    let at = args
        .windows(3)
        .position(|w| w[0] == "--ro-bind" && w[1] == root && w[2] == root)
        .expect("the toolchain is bound back");
    assert!(at > shadow, "{args:?}");
}

fn cargo_config_fixture(name: &str) -> (testkit::TempDir, PathBuf) {
    let tmp = testkit::TempDir::new(name);
    let home = fs::canonicalize(tmp.path()).unwrap().join("home");
    fs::create_dir_all(home.join(".cargo/bin")).unwrap();
    for f in ["config.toml", "config", "credentials.toml", "credentials"] {
        fs::write(home.join(".cargo").join(f), "").unwrap();
    }
    (tmp, home)
}

fn assert_config_bound_after_shadow_and_credentials_not(args: &[String], home: &Path) {
    let h = home.display().to_string();
    let shadow = args
        .windows(2)
        .position(|w| w[0] == "--tmpfs" && w[1] == h)
        .expect("the home is shadowed");
    let config = format!("{h}/.cargo/config.toml");
    let at = args
        .windows(3)
        .position(|w| w[0] == "--ro-bind" && w[1] == config && w[2] == config)
        .expect("config.toml is bound");
    assert!(at > shadow, "{args:?}");
    assert!(args.iter().all(|a| !a.contains("credentials")), "{args:?}");
    let legacy = format!("{h}/.cargo/config");
    let at = args
        .windows(3)
        .position(|w| w[0] == "--ro-bind" && w[1] == legacy && w[2] == legacy)
        .expect("the legacy config is bound");
    assert!(at > shadow, "{args:?}");
    assert!(
        args.windows(3)
            .any(|w| w[0] == "--setenv" && w[1] == "RUSTC_WRAPPER" && w[2].is_empty()),
        "an empty wrapper overrides the config's: {args:?}"
    );
    let home_cargo = format!("{h}/.cargo");
    assert!(
        args.windows(2)
            .all(|w| !(w[0].ends_with("bind") && w[1] == home_cargo)),
        "{args:?}"
    );
}

#[test_id(tkobgq3)]
#[test]
fn around_binds_the_cargo_config_back_read_only_and_never_the_credentials() {
    let (tmp, home) = cargo_config_fixture("around-cargo-config");
    let release = tmp.path().join("release");
    fs::create_dir_all(&release).unwrap();
    fixture_command(&home);
    let tail = format!("{}/.cargo/bin", home.display());
    let out = gate_environment_runner(
        &home,
        &release,
        &tail,
        &["--print-args", "--around", AROUND_CMD, "--version"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let args: Vec<String> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    assert_config_bound_after_shadow_and_credentials_not(&args, &home);
    assert!(!args.iter().any(|a| a == "--unsetenv"), "{args:?}");
}

#[test_id(tc9c93q)]
#[test]
fn a_binary_run_binds_the_declared_cargo_homes_config_back_read_only_and_never_the_credentials() {
    let (_tmp, home) = cargo_config_fixture("binary-cargo-config");
    let out = std::process::Command::new(workspace().join("tools/test-sandbox/runner"))
        .args(["--print-args", "--around", system_paths::USR_BIN_TRUE])
        .env_clear()
        .env(
            "PATH",
            format!("{}:{}", system_paths::USR_BIN, system_paths::BIN),
        )
        .env("HOME", &home)
        .env("CARGO_HOME", home.join(".cargo"))
        .output()
        .expect("the runner spawns");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let args: Vec<String> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    assert_config_bound_after_shadow_and_credentials_not(&args, &home);
}

/// The printed command line for a caller whose only installation is what `home` holds.
fn print_args_under_home(home: &Path) -> Vec<String> {
    let out = std::process::Command::new(workspace().join("tools/test-sandbox/runner"))
        .args(["--print-args", "--around", system_paths::USR_BIN_TRUE])
        .env_clear()
        .env(
            "PATH",
            format!("{}:{}", system_paths::USR_BIN, system_paths::BIN),
        )
        .env("HOME", home)
        .output()
        .expect("the runner spawns");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(String::from)
        .collect()
}

fn sandbox_path_in(args: &[String]) -> Vec<PathBuf> {
    let path = &args
        .windows(3)
        .find(|w| w[0] == "--setenv" && w[1] == "PATH")
        .expect("a PATH is set")[2];
    std::env::split_paths(path).collect()
}

#[test_id(tdu6g7u)]
#[test]
fn a_rounds_spira_env_is_bound_back_over_the_hidden_home_and_its_bin_is_on_the_sandbox_path() {
    let tmp = testkit::TempDir::new("around-round-env");
    let root = fs::canonicalize(tmp.path()).unwrap();
    let (home, store_env) = (root.join("home"), root.join("store-env"));
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(store_env.join("bin")).unwrap();
    testkit::write_exe(store_env.join("bin/dolt"), "#!/bin/sh\nexit 0\n");
    std::os::unix::fs::symlink(&store_env, home.join("spira-env")).unwrap();
    let args = print_args_under_home(&home);
    let hidden = home.display().to_string();
    let shadow = args
        .windows(2)
        .position(|w| w[0] == "--tmpfs" && w[1] == hidden)
        .expect("the home is shadowed");
    let env = format!("{hidden}/spira-env");
    let at = args
        .windows(3)
        .position(|w| w[0] == "--ro-bind" && w[1] == env && w[2] == env);
    assert!(
        at.is_some_and(|at| at > shadow),
        "{env} is not bound back over the hidden home: {args:?}"
    );
    let dirs = sandbox_path_in(&args);
    let installed = dirs
        .iter()
        .position(|d| *d == home.join(".local/lib/spira-env/bin"))
        .expect("the installed env is on PATH");
    assert_eq!(
        dirs.get(installed + 1),
        Some(&home.join("spira-env/bin")),
        "the round's env follows the installed one: {dirs:?}"
    );
}

#[test_id(tidh4by)]
#[test]
fn a_home_without_a_rounds_spira_env_gets_neither_its_bind_nor_its_path_entry() {
    let tmp = testkit::TempDir::new("around-no-round-env");
    let home = fs::canonicalize(tmp.path()).unwrap().join("home");
    fs::create_dir_all(&home).unwrap();
    let args = print_args_under_home(&home);
    let env = home.join("spira-env").display().to_string();
    assert!(args.iter().all(|a| !a.contains(&env)), "{args:?}");
}

#[test_id(tj4gn43)]
#[test]
fn around_without_the_command_on_path_is_no_verdict_and_names_the_path() {
    let tmp = testkit::TempDir::new("around-no-cargo");
    let home = fs::canonicalize(tmp.path()).unwrap().join("home");
    let release = tmp.path().join("release");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&release).unwrap();
    let out = gate_environment_runner(&home, &release, "", &["--around", AROUND_CMD, "--version"]);
    assert_eq!(
        out.status.code(),
        Some(75),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(&format!("{AROUND_CMD} is not on PATH"))
            && err.contains(&release.display().to_string()),
        "{err}"
    );
}

#[test_id(tznf3mn)]
#[test]
fn a_held_run_keeps_the_identity_an_enclosing_sandbox_handed_in_when_run_is_unwritable() {
    let tmp = testkit::TempDir::new("held-identity");
    let identity = fs::canonicalize(tmp.path())
        .unwrap()
        .join("handed.gitconfig");
    fs::write(
        &identity,
        "[user]\n\tname = handed\n\temail = handed@localhost\n",
    )
    .unwrap();
    let held_env = |handed: Option<&Path>| {
        let mut cmd = std::process::Command::new(workspace().join("tools/test-sandbox/runner"));
        cmd.args(["--around", system_paths::USR_BIN_ENV]);
        match handed {
            Some(path) => cmd.env("GIT_CONFIG_SYSTEM", path),
            None => cmd.env_remove("GIT_CONFIG_SYSTEM"),
        };
        let out = cmd.output().expect("the runner spawns");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let kept = held_env(Some(&identity));
    let want = format!("GIT_CONFIG_SYSTEM={}", identity.display());
    assert!(kept.lines().any(|l| l == want), "{kept}");
    // The control: with nothing handed in, the same held spawn names the sandbox's own file.
    let own = held_env(None);
    assert!(
        own.lines()
            .any(|l| l == "GIT_CONFIG_SYSTEM=/run/test-sandbox/gitconfig"),
        "{own}"
    );
}

/// A test already runs inside the sandbox, so the runner it spawns finds itself held; the shared
/// mount namespace proves it ran in place. An outer bwrap cannot nest everywhere.
#[test_id(tbn3djw)]
#[test]
fn a_held_run_sees_an_empty_rustc_wrapper_whatever_wrapper_its_caller_names() {
    let out = std::process::Command::new(workspace().join("tools/test-sandbox/runner"))
        .args([
            "--around",
            system_paths::BIN_SH,
            "-c",
            "readlink /proc/self/ns/mnt && env",
        ]) // not a path: a script
        .env("RUSTC_WRAPPER", "sccache")
        .output()
        .expect("the runner spawns");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let env = String::from_utf8_lossy(&out.stdout);
    let own = fs::read_link(Path::new(system_paths::PROC_SELF).join("ns/mnt")).unwrap();
    assert_eq!(
        env.lines().next(),
        own.to_str(),
        "the runner made a new sandbox instead of running held: {env}"
    );
    assert!(env.lines().any(|l| l == "RUSTC_WRAPPER="), "{env}");
}

fn conf_default(key: &str) -> u64 {
    let registry = spira_config::registry::Registry::from_dirs(&workspace().join("spira")).unwrap();
    let expr = registry
        .get(key)
        .and_then(|k| k.default_expr())
        .unwrap_or_else(|| panic!("{key} has a default"));
    expr.trim_matches('"').parse().unwrap()
}

#[test_id(tpzzf50)]
#[test]
fn the_nextest_config_is_the_unit_deadline_defaults() {
    let want = spira_config::unit_tier::nextest_config(
        (
            conf_default("SPIRA_UNIT_TEST_DEADLINE_SECS"),
            conf_default("SPIRA_UNIT_TEST_DEADLINE_PERIODS"),
        ),
        (
            conf_default("SPIRA_INTEGRATION_TEST_DEADLINE_SECS"),
            conf_default("SPIRA_INTEGRATION_TEST_DEADLINE_PERIODS"),
        ),
        &spira_config::unit_tier::DenyList::default(),
        "debug",
    );
    assert_eq!(
        fs::read_to_string(workspace().join(".config/nextest.toml")).unwrap(),
        want
    );
}

#[test_id(ths23zl)]
#[test]
fn the_rounds_config_carries_the_unit_deadline_defaults() {
    let spira = spira_config::load(&workspace().join("spira/testlib/complete.toml"))
        .unwrap()
        .spira
        .unwrap();
    for key in [
        "SPIRA_UNIT_TEST_DEADLINE_SECS",
        "SPIRA_UNIT_TEST_DEADLINE_PERIODS",
        "SPIRA_INTEGRATION_TEST_DEADLINE_SECS",
        "SPIRA_INTEGRATION_TEST_DEADLINE_PERIODS",
    ] {
        let declared = spira.get_u32(key).unwrap().map(u64::from);
        assert_eq!(
            declared,
            Some(conf_default(key)),
            "complete.toml's {key} differs from the conf.d default"
        );
    }
}

#[test_id(tewojri)]
#[test]
fn the_integration_and_sim_targets_keep_a_two_minute_deadline_in_the_nextest_config() {
    let config: toml::Table = fs::read_to_string(workspace().join(".config/nextest.toml"))
        .unwrap()
        .parse()
        .unwrap();
    let overrides = config["profile"]["default"]
        .get("overrides")
        .and_then(|o| o.as_array())
        .expect("an override scopes the tests/ targets");
    let tests = overrides
        .iter()
        .find(|o| o["filter"].as_str() == Some("kind(test)"))
        .expect("an override for kind(test)");
    assert_eq!(tests["slow-timeout"]["period"].as_str(), Some("60s"));
    assert_eq!(
        tests["slow-timeout"]["terminate-after"].as_integer(),
        Some(2)
    );
}

#[test_id(tlmmajp)]
#[test]
fn print_args_prints_the_command_line_and_never_runs_the_command() {
    let tmp = testkit::TempDir::new("print-args-probe");
    let marker = tmp.path().join("ran");
    let bin = tmp.path().join("probe");
    testkit::write_exe(&bin, &format!("#!/bin/bash\ntouch {}\n", marker.display()));
    let out = std::process::Command::new(workspace().join("tools/test-sandbox/runner"))
        .args(["--print-args", "--around"])
        .arg(&bin)
        .output()
        .unwrap();
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("bwrap"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!marker.exists());
}

#[test_id(tkt2rbj)]
#[test]
fn the_built_testenv_supervisor_records_who_signalled_it_and_passes_the_signal_on() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    let dir = testkit::TempDir::new("supervise-record");
    let record = dir.path().join("rec");
    let mut sup = Command::new(testkit::bin_exe("testenv"))
        .args(["sandbox-supervise"])
        .arg(&record)
        .args(["sh", "-c", "echo ready; exec sleep 29.5"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = String::new();
    BufReader::new(sup.stdout.take().unwrap())
        .read_line(&mut ready)
        .unwrap();
    assert_eq!(ready.trim(), "ready");
    let mut killer = Command::new("kill")
        .args(["-TERM", &sup.id().to_string()])
        .spawn()
        .unwrap();
    let status = sup.wait().unwrap();
    let text = fs::read_to_string(&record).unwrap();
    assert!(
        text.starts_with(&format!(
            "testenv: stopped from outside: sig=15 from pid={} cmd=",
            killer.id()
        )),
        "{text}"
    );
    assert_eq!(status.code(), Some(143));
    killer.wait().unwrap();
}

#[test_id(tzvk5ed)]
#[test]
fn around_binds_a_relative_config_file_argument_at_its_absolute_path() {
    let tmp = testkit::TempDir::new("around-config-file-relative");
    fs::write(tmp.path().join("gate-unit-nextest.toml"), "").unwrap();
    let out = std::process::Command::new(workspace().join("tools/test-sandbox/runner"))
        .current_dir(tmp.path())
        .args([
            "--print-args",
            "--around",
            system_paths::USR_BIN_TRUE,
            "--config-file",
            "gate-unit-nextest.toml",
        ])
        .output()
        .unwrap();
    let printed = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = printed.lines().collect();
    let path = fs::canonicalize(tmp.path().join("gate-unit-nextest.toml"))
        .unwrap()
        .display()
        .to_string();
    assert!(
        lines
            .windows(3)
            .any(|w| w[0] == "--ro-bind" && w[1] == path && w[2] == path),
        "{printed}"
    );
    assert!(
        !lines
            .windows(2)
            .any(|w| w[0] == "--ro-bind" && w[1] == "gate-unit-nextest.toml"),
        "{printed}"
    );
}

#[test_id(t4nmj1z)]
#[test]
fn around_binds_a_config_file_argument_read_only_so_a_config_in_the_hidden_home_stays_readable() {
    let tmp = testkit::TempDir::new("around-config-file");
    let home = fs::canonicalize(tmp.path()).unwrap().join("home");
    fs::create_dir_all(&home).unwrap();
    let cfg = home.join("round-nextest.toml");
    fs::write(&cfg, "").unwrap();
    let out = std::process::Command::new(workspace().join("tools/test-sandbox/runner"))
        .args([
            "--print-args",
            "--around",
            system_paths::USR_BIN_TRUE,
            "--config-file",
        ])
        .arg(&cfg)
        .env("HOME", &home)
        .output()
        .unwrap();
    let printed = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = printed.lines().collect();
    let (home, path) = (home.display().to_string(), cfg.display().to_string());
    let hidden = lines
        .windows(2)
        .position(|w| w[0] == "--tmpfs" && w[1] == home)
        .unwrap_or_else(|| panic!("the home is hidden: {printed}"));
    let bound = lines
        .windows(3)
        .position(|w| w[0] == "--ro-bind" && w[1] == path && w[2] == path)
        .unwrap_or_else(|| panic!("the config is bound: {printed}"));
    assert!(
        hidden < bound,
        "the config is bound on top of the hidden home: {printed}"
    );
}

#[test_id(tnlu21j)]
#[test]
fn every_build_keeps_frame_pointers_so_a_perf_profile_names_its_callers() {
    let flags: Vec<String> = committed_cargo_config()
        .get("build")
        .and_then(|b| b.get("rustflags"))
        .and_then(toml::Value::as_array)
        .expect("[build] rustflags")
        .iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    assert!(
        flags
            .windows(2)
            .any(|w| w[0] == "-C" && w[1] == "force-frame-pointers=yes"),
        "{flags:?}"
    );
}

const SHF_COMPRESSED: u64 = 0x800;

fn section_flags(elf: &[u8], name: &str) -> u64 {
    let u16_at = |o: usize| u16::from_le_bytes(elf[o..o + 2].try_into().unwrap()) as usize;
    let u32_at = |o: usize| u32::from_le_bytes(elf[o..o + 4].try_into().unwrap()) as usize;
    let u64_at = |o: usize| u64::from_le_bytes(elf[o..o + 8].try_into().unwrap());
    let (shoff, shentsize, shnum, shstrndx) = (
        u64_at(0x28) as usize,
        u16_at(0x3a),
        u16_at(0x3c),
        u16_at(0x3e),
    );
    let strtab = u64_at(shoff + shstrndx * shentsize + 0x18) as usize;
    (0..shnum)
        .map(|i| shoff + i * shentsize)
        .find(|h| {
            let at = strtab + u32_at(*h);
            elf[at..].starts_with(name.as_bytes()) && elf[at + name.len()] == 0
        })
        .map(|h| u64_at(h + 8))
        .unwrap_or_else(|| panic!("no {name} section"))
}

#[test_id(tn7yeya)]
#[test]
fn a_linked_binary_keeps_its_debug_sections_compressed_and_a_panic_still_names_file_and_line() {
    let flags: Vec<String> = committed_cargo_config()["build"]["rustflags"]
        .as_array()
        .expect("[build] rustflags")
        .iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    let dir = testkit::TempDir::new("compressed-debug");
    let src = dir.path().join("probe.rs");
    fs::write(&src, "#[inline(always)]\nfn inner(x: u32) -> u32 { if x > 2 { panic!(\"boom\") } x }\nfn main() { println!(\"{}\", inner(std::env::args().count() as u32 + 5)); }\n").unwrap();
    let bin = dir.path().join("probe");
    let mut rustc = std::process::Command::new("rustc");
    rustc
        .args([
            "-C",
            "debuginfo=line-tables-only",
            "-C",
            "split-debuginfo=unpacked",
            "--edition",
            "2021",
            "-o",
        ])
        .arg(&bin)
        .arg(&src)
        .args(&flags)
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS");
    let built = rustc.output().expect("rustc spawns");
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    assert!(
        section_flags(&fs::read(&bin).unwrap(), ".debug_line") & SHF_COMPRESSED != 0,
        "the line table is stored compressed"
    );
    let run = std::process::Command::new(&bin)
        .env("RUST_BACKTRACE", "1")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&run.stderr);
    assert!(
        err.contains("probe.rs:2:"),
        "the panic names its location: {err}"
    );
    assert!(
        err.contains("probe.rs:3:"),
        "the backtrace names the inlined caller's file and line: {err}"
    );
}

/// Targets of spira-runtime that stay beside its one `it` binary: each edits the process
/// environment or counts process-wide state, which a binary shared by cargo's threads cannot hold.
const RUNTIME_STANDALONE_TESTS: &[&str] = &[
    "batcher_conflict",
    "batcher_cut_blockers",
    "batcher_image_build",
    "batcher_recut_observe",
    "cadence_keys",
    "cockpit_tiers_idle",
    "fixture_door_after_early_reader",
    "intake_gh_quiet_observe",
    "margin_review_topic",
    "persona_ops_brief",
    "publish_observe_open_prs",
    "queue_notify_note",
    "queue_step_observe_carry",
    "ref_wakes",
    "sentinel_call_own_account",
    "sentinel_call_quiet_observe",
    "sentinel_pass_quiet_observe",
    "sift_reads",
    "sources_on_the_loop",
    "store_quiet_tick",
    "sweep_reclaim_runners",
    "task_d_broker_exec",
    "task_f_incident_file_runners",
    "task_reads_observed",
    "task_reads_world",
    "throughput_quiet_observe",
    "watch_topics",
    "world_publish_backlog",
    "world_readiness_dependents",
    "world_readiness_dependents_off",
];

#[test_id(tt8chiw)]
#[test]
fn spira_runtime_links_one_integration_binary_beside_only_its_named_standalone_targets() {
    let ws = workspace();
    let manifest: toml::Table = fs::read_to_string(ws.join("spira-runtime/Cargo.toml"))
        .unwrap()
        .parse()
        .unwrap();
    let mut declared: Vec<String> = manifest["test"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .filter(|n| n != "it")
        .collect();
    declared.sort();
    let mut allowed: Vec<String> = RUNTIME_STANDALONE_TESTS
        .iter()
        .map(|s| s.to_string())
        .collect();
    allowed.sort();
    assert_eq!(declared, allowed, "a test file of spira-runtime joins tests/it/ unless it must be its own process; name the exception in RUNTIME_STANDALONE_TESTS");
    let mut files: Vec<String> = fs::read_dir(ws.join("spira-runtime/tests"))
        .unwrap()
        .filter_map(|e| e.unwrap().file_name().into_string().ok())
        .filter_map(|n| n.strip_suffix(".rs").map(str::to_owned))
        .collect();
    files.sort();
    assert_eq!(
        files, allowed,
        "every tests/*.rs file is a declared standalone target"
    );
}

const LENT_FILE: &str = "lent.txt";

/// A home holding a repository at `round-work` and, at `attr/b1`, a clone that borrowed its
/// objects (`git clone --reference`). Returns the home and the clone, which carries a copy of the
/// runner and so is its own workspace.
fn borrowed_objects_fixture(name: &str) -> (testkit::TempDir, PathBuf, PathBuf) {
    let tmp = testkit::TempDir::new(name);
    let home = fs::canonicalize(tmp.path()).unwrap().join("home");
    let lent = home.join("round-work");
    fs::create_dir_all(lent.join("tools/test-sandbox")).unwrap();
    fs::create_dir_all(lent.join(".cargo")).unwrap();
    let ws = workspace();
    testkit::write_exe(
        lent.join("tools/test-sandbox/runner"),
        &fs::read_to_string(ws.join("tools/test-sandbox/runner")).unwrap(),
    );
    for rel in ["tools/test-sandbox/cargo-config.toml", ".cargo/config.toml"] {
        fs::copy(ws.join(rel), lent.join(rel)).unwrap();
    }
    fs::write(lent.join(LENT_FILE), "borrowed content\n").unwrap();
    testkit::git(&lent, &["init", "-q", "-b", "main"]);
    testkit::git(&lent, &["add", "-A"]);
    testkit::git(
        &lent,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "first"],
    );
    let clone = home.join("attr/b1");
    let from = format!("file://{}", lent.display());
    testkit::git(
        &home,
        &[
            "clone",
            "--quiet",
            "--reference",
            lent.to_str().unwrap(),
            "--branch",
            "main",
            &from,
            clone.to_str().unwrap(),
        ],
    );
    assert_eq!(
        fs::read_to_string(clone.join(".git/objects/info/alternates"))
            .unwrap()
            .trim(),
        lent.join(".git/objects").display().to_string(),
        "the clone borrowed the lender's object store, or this fixture proves nothing"
    );
    (tmp, home, clone)
}

/// `tree`'s own runner, with `home` as the only home it knows of.
fn runner_of(tree: &Path, home: &Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new(tree.join("tools/test-sandbox/runner"))
        .args(args)
        .current_dir(tree)
        .env_clear()
        .env(
            "PATH",
            format!("{}:{}", system_paths::USR_BIN, system_paths::BIN),
        )
        .env("HOME", home)
        .output()
        .expect("the runner spawns")
}

fn bound_after_shadow(args: &[String], shadowed: &Path, bound: &Path) -> bool {
    let (shadowed, bound) = (shadowed.display().to_string(), bound.display().to_string());
    let shadow = args
        .windows(2)
        .position(|w| w[0] == "--tmpfs" && w[1] == shadowed)
        .unwrap_or_else(|| panic!("{shadowed} is shadowed: {args:?}"));
    args.windows(3)
        .position(|w| w[0] == "--ro-bind" && w[1] == bound && w[2] == bound)
        .is_some_and(|at| at > shadow)
}

fn runner_args(tree: &Path, home: &Path) -> Vec<String> {
    let out = runner_of(
        tree,
        home,
        &["--print-args", "--around", system_paths::USR_BIN_TRUE],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(String::from)
        .collect()
}

fn unit_profile(tree: &Path, home: &Path) -> testenv::sandbox::Profile {
    let target = home.join("target");
    fs::create_dir_all(&target).unwrap();
    testenv::sandbox::Profile::for_run(tree, &target, &home.join("targets"), home, 1)
}

#[test_id(tp4m8kd)]
#[test]
fn around_binds_a_borrowed_object_store_back_over_the_hidden_home() {
    let (_tmp, home, clone) = borrowed_objects_fixture("around-borrowed-odb");
    let args = runner_args(&clone, &home);
    let odb = home.join("round-work/.git/objects");
    assert!(
        bound_after_shadow(&args, &home.join("round-work"), &odb),
        "{} is not bound back over the hidden home, so git inside cannot read the workspace's HEAD: {args:?}",
        odb.display()
    );
}

#[test_id(tr7q2vn)]
#[test]
fn the_unit_sandbox_binds_a_borrowed_object_store_back_over_the_hidden_home() {
    let (_tmp, home, clone) = borrowed_objects_fixture("profile-borrowed-odb");
    let args = unit_profile(&clone, &home).bwrap_args();
    let odb = home.join("round-work/.git/objects");
    assert!(
        bound_after_shadow(&args, &home, &odb),
        "{} is not bound back over the hidden home: {args:?}",
        odb.display()
    );
}

#[test_id(tte98ko)]
#[test]
fn both_sandboxes_resolve_a_relative_alternate_against_objects_and_skip_blank_and_comment_lines() {
    let (_tmp, home, clone) = borrowed_objects_fixture("relative-borrowed-odb");
    fs::write(
        clone.join(".git/objects/info/alternates"),
        "# lent\n\n../../../../round-work/.git/objects\n",
    )
    .unwrap();
    let odb = home.join("round-work/.git/objects");
    let args = runner_args(&clone, &home);
    assert!(
        bound_after_shadow(&args, &home.join("round-work"), &odb),
        "{args:?}"
    );
    assert!(!args.iter().any(|a| a.contains('#')), "{args:?}");
    let profile = unit_profile(&clone, &home);
    assert!(
        bound_after_shadow(&profile.bwrap_args(), &home, &odb),
        "{:?}",
        profile.bwrap_args()
    );
}

#[test_id(tw7ly38)]
#[test]
fn the_unit_sandbox_hands_a_plain_checkout_absolute_alternates_where_it_remounts_the_tree() {
    let (_tmp, home, clone) = borrowed_objects_fixture("remounted-relative-odb");
    let file = clone.join(".git/objects/info/alternates");
    fs::write(&file, "../../../../round-work/.git/objects\n").unwrap();
    let profile = unit_profile(&clone, &home);
    let args = profile.bwrap_args();
    let inside = format!(
        "{}/.git/objects/info/alternates",
        testenv::sandbox::TREE_MOUNT
    );
    let tree = args
        .iter()
        .position(|a| a == testenv::sandbox::TREE_MOUNT)
        .expect("the tree is mounted");
    let at = args
        .windows(3)
        .position(|w| w[0] == "--ro-bind" && w[2] == inside)
        .unwrap_or_else(|| {
            panic!("a relative entry names nothing under the remounted tree: {args:?}")
        });
    assert!(at > tree, "{args:?}");
    profile.write_alternates().unwrap();
    assert_eq!(
        fs::read_to_string(&args[at + 1]).unwrap(),
        format!("{}\n", home.join("round-work/.git/objects").display())
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "../../../../round-work/.git/objects\n",
        "the host's own file is untouched"
    );
}

#[test_id(tnqmcnk)]
#[test]
fn both_sandboxes_read_a_worktrees_alternates_from_its_common_git_dir() {
    let (_tmp, home, clone) = borrowed_objects_fixture("worktree-borrowed-odb");
    let tree = home.join("attr/wt");
    testkit::git(
        &clone,
        &["worktree", "add", "-q", "--detach", tree.to_str().unwrap()],
    );
    let odb = home.join("round-work/.git/objects");
    let args = runner_args(&tree, &home);
    assert!(
        bound_after_shadow(&args, &home.join("round-work"), &odb),
        "{args:?}"
    );
    assert!(bound_after_shadow(
        &unit_profile(&tree, &home).bwrap_args(),
        &home,
        &odb
    ));
}

fn assert_names_the_dangling_alternate(refusal: &str, clone: &Path, missing: &Path) {
    for want in [
        clone
            .join(".git/objects/info/alternates")
            .display()
            .to_string(),
        missing.display().to_string(),
        "dissociate".into(),
    ] {
        assert!(
            refusal.contains(&want),
            "the refusal does not name {want}: {refusal}"
        );
    }
}

#[test_id(tqtjyn0)]
#[test]
fn around_refuses_a_dangling_alternate_while_print_args_still_prints() {
    let (_tmp, home, clone) = borrowed_objects_fixture("around-dangling-odb");
    fs::remove_dir_all(home.join("round-work")).unwrap();
    runner_args(&clone, &home);
    let out = runner_of(&clone, &home, &["--around", system_paths::USR_BIN_TRUE]);
    assert_eq!(
        out.status.code(),
        Some(2),
        "the run is not refused: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_names_the_dangling_alternate(
        &String::from_utf8_lossy(&out.stderr),
        &clone,
        &home.join("round-work/.git/objects"),
    );
}

#[test_id(tz7ei4j)]
#[test]
fn the_unit_sandbox_refuses_a_dangling_alternate_before_it_starts() {
    let (_tmp, home, clone) = borrowed_objects_fixture("profile-dangling-odb");
    fs::remove_dir_all(home.join("round-work")).unwrap();
    let profile = unit_profile(&clone, &home);
    let out = home.join("out");
    let refusal = testenv::sandbox::run("bwrap", &profile, Path::new("probe.sh"), &out, None, None)
        .expect_err("the run is not refused");
    assert_names_the_dangling_alternate(&refusal, &clone, &home.join("round-work/.git/objects"));
    assert!(!out.exists(), "the refusal comes before the run starts");
}

#[test_id(txerd78)]
#[test]
fn git_inside_the_real_sandbox_reads_a_file_from_a_borrowed_object_store() {
    // A kernel that confines bwrap's children refuses the nested sandbox; the testenv container does not.
    if testenv::sandbox::usable("bwrap").is_err() {
        eprintln!("skipped: no nested sandbox can be made here");
        return;
    }
    let (_tmp, home, clone) = borrowed_objects_fixture("e2e-borrowed-odb");
    let out = runner_of(
        &clone,
        &home,
        &["--around", "git", "show", &format!("HEAD:{LENT_FILE}")],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "borrowed content\n");
}
