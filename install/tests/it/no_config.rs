// The real `spira-install`, launched before its config exists and with no terminal to answer on:
// nothing refuses it until the config phase asks for its answers.

use std::process::{Command, Stdio};

#[test_id(tjvqccr)]
#[test]
fn a_launch_with_no_config_reaches_the_config_phase() {
    let dir = testkit::TempDir::new("install-no-config");
    let (home, release) = (dir.join("home"), dir.join("release"));
    let spira = testkit::manifest_dir().join("../spira");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(release.join("spira")).unwrap();
    for entry in std::fs::read_dir(&spira).unwrap() {
        let name = entry.unwrap().file_name();
        std::os::unix::fs::symlink(spira.join(&name), release.join("spira").join(&name)).unwrap();
    }
    let config = dir.join("config.toml");

    let out = Command::new(testkit::bin_exe("spira-install"))
        .env_clear()
        .env("HOME", &home)
        .env(
            "PATH",
            format!("{}:{}", system_paths::USR_BIN, system_paths::BIN),
        )
        .env("SPIRA_TOML", &config)
        .env("SPIRA_RELEASE", &release)
        .stdin(Stdio::null())
        .output()
        .unwrap();

    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(said.contains("[phase -2: config]"), "{said}");
    assert!(said.contains("missing required input"), "{said}");
}
