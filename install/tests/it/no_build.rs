// The real `spira-install` against a release of stubs that record being run. An install runs the
// programs its release carries, on a host that may have no `make` and no Rust toolchain.

use std::process::Command;

#[test_id(tpnnzxg)]
#[test]
fn an_install_reaches_the_database_phase_without_building_anything() {
    let dir = testkit::TempDir::new("install-no-build");
    let (home, release, log) = (dir.join("home"), dir.join("release"), dir.join("ran"));
    let stubs = home.join(".local/bin");
    for d in [&stubs, &release.join("bin"), &release.join("spira")] {
        std::fs::create_dir_all(d).unwrap();
    }
    let record = |name: &str| format!("#!/bin/sh\necho {name} >>'{}'\n", log.display());
    for (path, name) in [
        (release.join("bin/doctor"), "doctor"),
        (release.join("bin/make"), "make"),
        (release.join("bin/cargo"), "cargo"),
        (release.join("spira/build.sh"), "build.sh"),
    ] {
        testkit::write_exe(path, &record(name));
    }
    for (name, says) in [
        ("duckdb", ""),
        ("inotifywait", ""),
        ("sccache", "WebDAV: true"),
    ] {
        testkit::write_exe(stubs.join(name), &format!("#!/bin/sh\necho '{says}'\n"));
    }
    // A database inside a git checkout is refused, which ends the run before anything serves.
    std::fs::create_dir_all(dir.join("checkout/.git")).unwrap();
    let spira = testkit::manifest_dir().join("../spira");
    for entry in std::fs::read_dir(&spira).unwrap() {
        let name = entry.unwrap().file_name();
        let to = release.join("spira").join(&name);
        if !to.exists() {
            std::os::unix::fs::symlink(spira.join(&name), to).unwrap();
        }
    }
    let path = |p: &str| dir.join(p).display().to_string();
    let config = testkit::config_fixture::fixture(
        &spira,
        dir.path(),
        &[
            ("SPIRA_RUN", &path("run")),
            ("SPIRA_DB", &path("checkout/db")),
            ("SPIRA_DOLT_DATA", &path("dolt")),
        ],
    );

    let out = Command::new(testkit::bin_exe("spira-install"))
        .env_clear()
        .env("HOME", &home)
        .env(
            "PATH",
            format!("{}:{}", system_paths::USR_BIN, system_paths::BIN),
        )
        .env("SPIRA_TOML", &config)
        .env("SPIRA_RELEASE", &release)
        // The conflict checks read this host's own processes and ports.
        .env("SPIRA_INSTALL_CONFLICT_CONSIDERED", "1")
        .env("SPIRA_LC_PASSWORD_FILE", dir.join("lc-password"))
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .output()
        .unwrap();

    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(said.contains("[phase 3: database]"), "{said}");
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "doctor\n", "{said}");
}
