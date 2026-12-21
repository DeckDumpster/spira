use std::path::{Path, PathBuf};
use std::process::Command;

/// Stands in for testenv, which needs a container runtime: it says what it was given and from
/// where, then answers with the verdict the fixture left in `verdict`.
const TESTENV: &str = "#!/bin/sh\necho \"testenv $* in $(pwd -P)\"\nread -r rc line < \"$(dirname \"$0\")/verdict\"\necho \"VERDICT $line\"\nexit \"$rc\"\n";

struct World {
    dir: testkit::TempDir,
    repo: PathBuf,
    toml: PathBuf,
}

impl World {
    /// A registered repository with a committed change, no test sandbox and no cargo workspace.
    fn new() -> World {
        let dir = testkit::TempDir::new("work-suite");
        let repo = dir.path().canonicalize().unwrap().join("house");
        std::fs::create_dir(&repo).unwrap();
        testkit::git(&repo, &["init", "-q", "-b", "spira/sp-x"]);
        testkit::git(&repo, &["commit", "-q", "--allow-empty", "-m", "change"]);
        let toml = spira_config::process::fixture_toml(dir.path(), &[]);
        let mut text = std::fs::read_to_string(&toml).unwrap();
        text.push_str(&format!(
            "\n[repo.house]\npath = \"{}\"\nmode = \"hold\"\nbase = \"spira/sp-x\"\n",
            repo.display()
        ));
        std::fs::write(&toml, text).unwrap();
        std::fs::create_dir(dir.path().join("bin")).unwrap();
        testkit::write_exe(dir.path().join("bin/testenv"), TESTENV);
        World { dir, repo, toml }
    }

    fn work(&self, verdict: &str, args: &[&str]) -> (Option<i32>, String) {
        let bin = self.dir.path().join("bin");
        std::fs::write(bin.join("verdict"), format!("{verdict}\n")).unwrap();
        let mut path = bin.into_os_string();
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap());
        let o = Command::new(testkit::bin_exe("work"))
            .arg("test")
            .args(args)
            .current_dir(&self.repo)
            .env_clear()
            .env("PATH", path)
            .env("SPIRA_HOME", spira_config::process::spira_home())
            .env("SPIRA_TOML", &self.toml)
            .env("SPIRA_WORK_BEAD_ID", "sp-x")
            .output()
            .unwrap();
        let said = [o.stdout, o.stderr].concat();
        (o.status.code(), String::from_utf8_lossy(&said).into_owned())
    }

    fn ran(&self, cwd: &Path) -> String {
        let head = testkit::git(&self.repo, &["rev-parse", "HEAD"]);
        format!("testenv {} house in {}", head.trim(), cwd.display())
    }
}

#[test_id(t2ds8wq)]
#[test]
fn a_registered_repository_with_no_sandbox_has_its_suite_run_and_only_green_passes() {
    let w = World::new();
    let (code, said) = w.work("0 GREEN ran=3", &[]);
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains(&w.ran(&w.repo)), "{said}");
    assert!(said.contains("VERDICT GREEN ran=3"), "{said}");
    assert!(!said.contains("uncommitted"), "{said}");

    std::fs::write(w.repo.join("new.txt"), "x").unwrap();
    let (code, said) = w.work("1 RED ran=3 red=1", &[]);
    assert_eq!(code, Some(1), "{said}");
    assert!(said.contains("NOT tested, uncommitted: new.txt"), "{said}");

    let (code, said) = w.work("2 FAULT rc=2 ran=0 reason=no-test-entry", &[]);
    assert_eq!(code, Some(2), "{said}");
    assert!(said.contains("declares no test suite"), "{said}");

    let (_, said) = w.work("0 GREEN ran=3", &["--confined"]);
    assert!(said.contains(&w.ran(&w.repo.join(".git"))), "{said}");
}

#[test_id(t6mf1zc)]
#[test]
fn narrowing_is_refused_for_a_repository_with_no_sandbox_and_nothing_runs() {
    let w = World::new();
    let (code, said) = w.work("0 GREEN ran=3", &["--test", "drill"]);
    assert_eq!(code, Some(work::REFUSED), "{said}");
    assert!(said.contains("cannot narrow to `--test drill`"), "{said}");
    assert!(!said.contains("VERDICT"), "{said}");

    let (code, said) = w.work("0 GREEN ran=3", &["--confined", "-p", "x"]);
    assert_eq!(code, Some(work::REFUSED), "{said}");
    assert!(!said.contains("VERDICT"), "{said}");
}
