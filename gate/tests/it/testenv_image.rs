//! `gate fence-run testenv-image` with the real gate and the shipped step, against a `testenv`
//! that stands in for the image host: it holds no image and records every build asked of it.

use std::path::PathBuf;
use std::process::{Command, Stdio};

struct Rig {
    dir: testkit::TempDir,
}

impl Rig {
    fn new() -> Rig {
        let dir = testkit::TempDir::new("gate-testenv-image");
        let root = dir.path();
        for d in ["release/bin", "release/spira", "repo/spira", "tmp"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let registry = testkit::manifest_dir().join("../spira/conf.d");
        std::os::unix::fs::symlink(registry, root.join("release/spira/conf.d")).unwrap();
        std::os::unix::fs::symlink(testkit::bin_exe("gate"), root.join("release/bin/gate"))
            .unwrap();
        testkit::write_exe(
            root.join("release/bin/testenv"),
            &format!(
                "#!{}\ncase \"$*\" in *--no-build*) exit {} ;; esac\necho build >>'{}'\n",
                system_paths::BIN_SH,
                spira_config::recipe::IMAGE_ABSENT_RC,
                root.join("builds").display()
            ),
        );
        let repo = root.join("repo");
        testkit::git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(
            repo.join("gate.steps"),
            "step bash spira/testenv-image.sh --base \"$SPIRA_GATE_BASE\"\n",
        )
        .unwrap();
        std::fs::copy(
            testkit::manifest_dir().join("../spira/testenv-image.sh"),
            repo.join("spira/testenv-image.sh"),
        )
        .unwrap();
        testkit::git(&repo, &["add", "."]);
        testkit::git(&repo, &["commit", "-q", "-m", "base"]);
        testkit::git(&repo, &["checkout", "-q", "-b", "work"]);
        std::fs::write(repo.join("spira/deps.toml"), "changed\n").unwrap();
        testkit::git(&repo, &["add", "."]);
        testkit::git(&repo, &["commit", "-q", "-m", "tip"]);
        Rig { dir }
    }

    fn fence_run(&self, extra: &[&str]) -> (Option<i32>, String) {
        let root = self.dir.path();
        let toml: PathBuf = testkit::manifest_dir().join("../spira/testlib/complete.toml");
        let out = Command::new(testkit::bin_exe("gate"))
            .args(["fence-run", "testenv-image", "--repo"])
            .arg(root.join("repo"))
            .args(["--tip", "work", "--base", "main"])
            .args(extra)
            .env_clear()
            .env("PATH", system_paths::SYSTEM_PATH_MIN)
            .env("HOME", root)
            .env("TMPDIR", root.join("tmp"))
            .env("SPIRA_RELEASE", root.join("release"))
            .env("SPIRA_TOML", toml)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.code(), said)
    }

    fn builds(&self) -> usize {
        std::fs::read_to_string(self.dir.path().join("builds")).map_or(0, |s| s.lines().count())
    }
}

#[test_id(tmivez3)]
#[test]
fn work_checks_fence_run_defers_a_cold_image_build_to_the_round_and_starts_none() {
    let rig = Rig::new();
    let (rc, said) = rig.fence_run(&["--left-to-gate"]);
    assert_eq!(rc, Some(0), "{said}");
    assert_eq!(rig.builds(), 0, "{said}");
    assert!(said.contains("deferred to the round"), "{said}");
    assert!(
        said.contains("fence: testenv-image checked 1 image ("),
        "{said}"
    );
}

#[test_id(tphbjmb)]
#[test]
fn a_fence_run_without_left_to_gate_still_builds_the_absent_image() {
    let rig = Rig::new();
    let (rc, said) = rig.fence_run(&[]);
    assert_eq!(rc, Some(0), "{said}");
    assert_eq!(rig.builds(), 1, "{said}");
}
