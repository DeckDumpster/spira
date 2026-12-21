use std::path::Path;
use std::process::{Command, Output};

const OLD_WRAPPER: &str = r#"use std::process::Command;
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    match Command::new(&a[0]).args(&a[1..]).status() {
        Ok(s) => std::process::exit(s.code().unwrap_or(1)),
        Err(_) => { eprintln!("stall-capture: cannot run {}", a[0]); std::process::exit(127) }
    }
}
"#;

const NEW_WRAPPER: &str = r#"use std::process::Command;
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let n = a.iter().take(2).filter(|w| w.parse::<u64>().is_ok()).count();
    let a = &a[n..];
    match Command::new(&a[0]).args(&a[1..]).status() {
        Ok(s) => std::process::exit(s.code().unwrap_or(1)),
        Err(_) => { eprintln!("stall-capture: cannot run {}", a[0]); std::process::exit(127) }
    }
}
"#;

fn write(repo: &Path, rel: &str, body: &str) {
    let path = repo.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

/// A workspace on branch `work` holding `branch_wrapper`; `local/main` is a commit ahead of it,
/// holding `landing_wrapper`.
fn fixture(
    dir: &testkit::TempDir,
    branch_wrapper: &str,
    landing_wrapper: &str,
) -> std::path::PathBuf {
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    testkit::git(&repo, &["init", "-q", "-b", "work"]);
    write(
        &repo,
        "Cargo.toml",
        "[workspace]\nresolver = \"2\"\nmembers = [\"wrap\", \"tiny\", \"plain\"]\n",
    );
    write(
        &repo,
        "wrap/Cargo.toml",
        "[package]\nname = \"wrap\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[features]\nintegration = []\n[package.metadata.spira]\ntest-wrapper = true\n[[bin]]\nname = \"stall-capture\"\npath = \"src/main.rs\"\n",
    );
    write(&repo, "wrap/src/main.rs", branch_wrapper);
    write(
        &repo,
        "tiny/Cargo.toml",
        "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[features]\nintegration = []\n",
    );
    write(&repo, "tiny/src/lib.rs", "#[test]\nfn it_runs() {}\n");
    write(
        &repo,
        "plain/Cargo.toml",
        "[package]\nname = \"plain\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write(&repo, "plain/src/lib.rs", "#[test]\nfn plain_runs() {}\n");
    write(&repo, ".gitignore", "target\n");
    write(
        &repo,
        "tools/test-sandbox/runner",
        "#!/bin/sh\nshift\nexec \"$@\"\n",
    );
    testkit::write_exe(
        repo.join("tools/test-sandbox/runner"),
        "#!/bin/sh\nshift\nexec \"$@\"\n",
    );
    testkit::git(&repo, &["add", "-A"]);
    testkit::git(&repo, &["commit", "-q", "-m", "fixture"]);
    testkit::git(&repo, &["branch", "local/main"]);
    testkit::git(&repo, &["checkout", "-q", "local/main"]);
    write(&repo, "wrap/src/main.rs", landing_wrapper);
    write(&repo, "landing.txt", "landed\n");
    testkit::git(&repo, &["add", "-A"]);
    testkit::git(&repo, &["commit", "-q", "-m", "landing"]);
    testkit::git(&repo, &["checkout", "-q", "work"]);
    repo
}

fn work_test(dir: &testkit::TempDir, repo: &Path) -> Output {
    work_test_of(dir, repo, &["tiny"])
}

fn work_test_of(dir: &testkit::TempDir, repo: &Path, packages: &[&str]) -> Output {
    let home = testkit::manifest_dir().join("../spira");
    let complete = home.join("testlib/complete.toml");
    let mut c = Command::new(testkit::bin_exe("work"));
    c.arg("test")
        .args(packages.iter().flat_map(|p| ["-p", p]))
        .current_dir(repo)
        .env_clear()
        .env("SPIRA_HOME", home)
        .env("SPIRA_TOML", complete)
        .env("RUSTC_WRAPPER", "")
        .env("CARGO_TARGET_DIR", dir.path().join("target"));
    for k in [
        "PATH",
        "HOME",
        "CARGO_HOME",
        "RUSTUP_HOME",
        "RUSTUP_TOOLCHAIN",
    ] {
        if let Some(v) = std::env::var_os(k) {
            c.env(k, v);
        }
    }
    c.output().unwrap()
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

#[test_id(t3mh3ap)]
#[test]
fn a_branch_whose_wrapper_takes_no_deadline_is_told_to_merge_and_after_the_merge_tests_run() {
    let dir = testkit::TempDir::new("work-test-wrapper-old");
    let repo = fixture(&dir, OLD_WRAPPER, NEW_WRAPPER);
    let refused = work_test(&dir, &repo);
    let out = text(&refused);
    assert_eq!(refused.status.code(), Some(work::REFUSED), "{out}");
    let lines: Vec<&str> = out
        .lines()
        .filter(|l| l.contains("git merge local/main"))
        .collect();
    assert_eq!(lines.len(), 1, "{out}");
    assert!(!out.contains("cannot run 5"), "{out}");
    assert!(
        !out.contains("PASS") && !out.contains("FAIL"),
        "no test ran: {out}"
    );

    testkit::git(&repo, &["merge", "-q", "local/main"]);
    let ran = work_test(&dir, &repo);
    let out = text(&ran);
    assert_eq!(ran.status.code(), Some(0), "{out}");
    assert!(out.contains("it_runs"), "{out}");
}

#[test_id(tlxlcda)]
#[test]
fn a_branch_behind_the_landing_ref_with_a_wrapper_that_takes_the_deadline_runs_its_tests() {
    let dir = testkit::TempDir::new("work-test-wrapper-new");
    let repo = fixture(&dir, NEW_WRAPPER, NEW_WRAPPER);
    let ran = work_test(&dir, &repo);
    let out = text(&ran);
    assert_eq!(ran.status.code(), Some(0), "{out}");
    assert!(out.contains("it_runs"), "{out}");
    assert!(!out.contains("git merge"), "{out}");
}

#[test_id(tjfjt3z)]
#[test]
fn the_integration_feature_is_asked_for_only_when_a_selected_package_declares_it() {
    let dir = testkit::TempDir::new("work-test-no-integration");
    let repo = fixture(&dir, NEW_WRAPPER, NEW_WRAPPER);
    let test_line = |out: &str| {
        out.lines()
            .find(|l| l.contains(" nextest run "))
            .unwrap_or_else(|| panic!("no test command: {out}"))
            .to_string()
    };

    let ran = work_test_of(&dir, &repo, &["plain"]);
    let out = text(&ran);
    assert_eq!(ran.status.code(), Some(0), "{out}");
    assert!(out.contains("plain_runs"), "{out}");
    assert!(!test_line(&out).contains("--features"), "{out}");

    let ran = work_test_of(&dir, &repo, &["plain", "tiny"]);
    let out = text(&ran);
    assert_eq!(ran.status.code(), Some(0), "{out}");
    assert!(
        out.contains("plain_runs") && out.contains("it_runs"),
        "{out}"
    );
    assert!(test_line(&out).contains("--features integration"), "{out}");
}
