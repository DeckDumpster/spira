//! `spira/pre-activate.sh`'s registry check judges `spira-runtime` in the environment its unit's
//! `EnvironmentFile=` gives it, whatever the caller's shell exports.

#[macro_use]
extern crate spira_test_id;

use std::process::Command;

const SECRET: &str = "wJalrXUtnFEMI-secret-value-0042";
const UNIT: &str = "[Service]\nEnvironmentFile=-%h/.config/lc-backup.env\n";
const CALLER: &[(&str, &str)] = &[
    ("AWS_ACCESS_KEY_ID", "AKIAEXAMPLE"),
    ("AWS_SECRET_ACCESS_KEY", SECRET),
    ("AWS_DEFAULT_REGION", "us-west-2"),
];

/// The script's whole output when run from a caller exporting `caller_env`, with `file` as the
/// unit's `lc-backup.env` (none when `None`).
fn registry_run(file: Option<&str>, caller_env: &[(&str, &str)]) -> String {
    registry_run_unit(UNIT, file, caller_env)
}

fn registry_run_unit(unit: &str, file: Option<&str>, caller_env: &[(&str, &str)]) -> String {
    let dir = testkit::TempDir::new("pre-activate-unit-env");
    let (rel, home) = (dir.join("rel"), dir.join("home"));
    std::fs::create_dir_all(rel.join("bin")).unwrap();
    std::fs::create_dir_all(rel.join("systemd")).unwrap();
    std::fs::create_dir_all(home.join(".config")).unwrap();
    std::fs::write(rel.join("systemd/spira-runtime.service"), unit).unwrap();
    std::os::unix::fs::symlink(
        testkit::bin_exe("spira-runtime"),
        rel.join("bin/spira-runtime"),
    )
    .unwrap();
    let spira_home = spira_config::process::fixture_home();
    std::os::unix::fs::symlink(&spira_home, rel.join("spira")).unwrap();
    if let Some(text) = file {
        std::fs::write(home.join(".config/lc-backup.env"), text).unwrap();
    }
    let toml = spira_config::process::fixture_toml(
        dir.path(),
        &[
            ("SPIRA_LC_SOCKET", "fixture/run/lc.sock"),
            ("SPIRA_LC_BACKUP_URL", "s3://b/p/"),
        ],
    );
    let script = testkit::manifest_dir()
        .parent()
        .unwrap()
        .join("spira/pre-activate.sh");
    let mut cmd = Command::new("bash");
    cmd.env_clear()
        .arg(&script)
        .arg(&rel)
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", dir.join("nobin").display()),
        )
        .env("HOME", &home)
        .env("SPIRA_TOML", &toml)
        .env("SPIRA_HOME", &spira_home)
        .env("SPIRA_STORE_CHECK_TIMEOUT", "1");
    for (k, v) in caller_env {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn keys(secret: &str) -> String {
    format!("AWS_ACCESS_KEY_ID=AKIAEXAMPLE\nAWS_SECRET_ACCESS_KEY={secret}\nAWS_DEFAULT_REGION=us-west-2\n")
}

#[test_id(tg4k2mw)]
#[test]
fn credentials_only_in_the_units_file_pass_the_registry_check() {
    let said = registry_run(Some(&keys(SECRET)), &[]);
    assert!(said.contains("pre-activate: ok   registry"), "{said}");
    assert!(!said.contains(SECRET), "{said}");
}

#[test_id(tn8c5vx)]
#[test]
fn credentials_only_in_the_callers_shell_fail_the_registry_check_naming_the_file() {
    let said = registry_run(None, CALLER);
    let line = said
        .lines()
        .find(|l| l.contains("FAIL registry"))
        .unwrap_or_else(|| panic!("registry passed: {said}"));
    assert!(
        line.contains("AWS_ACCESS_KEY_ID") && line.contains("lc-backup.env"),
        "{said}"
    );
    assert!(!said.contains(SECRET), "{said}");
}

fn registry_line(said: &str) -> &str {
    said.lines()
        .find(|l| l.contains("FAIL registry"))
        .unwrap_or_else(|| panic!("registry passed: {said}"))
}

#[test_id(tz3m9ru)]
#[test]
fn a_unit_file_without_the_key_fails_even_when_the_caller_exports_it() {
    let said = registry_run(Some("AWS_DEFAULT_REGION=us-west-2\n"), CALLER);
    let line = registry_line(&said);
    assert!(
        line.contains("AWS_ACCESS_KEY_ID") && line.contains("lc-backup.env"),
        "{said}"
    );
    assert!(!said.contains(SECRET), "{said}");
}

#[test_id(tk5w8dn)]
#[test]
fn a_later_environment_file_of_the_unit_supplies_the_key() {
    let unit = "[Service]\nEnvironmentFile=-%h/.config/none.env\nEnvironmentFile=-%h/.config/lc-backup.env\n";
    let said = registry_run_unit(unit, Some(&keys(SECRET)), &[]);
    assert!(said.contains("pre-activate: ok   registry"), "{said}");
}

#[test_id(tb2h6vc)]
#[test]
fn a_required_environment_file_that_is_missing_fails_naming_it() {
    let said = registry_run_unit(
        "[Service]\nEnvironmentFile=%h/.config/lc-backup.env\n",
        None,
        &[],
    );
    assert!(registry_line(&said).contains("lc-backup.env"), "{said}");
}

#[test_id(tj9y4pq)]
#[test]
fn an_environment_file_that_is_not_a_readable_file_fails_naming_it() {
    let unit = "[Service]\nEnvironmentFile=%h/.config\n";
    let said = registry_run_unit(unit, None, &[]);
    assert!(registry_line(&said).contains("cannot be read"), "{said}");
}
