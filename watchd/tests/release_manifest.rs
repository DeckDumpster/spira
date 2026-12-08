//! Which manifest `watchd` reads when the config names the active release's own copy: the one
//! shipped with the release `watchd` runs from, so verifying a candidate judges the candidate.

#[macro_use]
extern crate spira_test_id;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Fx {
    tmp: testkit::TempDir,
}

impl Fx {
    /// An active release whose manifest this `watchd` cannot parse, and a candidate beside it.
    fn new() -> Fx {
        let fx = Fx {
            tmp: testkit::TempDir::new("watchd-release-manifest"),
        };
        for sub in ["releases/old/spira", "cand/spira", "run"] {
            std::fs::create_dir_all(fx.at(sub)).unwrap();
        }
        std::os::unix::fs::symlink("old", fx.at("releases/current")).unwrap();
        std::fs::write(
            fx.at("releases/old/spira/watchers"),
            "active-row|extern|@SPIRA_RETIRED_KEY@/x.sh\n",
        )
        .unwrap();
        let shipped = testkit::manifest_dir()
            .parent()
            .unwrap()
            .join("spira/conf.d");
        std::os::unix::fs::symlink(shipped, fx.at("cand/spira/conf.d")).unwrap();
        std::fs::write(fx.at("cand/spira/conf.sh"), "").unwrap();
        std::fs::write(
            fx.at("cand/spira/watchers"),
            "candidate-row|extern|@SPIRA_HOME@/x.sh\n",
        )
        .unwrap();
        fx
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.tmp.path().join(rel)
    }

    fn manifest(&self, watchers: &Path) -> (Option<i32>, String, String) {
        let s = |rel: &str| self.at(rel).display().to_string();
        let toml = spira_config::process::fixture_toml(
            self.tmp.path(),
            &[
                ("SPIRA_RUN", &s("run")),
                ("SPIRA_RELEASES", &s("releases")),
                ("SPIRA_RELEASE", &s("releases/current")),
                ("SPIRA_WATCHERS", &watchers.display().to_string()),
                ("SPIRA_WATCHERS_OVERLAY", &s("no-overlay")),
            ],
        );
        let o = Command::new(testkit::bin_exe("watchd"))
            .arg("manifest")
            .env_clear()
            .env("HOME", self.tmp.path())
            .env("SPIRA_TOML", toml)
            .env("SPIRA_RELEASE", self.at("cand"))
            .env("SPIRA_HOME", self.at("cand/spira"))
            .output()
            .unwrap();
        (
            o.status.code(),
            String::from_utf8_lossy(&o.stdout).into(),
            String::from_utf8_lossy(&o.stderr).into(),
        )
    }
}

#[test_id(t5vsbyh)]
#[test]
fn a_candidate_reads_its_own_manifest_where_the_config_names_the_active_releases_copy() {
    let fx = Fx::new();
    let (code, out, err) = fx.manifest(&fx.at("releases/current/spira/watchers"));
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains("candidate-row"), "{out}");
    assert!(!out.contains("active-row"), "{out}");
}

#[test_id(tbw9mb3)]
#[test]
fn an_operators_own_manifest_is_read_where_the_config_names_it() {
    let fx = Fx::new();
    std::fs::write(
        fx.at("operator.watchers"),
        "operator-row|extern|/bin/true\n",
    )
    .unwrap();
    let (code, out, err) = fx.manifest(&fx.at("operator.watchers"));
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains("operator-row"), "{out}");
    assert!(!out.contains("candidate-row"), "{out}");
}
