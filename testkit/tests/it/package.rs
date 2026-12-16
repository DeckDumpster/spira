//! The two test packages, built from nothing but their package files.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use testkit::TempDir;

const TEST_ID: &str = "spira-test-id";
const SUPPORT: &str = "spira-test-support";

fn package_version(name: &str) -> String {
    let manifest = std::fs::read_to_string(workspace_root().join(name).join("Cargo.toml")).unwrap();
    let table: toml::Table = manifest.parse().unwrap();
    table["package"]["version"].as_str().unwrap().to_string()
}

fn workspace_root() -> PathBuf {
    testkit::manifest_dir()
        .parent()
        .expect("the crate sits in the workspace")
        .to_path_buf()
}

fn cargo(dir: &Path, args: &[&str]) -> Output {
    Command::new("cargo")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("cargo runs")
}

fn assert_ok(what: &str, out: &Output) {
    assert!(
        out.status.success(),
        "{what}: {}\n{}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Workspace crates `package` names as a normal or build dependency.
fn workspace_dependencies(package: &str) -> Vec<String> {
    let out = cargo(
        &workspace_root(),
        &[
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--offline",
        ],
    );
    assert_ok("cargo metadata", &out);
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let packages = meta["packages"].as_array().unwrap();
    let members: Vec<&str> = packages
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    let me = packages
        .iter()
        .find(|p| p["name"] == package)
        .unwrap_or_else(|| panic!("{package} is not a workspace crate"));
    let mut named: Vec<String> = me["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["kind"] != "dev")
        .filter_map(|d| d["name"].as_str())
        .filter(|n| members.contains(n))
        .map(str::to_string)
        .collect();
    named.sort();
    named.dedup();
    named
}

#[test_id(t11abd2)]
#[test]
fn neither_package_names_a_workspace_crate_and_testkit_names_the_ones_it_keeps() {
    assert_eq!(workspace_dependencies(TEST_ID), Vec::<String>::new());
    assert_eq!(workspace_dependencies(SUPPORT), Vec::<String>::new());
    let kit = workspace_dependencies("testkit");
    for crate_ in ["nonwork-pure", "workspace-members"] {
        assert!(kit.iter().any(|n| n == crate_), "{crate_} in {kit:?}");
    }
}

const CONSUMER_TEST: &str = r##"
#[macro_use]
extern crate spira_test_id;

use spira_test_support::{
    alive, await_file, env, env_read, git, gone, gone_in, manifest_dir, write_exe, ChildGuard,
    Deadline, Signal, TempDir,
};
use std::time::Duration;

#[test_id(t50dcg6)]
#[test]
fn a_provider_test_uses_every_helper() {
    let dir = TempDir::new("provider");
    assert!(dir.path().is_dir());
    assert!(manifest_dir().join("Cargo.toml").is_file());

    let exe = dir.join("hello");
    write_exe(&exe, "#!/bin/sh\necho hello\n");
    let out = std::process::Command::new(&exe).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hello\n");

    {
        let _edit = env(&[("PROVIDER_TEST_VAR", Some("1"))]);
        assert_eq!(std::env::var("PROVIDER_TEST_VAR").as_deref(), Ok("1"));
    }
    {
        let _read = env_read();
        assert!(std::env::var_os("PROVIDER_TEST_VAR").is_none());
    }

    let mut child = ChildGuard::spawn(std::process::Command::new("sleep").arg("30"));
    let pid = child.id();
    assert!(alive(pid));
    assert!(!gone_in(pid, Duration::from_millis(20)));
    child.kill();
    assert!(gone(pid));
    assert!(!alive(pid));

    let marker = dir.join("marker");
    let signal = Signal::new(0u32);
    signal.tell(|n| *n += 1);
    assert_eq!(signal.wait(Duration::from_secs(5), |n| (*n > 0).then_some(*n).ok_or("never told".into())), 1);
    Deadline::after(Duration::from_secs(5)).left("the deadline passed");
    std::fs::write(&marker, "x").unwrap();
    assert!(await_file(&marker, Duration::from_secs(5), |p| p.exists().then_some(true)));

    git(&dir, &["init", "-q"]);
    std::fs::write(dir.join("f"), "x").unwrap();
    git(&dir, &["add", "f"]);
    git(&dir, &["commit", "-q", "-m", "one"]);
    assert_eq!(git(&dir, &["log", "-1", "--format=%an"]), "t");
}
"##;

fn manifest(name: &str, dependencies: &[(&str, &str)]) -> String {
    let deps: String = dependencies
        .iter()
        .map(|(n, p)| format!("{n} = {{ path = \"{p}\" }}\n"))
        .collect();
    format!("[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[workspace]\n\n[dev-dependencies]\n{deps}")
}

#[test_id(t6w6dyd)]
#[test]
fn the_packages_build_and_pass_their_tests_unpacked_alone_and_serve_a_provider_test() {
    let target = TempDir::new("test-packages-target");
    let packed = cargo(
        &workspace_root(),
        &[
            "package",
            "-p",
            TEST_ID,
            "-p",
            SUPPORT,
            "--offline",
            "--allow-dirty",
            "--no-verify",
            "--target-dir",
            &target.display().to_string(),
        ],
    );
    assert_ok("cargo package", &packed);

    let alone = TempDir::new("test-packages-alone");
    for name in [TEST_ID, SUPPORT] {
        let version = package_version(name);
        let crate_file = target
            .join("package")
            .join(format!("{name}-{version}.crate"));
        assert!(crate_file.is_file(), "{}", crate_file.display());
        let unpacked = alone.mkdir(name);
        let tar = Command::new("tar")
            .args([
                "xzf",
                &crate_file.display().to_string(),
                "--strip-components=1",
                "-C",
            ])
            .arg(&unpacked)
            .output()
            .unwrap();
        assert_ok("tar", &tar);
    }

    let own_target = alone.join("own-target").display().to_string();
    let tested = cargo(
        &alone.join(TEST_ID),
        &[
            "test",
            "--offline",
            "--features",
            "integration",
            "--target-dir",
            &own_target,
        ],
    );
    assert_ok("the unpacked spira-test-id tests", &tested);
    let built = cargo(
        &alone.join(SUPPORT),
        &["build", "--offline", "--target-dir", &own_target],
    );
    assert_ok("the unpacked spira-test-support builds alone", &built);

    let consumer = alone.mkdir("consumer");
    alone.mkdir("consumer/tests");
    std::fs::write(
        consumer.join("Cargo.toml"),
        manifest(
            "provider",
            &[
                (TEST_ID, "../spira-test-id"),
                (SUPPORT, "../spira-test-support"),
            ],
        ),
    )
    .unwrap();
    std::fs::write(consumer.join("tests/uses.rs"), CONSUMER_TEST).unwrap();
    let ran = cargo(
        &consumer,
        &[
            "test",
            "--offline",
            "--target-dir",
            &alone.join("consumer-target").display().to_string(),
            "--",
            "--nocapture",
            "--list",
        ],
    );
    assert_ok("the provider test lists", &ran);
    assert!(
        String::from_utf8_lossy(&ran.stdout)
            .contains("a_provider_test_uses_every_helper::t50dcg6: test"),
        "{}",
        String::from_utf8_lossy(&ran.stdout)
    );
    let ran = cargo(
        &consumer,
        &[
            "test",
            "--offline",
            "--target-dir",
            &alone.join("consumer-target").display().to_string(),
        ],
    );
    assert_ok("the provider test runs", &ran);
    assert!(
        String::from_utf8_lossy(&ran.stdout)
            .contains("a_provider_test_uses_every_helper::t50dcg6 ... ok"),
        "{}",
        String::from_utf8_lossy(&ran.stdout)
    );
}
