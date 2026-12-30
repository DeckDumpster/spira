//! `tools/test-sandbox/runner` under a HOME that is not where the pinned environment is.

use std::process::Command;

use spira_test_id::test_id;

// --print-args: a real entry needs a user namespace this test may already be inside.
#[test_id(tbx4k9w)]
#[test]
fn a_pinned_program_on_the_handed_path_is_found_under_a_home_that_has_none() {
    let t = testkit::TempDir::new("runner-handed-env");
    let home = t.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let bin = t.path().join("host/.local/lib/spira-env/bin");
    std::fs::create_dir_all(&bin).unwrap();
    testkit::write_exe(bin.join("pinned-program"), "#!/bin/sh\n");

    let out = Command::new(testkit::manifest_dir().join("../tools/test-sandbox/runner"))
        .args(["--print-args", "--around", "env"])
        .env_clear()
        .env("HOME", &home)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let printed = String::from_utf8_lossy(&out.stdout).into_owned();
    let lines: Vec<&str> = printed.lines().collect();
    let path = lines
        .windows(3)
        .find(|w| w[0] == "--setenv" && w[1] == "PATH")
        .map(|w| w[2])
        .expect("a PATH is handed in");
    assert!(
        path.split(':')
            .any(|d| std::path::Path::new(d).join("pinned-program").is_file()),
        "{path}"
    );
    let env = bin.parent().unwrap().display().to_string();
    assert!(
        lines
            .windows(3)
            .any(|w| w == ["--ro-bind", env.as_str(), env.as_str()]),
        "{printed}"
    );
}
