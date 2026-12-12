//! The entry of a profiled pass run by bash against a synthetic runtime client: what it refuses
//! before any check, and what a check can reach when it runs.

use std::path::PathBuf;
use std::process::{Command, Output};

use spira_config::check_policy::CheckPolicy;

pub const IMAGE: &str =
    "img@sha256:1111111111111111111111111111111111111111111111111111111111111111";

/// Answers `pull`, `info` and `image inspect` from marker files and runs a `run`'s argv natively in the
/// directory mounted at `/work`.
const FAKE_CLIENT: &str = r#"#!/bin/sh
[ "$1" = -H ] && shift 2
case $1 in
  pull) exit 0 ;;
  rm) [ -e "$HOME/rm-fails" ] && { echo "cannot remove: daemon busy" >&2; exit 1; }
      echo "$*" >> "$HOME/removals"
      for id; do :; done; rm -f "$HOME/container-$id"; exit 0 ;;
  info)
    case $3 in
      *Rootless*) [ -e "$HOME/rootful" ] && echo false || echo true ;;
      *) [ -e "$HOME/rootful" ] && echo '[name=seccomp]' || echo '[name=rootless]' ;;
    esac
    exit 0 ;;
  image) [ -e "$HOME/no-image" ] && { echo "no such image" >&2; exit 1; }; exit 0 ;;
esac
echo "$@" >> "$HOME/runs"
shift
: > "$HOME/container-c$$"
while [ $# -gt 0 ]; do
  case $1 in
    --cidfile) echo "c$$" > "$2"; shift 2 ;;
    --rm|--pull=*|--http-proxy=*) shift ;;
    -v) case $2 in *:/work:Z) tree=${2%:/work:Z} ;; esac; shift 2 ;;
    --*|-w|-e) shift 2 ;;
    *) break ;;
  esac
done
shift
cd "$tree" || exit 125
"$@"; rc=$?
rm -f "$HOME/container-c$$"
exit $rc
"#;

pub struct Pass {
    home: testkit::TempDir,
}

impl Pass {
    pub fn new(tag: &str) -> Pass {
        let home = testkit::TempDir::new(tag);
        let p = Pass { home };
        std::fs::create_dir_all(p.results()).unwrap();
        std::fs::create_dir_all(p.path("bin")).unwrap();
        testkit::write_exe(p.path("bin/podman"), FAKE_CLIENT);
        testkit::write_exe(p.path("bin/docker"), FAKE_CLIENT);
        testkit::git(&p.tree(), &["init", "-q"]);
        std::fs::write(p.tree().join("committed"), "yes").unwrap();
        testkit::git(&p.tree(), &["add", "committed"]);
        testkit::git(&p.tree(), &["commit", "-qm", "tree"]);
        p
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.home.path().join(rel)
    }
    fn tree(&self) -> PathBuf {
        self.path("round-work")
    }
    fn results(&self) -> PathBuf {
        self.tree().join(".runtime/spira/batch-results")
    }

    fn run(&self, backend: &str, script: &str) -> Output {
        let check = serde_json::to_string(script).unwrap();
        let policy = CheckPolicy::parse(
            "r",
            &format!(
                "isolation = \"offline\"\n[[check]]\nname = \"fast\"\nargv = [\"true\"]\nimage = \"{IMAGE}\"\n[[round_check]]\nname = \"slow\"\nargv = [\"sh\", \"-c\", {check}]\nimage = \"{IMAGE}\"\ntimeout = 60\n"
            ),
        )
        .unwrap();
        self.bash(backend, &round_vm::policy_run::entry(&policy.round_run()))
    }

    pub fn bash(&self, backend: &str, entry: &str) -> Output {
        Command::new("bash")
            .args(["-c", entry])
            .current_dir(self.tree())
            .env_clear()
            .env("HOME", self.home.path())
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("bin").display()),
            )
            .env("SPIRA_CONTAINER_BACKEND", backend)
            .env("SPIRA_DOCKER_HOST", "unix:///synthetic")
            .env("pids_limit", "100")
            .output()
            .unwrap()
    }

    pub fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.path(rel)).unwrap_or_default()
    }

    pub fn result(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.results().join(name)).ok()
    }
}

pub fn said(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn assert_refused(p: &Pass, o: &Output, cause: &str) {
    let why = p.result("isolation.refused").unwrap_or_default();
    assert!(why.contains(cause), "{why} / {}", said(o));
    assert_eq!(o.status.code(), Some(3), "{}", said(o));
    assert_eq!(p.read("runs"), "", "a check ran");
    assert!(p.result("check.slow.result").is_none());
    assert!(round_vm::policy_run::refusal(&p.results()).is_some_and(|r| r.contains("no check ran")));
}

#[test_id(ty04b2p)]
#[test]
fn an_absent_image_or_a_rootful_runtime_runs_no_check_and_names_the_cause() {
    for backend in ["podman", "docker"] {
        for (marker, cause) in [("no-image", "never pulls"), ("rootful", "rootless")] {
            let p = Pass::new("isolation-refused");
            std::fs::write(p.path(marker), "").unwrap();
            let o = p.run(backend, "true");
            assert_refused(&p, &o, cause);
        }
    }
}

#[test_id(tjn0yug)]
#[test]
fn a_profiled_check_writes_its_own_copy_and_reaches_neither_the_clone_nor_the_results() {
    for backend in ["podman", "docker"] {
        let p = Pass::new("isolation-copy");
        let o = p.run(
            backend,
            "cat committed && echo mine > own && ! echo x > .runtime/spira/batch-results/x",
        );
        assert!(o.status.success(), "{}", said(&o));
        assert!(p
            .result("check.slow.result")
            .is_some_and(|r| r.starts_with("ok ")));
        assert!(p
            .result("check.slow.out")
            .is_some_and(|r| r.starts_with("yes")));
        assert!(!p.tree().join("own").exists(), "the clone was written");
        assert!(p.result("x").is_none(), "the results were written");
        assert!(!p.path("round-isolated").exists(), "the copy is removed");
        assert!(
            p.read("runs").contains("--network none"),
            "{}",
            p.read("runs")
        );
    }
}

#[test_id(tm5m5nb)]
#[test]
fn a_check_that_changes_a_committed_file_leaves_the_clone_as_it_was() {
    let p = Pass::new("isolation-clone");
    let before = std::fs::read_to_string(p.tree().join("committed")).unwrap();
    let o = p.run("podman", "echo changed > committed");
    assert!(o.status.success(), "{}", said(&o));
    assert_eq!(
        std::fs::read_to_string(p.tree().join("committed")).unwrap(),
        before
    );
}
