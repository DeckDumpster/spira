//! `spira/build-tarball.sh --workspace`, run for real under `bash` with real `cargo` and `git`.
//! Exception to `law-a-unit-test-calls-no-binary`: the defect lives in the script's reading of
//! cargo's answer, and only running both shows it. Nothing is compiled; a stub stands in for the bin.

#[macro_use]
extern crate spira_test_id;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn fixture(dir: &testkit::TempDir) -> PathBuf {
    let ws = dir.join("ws");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::write(ws.join("Cargo.toml"), "[package]\nname = \"fx\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[[bin]]\nname = \"spira-config\"\npath = \"src/main.rs\"\n").unwrap();
    std::fs::write(ws.join("src/main.rs"), "fn main() {}\n").unwrap();
    let git = |args: &[&str]| {
        let st = Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(&ws)
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "fixture"]);
    ws
}

fn stub(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    testkit::write_exe(dir.join("spira-config"), "#!/bin/sh\nexit 0\n");
}

fn package(ws: &Path, out: &Path, target_dir: Option<&Path>) -> Output {
    let script = testkit::manifest_dir()
        .parent()
        .unwrap()
        .join("spira/build-tarball.sh");
    let mut c = Command::new("bash");
    c.arg(script)
        .args(["build", "--workspace"])
        .arg(ws)
        .arg("--output")
        .arg(out)
        .args(["--repo-name", "t"])
        .current_dir(ws);
    match target_dir {
        Some(d) => c.env("CARGO_TARGET_DIR", d),
        None => c.env_remove("CARGO_TARGET_DIR"),
    };
    c.output().unwrap()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test_id(tib8xuu)]
#[test]
fn a_workspace_built_into_a_separate_target_dir_is_packaged_from_it() {
    let dir = testkit::TempDir::new("bt-target");
    let ws = fixture(&dir);
    let elsewhere = dir.join("elsewhere");
    stub(&elsewhere.join("release"));
    let out = dir.join("out");
    let o = package(&ws, &out, Some(&elsewhere));
    assert!(o.status.success(), "{}", stderr(&o));
    let tarball = String::from_utf8_lossy(&o.stdout)
        .lines()
        .last()
        .unwrap()
        .trim()
        .to_string();
    let ex = dir.join("ex");
    std::fs::create_dir_all(&ex).unwrap();
    let tar = Command::new("tar")
        .args(["-xzf", &tarball, "-C"])
        .arg(&ex)
        .output()
        .unwrap();
    assert!(tar.status.success(), "{}", stderr(&tar));
    let bin = std::fs::read_dir(&ex)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("bin/spira-config");
    assert_eq!(std::fs::read_to_string(bin).unwrap(), "#!/bin/sh\nexit 0\n");
}

#[test_id(t5wphwm)]
#[test]
fn an_unset_target_dir_still_packages_from_the_workspace_target() {
    let dir = testkit::TempDir::new("bt-unset");
    let ws = fixture(&dir);
    stub(&ws.join("target/release"));
    let o = package(&ws, &dir.join("out"), None);
    assert!(o.status.success(), "{}", stderr(&o));
}

#[test_id(ts7127v)]
#[test]
fn a_missing_binary_names_cargos_target_directory() {
    let dir = testkit::TempDir::new("bt-missing");
    let ws = fixture(&dir);
    let elsewhere = dir.join("elsewhere");
    let o = package(&ws, &dir.join("out"), Some(&elsewhere));
    assert_eq!(o.status.code(), Some(1));
    let want = format!("{}/release/spira-config", elsewhere.display());
    assert!(stderr(&o).contains(&want), "{}", stderr(&o));
}
