//! The built `round-vm` against a synthetic round executor: a shell adapter whose "remote host" is
//! a directory of its own, apart from the controller's.

#[macro_use]
extern crate spira_test_id;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const REPO: &str = "spira";

const ADAPTER: &str = r#"#!/bin/sh
EX="$1"; shift
verb=$1; shift
while [ $# -gt 0 ]; do
  case $1 in --*) eval "a_$(echo "${1#--}" | tr - _)=\$2"; shift 2 ;; *) shift ;; esac
done
echo "$verb $a_name $a_path $a_tag" >> "$EX/calls"
[ -e "$EX/down-at-$verb" ] && { echo "no route to the executor" >&2; exit 69; }
case $verb in
image) if [ -e "$EX/images/$a_tag" ]; then echo present; else echo absent; fi ;;
prepare) mkdir -p "$EX/checkouts"; echo "$a_commit" > "$EX/checkouts/$a_name" ;;
run)
  cat > "$EX/job.json"
  cd "$EX/home" && pwd > ran-here
  echo "the pass log"
  d=round-work/.runtime/spira/batch-results
  mkdir -p $d; echo ok > $d/a.result
  echo "runner said this" > round-runner.out ;;
attr)
  cat > "$EX/attr-$a_name.json"
  d="$EX/home/attr-results/${a_name#attr-}"
  mkdir -p "$d"; echo ok > "$d/a.result" ;;
fetch)
  src="$EX/home/$a_path"
  [ -e "$src" ] || exit 66
  case $a_path in */) cp -r "$src". "$a_into/" ;; *) cp "$src" "$a_into/" ;; esac ;;
esac
exit 0
"#;

struct Fixture {
    dir: testkit::TempDir,
}

impl Fixture {
    fn new(tag: &str) -> Fixture {
        let dir = testkit::TempDir::new(tag);
        let f = Fixture { dir };
        let root = testkit::manifest_dir().join("..");
        let tree = f.tree();
        std::fs::create_dir_all(&tree).unwrap();
        testkit::git(&tree, &["init", "-q"]);
        for rel in [
            "testenv/src/container.rs",
            "spira-config/src/recipe.rs",
            "spira/testenv/Containerfile",
            "spira/deps.toml",
            "rust-toolchain.toml",
        ] {
            let to = tree.join(rel);
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::copy(root.join(rel), to).unwrap();
        }
        testkit::git(&tree, &["add", "-A"]);
        testkit::git(&tree, &["commit", "-qm", "tree"]);
        for d in [
            f.executor(),
            f.executor().join("home"),
            f.controller(),
            f.executor().join("images"),
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        testkit::write_exe(
            f.adapter(),
            &format!("{ADAPTER}").replacen(
                "EX=\"$1\"; shift",
                &format!("EX={:?}", f.executor()),
                1,
            ),
        );
        let (run, state) = (f.dir.path().join("run"), f.state());
        let config = testkit::config_fixture::fixture(
            &root.join("spira"),
            f.dir.path(),
            &[
                ("SPIRA_RUN", run.to_str().unwrap()),
                ("SPIRA_ROUND_VM_STATE_DIR", state.to_str().unwrap()),
                (
                    "SPIRA_REPO_MAP",
                    f.dir.path().join("repos").to_str().unwrap(),
                ),
            ],
        );
        let out = Command::new(testkit::bin_exe("spira-config"))
            .args(["set", "repo.spira.round_executor"])
            .arg(f.adapter())
            .arg(&config)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", said(&out));
        f
    }

    fn tree(&self) -> PathBuf {
        self.dir.path().join("tree")
    }
    fn executor(&self) -> PathBuf {
        self.dir.path().join("executor")
    }
    fn controller(&self) -> PathBuf {
        self.dir.path().join("controller")
    }
    fn adapter(&self) -> PathBuf {
        self.dir.path().join("adapter")
    }
    fn state(&self) -> PathBuf {
        self.dir.path().join("state")
    }
    fn results(&self) -> PathBuf {
        self.dir.path().join("results")
    }
    fn calls(&self) -> String {
        std::fs::read_to_string(self.executor().join("calls")).unwrap_or_default()
    }

    fn round_vm(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn command(&self, args: &[&str]) -> Command {
        let testenv = testkit::bin_exe("testenv");
        let path = format!("{}:/usr/bin:/bin", testenv.parent().unwrap().display());
        let mut c = Command::new(testkit::bin_exe("round-vm"));
        c.args(args)
            .env_clear()
            .env("HOME", self.dir.path())
            .env("PATH", path)
            .env("TMPDIR", self.dir.path())
            .env("SPIRA_HOME", testkit::manifest_dir().join("../spira"))
            .env("SPIRA_TOML", self.dir.path().join("config.toml"));
        c
    }

    fn image_check(&self, repo: &str) -> Output {
        let tree = self.tree();
        self.round_vm(&[
            "image-check",
            "--repo",
            repo,
            "--tree",
            tree.to_str().unwrap(),
            "--rev",
            "HEAD",
        ])
    }

    fn tag(&self) -> String {
        let said = String::from_utf8_lossy(&self.image_check(REPO).stdout).into_owned();
        said.split_whitespace()
            .nth(1)
            .expect("an absent answer names the tag")
            .to_string()
    }

    fn run(&self, extra: &[&str]) -> Output {
        let (tree, results) = (self.tree(), self.results());
        let mut args = vec![
            "run",
            tree.to_str().unwrap(),
            "--round-repo",
            REPO,
            "--suites",
            "a",
            "--results-dir",
            results.to_str().unwrap(),
        ];
        args.extend_from_slice(extra);
        self.round_vm(&args)
    }
}

fn said(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn put(dir: &Path, name: &str) {
    std::fs::write(dir.join(name), "").unwrap();
}

#[test_id(tpigpj5)]
#[test]
fn an_image_only_the_executor_holds_is_present_and_the_pass_runs_and_returns_there() {
    let f = Fixture::new("exec-present");
    let tag = f.tag();
    put(&f.executor().join("images"), &tag);
    let out = f.image_check(REPO);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "present",
        "{}",
        said(&out)
    );
    let out = f.run(&[]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    let ran = std::fs::read_to_string(f.executor().join("home/ran-here")).unwrap();
    assert_eq!(
        Path::new(ran.trim()),
        f.executor().join("home").canonicalize().unwrap()
    );
    assert!(f.results().join("a.result").is_file(), "{}", said(&out));
    assert!(f.results().join("runner.out").is_file(), "{}", said(&out));
    let place = std::fs::read_to_string(f.results().join("runner.place")).unwrap();
    assert!(
        place.starts_with("place=executor\n") && place.contains(f.adapter().to_str().unwrap()),
        "{place}"
    );
    assert!(!f.state().join("host-round.lock").exists() && !f.state().join("pool.json").exists());
}

#[test_id(ty96t93)]
#[test]
fn an_image_only_the_controller_holds_is_absent_naming_the_tag_and_the_executor() {
    let f = Fixture::new("exec-absent");
    let tag = f.tag();
    put(&f.controller(), &tag);
    std::fs::create_dir_all(f.controller().join("images")).unwrap();
    put(&f.controller().join("images"), &tag);
    let out = f.image_check(REPO);
    let line = String::from_utf8_lossy(&out.stdout).trim().to_string();
    assert_eq!(
        line,
        format!("absent {tag} executor={}", f.adapter().display()),
        "{}",
        said(&out)
    );
    let out = f.run(&[]);
    assert_eq!(out.status.code(), Some(3), "{}", said(&out));
    assert!(
        said(&out).contains("IMAGE-ABSENT") && said(&out).contains(&tag),
        "{}",
        said(&out)
    );
    assert!(!f.calls().contains("\nrun "), "{}", f.calls());
}

#[test_id(tvqylf0)]
#[test]
fn a_repository_with_no_executor_asks_the_host_store_not_the_adapter() {
    let f = Fixture::new("exec-none");
    let out = f.image_check("unlisted");
    assert!(
        String::from_utf8_lossy(&out.stdout).starts_with("absent "),
        "{}",
        said(&out)
    );
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("executor="),
        "{}",
        said(&out)
    );
    assert_eq!(f.calls(), "");
}

#[test_id(tb4r0pr)]
#[test]
fn an_unreachable_executor_is_named_and_the_image_check_cannot_be_read() {
    let f = Fixture::new("exec-down-image");
    put(&f.executor(), "down-at-image");
    let out = f.image_check(REPO);
    assert_eq!(out.status.code(), Some(2), "{}", said(&out));
    let said = said(&out);
    assert!(
        said.contains("unreachable") && said.contains(f.adapter().to_str().unwrap()),
        "{said}"
    );
}

#[test_id(tded72o)]
#[test]
fn a_pass_the_executor_cannot_reach_ends_with_no_verdict_and_takes_no_slot_or_vm() {
    let f = Fixture::new("exec-down-run");
    let tag = f.tag();
    put(&f.executor().join("images"), &tag);
    put(&f.executor(), "down-at-run");
    let out = f.run(&[]);
    assert_eq!(out.status.code(), Some(2), "{}", said(&out));
    assert!(
        said(&out).contains("is unreachable") && said(&out).contains(f.adapter().to_str().unwrap()),
        "{}",
        said(&out)
    );
    assert!(
        !f.state().join("host-round.lock").exists(),
        "a host slot was taken"
    );
    assert!(
        !f.state().join("pool.json").exists(),
        "the pool was touched"
    );
}

#[test_id(tgn97we)]
#[test]
fn pinning_a_repository_with_an_executor_to_the_host_is_refused_naming_both() {
    let f = Fixture::new("exec-pin");
    let out = f.run(&["--place", "host"]);
    assert_eq!(out.status.code(), Some(2), "{}", said(&out));
    let said = said(&out);
    assert!(
        said.contains("--place host") && said.contains("round_executor"),
        "{said}"
    );
    assert!(!f.executor().join("calls").exists());
}

#[test_id(ttpgcj0)]
#[test]
fn an_attribution_rerun_for_the_repository_runs_through_the_adapter() {
    let f = Fixture::new("exec-attr");
    let tag = f.tag();
    put(&f.executor().join("images"), &tag);
    let spool = f.dir.path().join("spool");
    for d in ["req", "res"] {
        std::fs::create_dir_all(spool.join(d)).unwrap();
    }
    let branch = testkit::git(&f.tree(), &["rev-parse", "HEAD"]);
    std::fs::write(
        spool.join("req/j1.req"),
        format!("branch={branch}\nsuites=a\nbuild=artifacts\n"),
    )
    .unwrap();
    let (tree, results) = (f.tree(), f.results());
    let mut child = testkit::ChildGuard::spawn(&mut f.command(&[
        "run",
        tree.to_str().unwrap(),
        "--round-repo",
        REPO,
        "--results-dir",
        results.to_str().unwrap(),
        "--attr-spool",
        spool.to_str().unwrap(),
        "--no-corpus",
    ]));
    let done = testkit::polled("the rerun finishes", || {
        std::fs::read_to_string(spool.join("res/j1.done")).ok()
    });
    put(&spool, "close");
    child.kill();
    assert_eq!(done.trim(), "rc=0");
    let body = std::fs::read_to_string(f.executor().join("attr-attr-j1.json")).unwrap();
    assert!(
        body.contains("\"suites\":\"a\"") && body.contains("artifacts"),
        "{body}"
    );
    assert!(f.calls().contains("prepare attr-j1"), "{}", f.calls());
}
