//! The built `release` on a host that leaves a REQUIRED setting empty: the host's fault, said
//! with its own exit, and gone once the setting is filled.

use std::process::{Command, Output};
use testkit::ClearedEnv as _;
use testkit::TempDir;

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

#[test_id(tkj4o6a)]
#[test]
fn verify_exits_host_fault_for_an_empty_required_setting_and_host_settings_names_it() {
    let dir = TempDir::new("release-host-settings");
    let releases = dir.join("releases");
    let tree = releases.join(SHA);
    let rows = tree.join("spira/conf.d");
    std::fs::create_dir_all(&rows).unwrap();
    let source = testkit::manifest_dir().join("../spira/conf.d");
    // One required key, and one with a default for the release's completed delta to add.
    for key in ["SPIRA_REAPLOG", "SPIRA_ACCOUNT_AVG_SAMPLES"] {
        std::fs::copy(source.join(key), rows.join(key)).unwrap();
    }
    let config = dir.join(spira_config::FILE_NAME);
    let release = |args: &[&std::ffi::OsStr]| -> Output {
        Command::new(testkit::bin_exe("release"))
            .args(args)
            .arg("--releases")
            .arg(&releases)
            .env_cleared()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", dir.join("home"))
            .env("SPIRA_TOML", &config)
            .output()
            .unwrap()
    };

    std::fs::write(&config, "[spira]\nreaplog = \"\"\n").unwrap();
    let out = release(&["verify".as_ref(), SHA.as_ref()]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(i32::from(release::HOST_FAULT_EXIT)),
        "{err}"
    );
    assert!(err.contains("spira.reaplog"), "{err}");

    let listed = release(&["host-settings".as_ref(), tree.as_os_str()]);
    let said = String::from_utf8_lossy(&listed.stdout);
    assert!(
        listed.status.success() && said.contains("spira.reaplog"),
        "{said}"
    );

    std::fs::write(&config, "[spira]\nreaplog = \"/srv/x/reap.log\"\n").unwrap();
    let filled = release(&["host-settings".as_ref(), tree.as_os_str()]);
    assert!(filled.status.success());
    assert_eq!(String::from_utf8_lossy(&filled.stdout).trim(), "");
}

#[test_id(tkj4o6l)]
#[test]
fn build_exits_host_fault_for_a_required_setting_the_host_leaves_empty_or_unset() {
    let dir = TempDir::new("release-host-build");
    let repo = dir.join("repo");
    let releases = dir.join("releases");
    let rows = repo.join("spira/conf.d");
    let in_force = releases.join("current/spira/conf.d");
    std::fs::create_dir_all(&rows).unwrap();
    std::fs::create_dir_all(&in_force).unwrap();
    let source = testkit::manifest_dir().join("../spira/conf.d");
    let defaulted = "SPIRA_ACCOUNT_AVG_SAMPLES";
    for key in ["SPIRA_REAPLOG", defaulted] {
        std::fs::copy(source.join(key), rows.join(key)).unwrap();
    }
    // The release in force does not declare the required key: it is new with this commit.
    std::fs::copy(source.join(defaulted), in_force.join(defaulted)).unwrap();
    testkit::git(&repo, &["init", "-q", "-b", "main"]);
    testkit::git(&repo, &["add", "-A"]);
    testkit::git(
        &repo,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "-qm",
            "c",
        ],
    );
    let head = testkit::git(&repo, &["rev-parse", "HEAD"]);
    let config = dir.join(spira_config::FILE_NAME);
    let build = |layer: &str| {
        std::fs::write(&config, layer).unwrap();
        Command::new(testkit::bin_exe("release"))
            .args(["build", head.trim(), "--repo"])
            .arg(&repo)
            .arg("--releases")
            .arg(&releases)
            .env_cleared()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", dir.join("home"))
            .env("SPIRA_TOML", &config)
            .output()
            .unwrap()
    };
    let host = Some(i32::from(release::HOST_FAULT_EXIT));
    for layer in ["[spira]\nreaplog = \"\"\n", "[spira]\n"] {
        let out = build(layer);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), host, "{layer}: {err}");
        assert!(err.contains("spira.reaplog"), "{err}");
    }
    let filled = build("[spira]\nreaplog = \"/srv/x/reap.log\"\n");
    assert_ne!(filled.status.code(), host);
}
