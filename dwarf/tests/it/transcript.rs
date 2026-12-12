//! `dwarf transcript` through the binary: the run directory and id prefix come from the config.

use std::process::Command;

use testkit::TempDir;

#[test_id(t1qdnq3)]
#[test]
fn the_transcript_is_read_from_the_configured_run_directory_under_the_configured_prefix() {
    let d = TempDir::new("dwarf-transcript-config");
    let run = d.join("elsewhere");
    std::fs::create_dir_all(&run).unwrap();
    let said = |t: &str| {
        format!("{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"{t}\"}}]}}}}\n")
    };
    std::fs::write(
        run.join("zz-x.log"),
        format!(
            "=== spira attempt 1\n{}=== spira attempt 2\n{}",
            said("earlier"),
            said("current")
        ),
    )
    .unwrap();
    let toml = spira_config::process::fixture_toml(
        d.path(),
        &[
            ("SPIRA_RUN", run.to_str().unwrap()),
            ("SPIRA_ID_PREFIX", "zz"),
        ],
    );
    let out = Command::new(testkit::bin_exe("dwarf"))
        .env_clear()
        .env("SPIRA_TOML", &toml)
        .env(
            "SPIRA_HOME",
            spira_config::resolve::locate_home_for_process().unwrap(),
        )
        .args(["transcript", "--bead", "zz-x"])
        .output()
        .unwrap();
    assert_eq!(
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).as_ref()
        ),
        (Some(0), "  current\n"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
