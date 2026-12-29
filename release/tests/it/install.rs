//! The built `release install-tarball` over an installed release, with `SPIRA_TOML` unset so
//! that it names the config itself, and real `tar`: the only run that shows the program hands
//! that config to the install and prints what it kept.

use std::path::Path;
use std::process::Command;
use testkit::ClearedEnv as _;

use spira_config::writers::Writer;
use testkit::TempDir;

const NAME: &str = "spira-20260102T000000Z";
const MOVED: &str = "SPIRA_RUNTIME_BRAIN_DIRTY_SECS";
const KEPT: &str = "SPIRA_RUNTIME_CLAIM_COUNT_SECS";

fn ran(command: &mut Command) {
    let status = command.status().unwrap();
    assert!(status.success(), "{command:?}: {status}");
}

fn ship(conf_d: &Path, key: &str, from: u32, to: u32) {
    let path = conf_d.join(key);
    let text = std::fs::read_to_string(&path).unwrap();
    let shipped = format!("{key}:={from}}}");
    assert!(
        text.contains(&shipped),
        "{key} no longer ships {from}: {text}"
    );
    std::fs::write(path, text.replace(&shipped, &format!("{key}:={to}}}"))).unwrap();
}

#[test_id(tpsj9y3)]
#[test]
fn install_tarball_over_a_release_converges_the_config_it_located_and_prints_what_it_kept() {
    let dir = TempDir::new("install-converge");
    let source = testkit::manifest_dir().join("../spira");
    let releases = dir.join("releases");
    let old = releases.join("spira-20260101T000000Z/spira");
    let new = dir.join("stage").join(NAME).join("spira");
    for tree in [&old, &new] {
        std::fs::create_dir_all(tree).unwrap();
        for part in ["conf.d", "conf.toml.d", "runes"] {
            ran(Command::new("cp")
                .arg("-r")
                .arg(source.join(part))
                .arg(tree.join(part)));
        }
    }
    ship(&new.join("conf.d"), MOVED, 600, 700);
    ship(&new.join("conf.d"), KEPT, 60, 70);
    let tarball = dir.join(format!("{NAME}.tar.gz"));
    ran(Command::new("tar")
        .arg("-czf")
        .arg(&tarball)
        .arg("-C")
        .arg(dir.join("stage"))
        .arg(NAME));
    std::os::unix::fs::symlink("spira-20260101T000000Z", releases.join("current")).unwrap();

    let config = dir.join("xdg/spira").join(spira_config::FILE_NAME);
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::copy(source.join("testlib/complete.toml"), &config).unwrap();
    let set = |pairs: &[(&str, &str)], by| {
        spira_config::set_paths_in_file(&config, pairs, by).unwrap();
    };
    let releases_dir = releases.display().to_string();
    let run_dir = dir.join("run").display().to_string();
    set(
        &[
            ("spira.releases", &releases_dir),
            ("spira.run", &run_dir),
            ("spira.runtime_brain_dirty_secs", "600"),
        ],
        Writer::Program,
    );
    set(&[("spira.runtime_claim_count_secs", "5")], Writer::Operator);
    testkit::write_exe(dir.join("systemctl"), "#!/bin/sh\n");

    let out = Command::new(testkit::bin_exe("release"))
        .args(["install-tarball", "--skip-restart"])
        .arg(&tarball)
        .env_cleared()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", dir.join("home"))
        .env("XDG_CONFIG_HOME", dir.join("xdg"))
        .env("SPIRA_UNIT_DIR", dir.join("units"))
        .env("SPIRA_SYSTEMCTL", dir.join("systemctl"))
        .output()
        .unwrap();

    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{}: {said}", out.status);
    let after = spira_config::load(&config).unwrap();
    let value = |key: &str| spira_config::get_path(&after, key);
    assert_eq!(
        value("spira.runtime_brain_dirty_secs").as_deref(),
        Some("700"),
        "{said}"
    );
    assert_eq!(
        value("spira.runtime_claim_count_secs").as_deref(),
        Some("5")
    );
    let printed = String::from_utf8_lossy(&out.stdout);
    assert!(
        printed
            .lines()
            .any(|l| l.starts_with("release: ") && l.contains("spira.runtime_claim_count_secs = 5")),
        "{said}"
    );
}
