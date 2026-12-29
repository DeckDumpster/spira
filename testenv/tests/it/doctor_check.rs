//! The image build's completeness check, run over environments planted on disk.

use spira_test_id::test_id;
use std::path::Path;
use std::process::Command;

fn check(root: &Path) -> (bool, String) {
    let script = testkit::manifest_dir().join("../spira/testenv/doctor-check.sh");
    // bash is found on the test's own PATH; the script runs on the planted one.
    let out = Command::new("bash")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .args(["-c", r#"PATH="$1" exec "$BASH" "${@:2}""#, "bash"])
        .arg(root.join("path"))
        .arg(script)
        .arg("--root")
        .arg(root)
        .arg(root.join("env"))
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

fn link(target: &Path, at: &Path) {
    std::os::unix::fs::symlink(target, at).unwrap();
}

#[test_id(tnlln7e)]
#[test]
fn every_program_of_the_environment_must_be_what_its_name_runs() {
    let dir = testkit::TempDir::new("doctor-check");
    let (env, path) = (dir.mkdir("env"), dir.mkdir("path"));
    let pam = dir.mkdir("etc/pam.d");

    let (ok, said) = check(dir.path());
    assert!(!ok && said.contains("holds no program"), "{said}");

    testkit::write_exe(env.join("tool"), "#!/bin/sh\n");
    testkit::write_exe(env.join("login"), "#!/bin/sh\n");
    let (ok, said) = check(dir.path());
    assert!(!ok && said.contains("tool — not on PATH"), "{said}");

    testkit::write_exe(path.join("tool"), "#!/bin/sh\n");
    testkit::write_exe(path.join("login"), "#!/bin/sh\n");
    std::fs::write(pam.join("login"), "").unwrap();
    let (ok, said) = check(dir.path());
    assert!(!ok && said.contains("tool — PATH runs"), "{said}");
    assert!(
        !said.contains("login —"),
        "PAM's stays the system's: {said}"
    );

    std::fs::remove_file(path.join("tool")).unwrap();
    link(&env.join("tool"), &path.join("tool"));
    let (ok, said) = check(dir.path());
    assert!(ok, "{said}");
}
