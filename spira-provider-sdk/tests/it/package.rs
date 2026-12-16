//! The package a provider builds against, built from nothing but the package file.

use std::path::{Path, PathBuf};
use std::process::Command;

use spira_provider_sdk::env_names;

const SDK: &str = "spira-provider-sdk";

fn workspace_root() -> PathBuf {
    testkit::manifest_dir()
        .parent()
        .expect("the crate sits in the workspace")
        .to_path_buf()
}

fn cargo(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("cargo")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("cargo runs")
}

fn assert_ok(what: &str, out: &std::process::Output) {
    assert!(
        out.status.success(),
        "{what}: {}\n{}",
        out.status,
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

#[test_id(twxlfpd)]
#[test]
fn the_package_names_no_workspace_crate_and_spira_config_names_ten() {
    assert_eq!(workspace_dependencies(SDK), Vec::<String>::new());
    let config = workspace_dependencies("spira-config");
    for crate_ in [
        "nonwork-pure",
        "round-codes",
        "system-paths",
        "unit-model",
        "workspace-members",
        "testkit",
        "spira-otel",
        "ports",
        "tsd",
        "lifecycle",
    ] {
        assert!(config.iter().any(|n| n == crate_), "{crate_} in {config:?}");
    }
}

const CONSUMER: &str = r#"
use spira_provider_sdk::{bounded, compile_clock, env_names, ids, paths, tally, test_id, toolkit};

fn main() {
    let (status, started) = tally::counting(|| {
        bounded::bounded_for("sleep", "0.05").arg("5").status().unwrap()
    });
    assert_eq!(status.code(), Some(bounded::EXIT_DEADLINE));
    assert_eq!(started.get("sleep"), Some(&1), "{started:?}");
    assert!(tally::started() >= 1);

    let marks = std::path::PathBuf::from(std::env::var(env_names::COMPILE_MARKS).unwrap());
    assert!(!compile_clock::compiling(&marks));
    let mark = compile_clock::begin(&marks).unwrap();
    assert!(compile_clock::compiling(&marks));
    drop(mark);
    assert!(!compile_clock::compiling(&marks));
    assert!(!compile_clock::COMPILED_SECS_FILE.is_empty());

    assert!(toolkit::MODEL_BINS.contains(&"work"));
    assert_eq!(toolkit::MODEL_BIN_DIR, "model-bin");
    assert!(env_names::ALL.contains(&env_names::RELEASE));
    assert!(paths::PROC.starts_with('/'));
    assert!(ids::valid_id_prefix("sp") && !ids::valid_id_prefix("sp-x"));
    let _ = ids::current_uid();
    assert!(test_id::check_id("t7k3m9q").is_ok() && test_id::check_id("x").is_err());
    println!("provider ok");
}
"#;

#[test_id(tum3x0l)]
#[test]
fn a_program_builds_against_the_unpacked_package_alone_and_uses_every_group() {
    let target = testkit::TempDir::new("sdk-target");
    let packed = cargo(
        &workspace_root(),
        &[
            "package",
            "-p",
            SDK,
            "--offline",
            "--allow-dirty",
            "--no-verify",
            "--target-dir",
            &target.display().to_string(),
        ],
    );
    assert_ok("cargo package", &packed);
    let version = env!("CARGO_PKG_VERSION");
    let crate_file = target
        .join("package")
        .join(format!("{SDK}-{version}.crate"));
    assert!(crate_file.is_file(), "{}", crate_file.display());

    let alone = testkit::TempDir::new("sdk-alone");
    let unpacked = alone.mkdir("unpacked");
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

    let own = cargo(
        &unpacked,
        &[
            "build",
            "--offline",
            "--target-dir",
            &alone.join("own-target").display().to_string(),
        ],
    );
    assert_ok("the unpacked package builds alone", &own);

    let consumer = alone.mkdir("consumer/src");
    let consumer = consumer.parent().unwrap().to_path_buf();
    std::fs::write(
        consumer.join("Cargo.toml"),
        format!(
            "[package]\nname = \"provider\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[workspace]\n\n[dependencies]\n{SDK} = {{ path = \"../unpacked\" }}\n"
        ),
    )
    .unwrap();
    std::fs::write(consumer.join("src/main.rs"), CONSUMER).unwrap();
    let marks = alone.mkdir("marks");
    let ran = Command::new("cargo")
        .current_dir(&consumer)
        .args(["run", "--offline", "--target-dir"])
        .arg(alone.join("consumer-target"))
        .env(env_names::COMPILE_MARKS, &marks)
        .output()
        .unwrap();
    assert_ok("the provider program", &ran);
    assert!(String::from_utf8_lossy(&ran.stdout).contains("provider ok"));
}
