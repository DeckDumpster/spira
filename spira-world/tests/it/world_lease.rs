//! `world start` under an active-installation lease it cannot take leaves the world stopped.

use std::process::Command;

use testkit::TempDir;

#[test_id(tw4n9ye)]
#[test]
fn a_refused_start_leaves_the_halt_stamp_and_the_scheduler_as_they_were() {
    let d = TempDir::new("world-lease");
    let at = |p: &str| d.path().join(p).display().to_string();
    std::fs::create_dir_all(d.path().join("run")).unwrap();
    std::fs::write(d.path().join("run/world.halted"), "seed").unwrap();
    std::fs::create_dir_all(d.path().join("release/bin")).unwrap();
    testkit::write_exe(d.path().join("release/bin/doctor"), "#!/bin/sh\nexit 0\n");
    let scheduler =
        std::os::unix::net::UnixListener::bind(d.path().join("scheduler.sock")).unwrap();
    scheduler.set_nonblocking(true).unwrap();
    let toml = spira_config::process::fixture_toml(
        d.path(),
        &[
            ("SPIRA_WORKSPACES", &d.path().display().to_string()),
            ("SPIRA_RUN", &at("run")),
            ("SPIRA_LC_SOCKET", &at("lc.sock")),
            ("SPIRA_RUNTIME_SOCKET", &at("scheduler.sock")),
            ("SPIRA_LEASE_URL", "s3://b/lease/active.json"),
        ],
    );
    for args in [&["start"][..], &["start", "--if-held"]] {
        let out = Command::new(testkit::bin_exe("world"))
            .args(args)
            .env("SPIRA_TOML", &toml)
            .env("SPIRA_RELEASE", d.path().join("release"))
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {said}");
        assert!(said.contains("active-installation lease"), "{said}");
        assert_eq!(
            std::fs::read(d.path().join("run/world.halted")).unwrap(),
            b"seed"
        );
        assert!(scheduler.accept().is_err(), "the scheduler was not asked");
    }
}
