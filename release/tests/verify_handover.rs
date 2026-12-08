//! `release verify` of another release, through the real binary: the target's own runs it.

#[macro_use]
extern crate spira_test_id;

use release::manifest::Manifest;
use std::process::Command;

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

#[test_id(tukeq2f)]
#[test]
fn verify_by_another_releases_binary_runs_the_targets_own_with_the_same_arguments() {
    let dir = testkit::TempDir::new("verify-handover");
    let releases = dir.join("releases");
    let rel = releases.join(SHA);
    std::fs::create_dir_all(rel.join("bin")).unwrap();
    testkit::write_exe(
        rel.join("bin/release"),
        "#!/bin/sh\necho \"target ran: $*\"\n",
    );
    let m = Manifest {
        commit: SHA.into(),
        built: None,
        repo: None,
        entries: Manifest::scan(&rel).unwrap(),
    };
    std::fs::write(rel.join("MANIFEST"), m.render()).unwrap();
    let spec = dir.join("layer.toml");
    std::fs::write(&spec, "[spira]\n").unwrap();

    let out = Command::new(testkit::bin_exe("release"))
        .env_clear()
        .env("SPIRA_TOML", &spec)
        .args(["verify", SHA, "--no-pre-activate", "--releases"])
        .arg(&releases)
        .output()
        .unwrap();

    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!(
            "target ran: verify {SHA} --no-pre-activate --releases {}\n",
            releases.display()
        ),
        "{err}"
    );
}
