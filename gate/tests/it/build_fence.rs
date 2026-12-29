//! `spira/build-fence.sh` compiles with the jobs it was handed, and refuses by name with none.

use std::process::{Command, Output};

fn fence(handed: &[(&str, &str)]) -> Output {
    let t = testkit::TempDir::new("build-fence-jobs");
    let files = t.path().join("files");
    std::fs::write(&files, "M\tc/Cargo.toml\n").unwrap();
    let cargo = t.path().join("fake-cargo");
    testkit::write_exe(&cargo, "#!/bin/sh\necho \"cargo $*\" >&2\n");
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    Command::new("bash")
        .arg(home.join("build-fence.sh"))
        .env_clear()
        .env("PATH", testkit::script_path())
        .env("SPIRA_GATE_FILES", &files)
        .env("CARGO", &cargo)
        .env("CARGO_TARGET_DIR", t.path().join("target"))
        .envs(handed.iter().copied())
        .output()
        .unwrap()
}

#[test_id(tmmg65k)]
#[test]
fn the_build_fence_takes_the_handed_jobs_and_refuses_without_them() {
    for (name, jobs) in [("GATE_STEP_JOBS", "3"), ("CARGO_BUILD_JOBS", "5")] {
        let out = fence(&[(name, jobs)]);
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{said}");
        assert!(said.contains(&format!("cargo check -j {jobs} ")), "{said}");
    }
    let out = fence(&[]);
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{said}");
    assert!(
        said.contains("CARGO_BUILD_JOBS") && said.contains("was not handed over"),
        "{said}"
    );
    assert!(!said.contains("cargo check -j"), "{said}");
}
