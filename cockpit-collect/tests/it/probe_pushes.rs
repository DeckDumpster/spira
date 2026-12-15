//! The `probe` verb pushes the readings the alert rules judge.

use spira_otel::metrics::fixture::Capture;
use spira_test_id::test_id;
use testkit::lc_store::LcStore;

#[test_id(tpeb4oq)]
#[test]
fn the_unsent_and_duplicate_ref_probes_push_their_readings() {
    let capture = Capture::start();
    let dir = testkit::TempDir::new("probe-pushes");
    let repos = dir.join("repos");
    std::fs::write(&repos, "").unwrap();
    // A release of the lifecycle program and the bead-content seam, which needs no content database.
    let release = dir.join("release");
    std::fs::create_dir_all(release.join("bin")).unwrap();
    testkit::write_exe(release.join("bin/bdsim"), "#!/bin/sh\necho '[]'\n");
    std::os::unix::fs::symlink(testkit::bin_exe("spira-lc"), release.join("bin/spira-lc")).unwrap();
    let store = LcStore::serving_with(
        "probe-pushes-store",
        &[
            ("SPIRA_REPO_MAP", &repos.display().to_string()),
            ("SPIRA_METRICS_ENDPOINT", &capture.addr),
        ],
    );
    for (probe, series) in [
        (
            "unsent",
            &[
                "spira_unsent_oldest_at",
                "spira_closed_stranded_oldest_at",
                "spira_batched_stranded",
                "spira_unadopted_refs",
                "spira_orphan_work",
            ][..],
        ),
        ("dup_refs", &["spira_duplicate_refs"][..]),
    ] {
        let out = std::process::Command::new(testkit::bin_exe("cockpit-collect"))
            .args(["probe", probe])
            .env_clear()
            .env("SPIRA_HOME", spira_config::process::fixture_home())
            .env("SPIRA_TOML", store.toml())
            .env("SPIRA_RELEASE", &release)
            .env("SPIRA_BDJSON_FIXTURE", dir.join("none.json"))
            .output()
            .unwrap();
        let pushed = capture.samples(0);
        for name in series {
            assert!(
                pushed.iter().any(|s| s.name == *name),
                "{probe}: {name} not pushed; {pushed:?}\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}
