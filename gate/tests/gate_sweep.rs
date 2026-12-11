//! `spira/gate-sweep.sh`'s batch-home sweep takes the running containers from the selected
//! backend (`testenv container running`) and removes no home when that listing fails.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[macro_use]
extern crate spira_test_id;

const OLD_HOME: &str = "spira-batch-stale";
const THREE_DAYS: u64 = 3 * 24 * 3600;

struct Rig {
    dir: testkit::TempDir,
}

impl Rig {
    fn new(testenv_script: &str) -> Rig {
        let dir = testkit::TempDir::new("gate-sweep");
        for d in ["bin", "homes", "run", "repo"] {
            std::fs::create_dir_all(dir.path().join(d)).unwrap();
        }
        testkit::git(&dir.path().join("repo"), &["init", "-q", "-b", "main"]);
        testkit::write_exe(dir.path().join("bin/testenv"), testenv_script);
        let rig = Rig { dir };
        rig.home(OLD_HOME);
        rig
    }

    fn home(&self, name: &str) -> PathBuf {
        let p = self.dir.path().join("homes").join(name);
        std::fs::create_dir_all(&p).unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(THREE_DAYS);
        std::fs::File::open(&p).unwrap().set_modified(old).unwrap();
        p
    }

    fn sweep(&self) -> String {
        let root = testkit::manifest_dir()
            .join("../spira")
            .canonicalize()
            .unwrap();
        let spira_config = testkit::bin_exe("spira-config");
        let path = [
            self.dir.path().join("bin").as_path(),
            spira_config.parent().unwrap(),
            Path::new(system_paths::BIN),
        ]
        .map(|p| p.display().to_string())
        .join(":");
        let o = Command::new("bash")
            .arg(root.join("gate-sweep.sh"))
            .arg(self.dir.path().join("repo"))
            .env_clear()
            .env("PATH", path)
            .env("HOME", self.dir.path())
            .env("SPIRA_RUN", self.dir.path().join("run"))
            .env("SPIRA_TOML", root.join("testlib/complete.toml"))
            .env(
                "SPIRA_BATCH_HOME_GLOB",
                self.dir.path().join("homes/spira-batch-*"),
            )
            .stdin(Stdio::null())
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stderr).into_owned()
    }

    fn present(&self, name: &str) -> bool {
        self.dir.path().join("homes").join(name).exists()
    }
}

#[test_id(tvmqjec)]
#[test]
fn a_backend_that_lists_no_container_lets_a_stale_home_go() {
    let rig = Rig::new("#!/bin/sh\nexit 0\n");
    rig.sweep();
    assert!(
        !rig.present(OLD_HOME),
        "the positive control: nothing runs, the home is stale"
    );
}

#[test_id(tj16a1c)]
#[test]
fn a_listing_that_fails_removes_no_batch_home_and_says_so() {
    let rig = Rig::new("#!/bin/sh\nexit 1\n");
    let said = rig.sweep();
    assert!(rig.present(OLD_HOME));
    assert!(
        said.contains("did not list its running containers"),
        "{said}"
    );
}

#[test_id(twbaauv)]
#[test]
fn a_home_whose_container_the_backend_lists_as_running_is_kept_and_the_listing_asked_is_the_testenv_verb(
) {
    let rig = Rig::new(&format!(
        "#!/bin/sh\n[ \"$*\" = \"container running\" ] || exit 2\necho {OLD_HOME}\n"
    ));
    rig.sweep();
    assert!(rig.present(OLD_HOME));
}
