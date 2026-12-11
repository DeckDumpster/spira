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
finish_pass() {
  cd "$EX/work"
  d=round-work/.runtime/spira/batch-results
  mkdir -p $d; echo ok > $d/a.result
  echo "runner said this" > round-runner.out
  echo "the pass log of $a_round" > round-pass.log
  echo "finished 0" > "$p/state"
}
echo "$verb $a_name $a_path $a_tag" >> "$EX/calls"
[ -n "$a_round" ] && echo "$verb $a_round" >> "$EX/pass-calls"
[ -e "$EX/down-at-$verb" ] && { echo "no route to the executor" >&2; exit 69; }
case $verb in
driver) [ -e "$EX/driver" ] || exit 1; cat "$EX/driver" ;;
image) if [ -e "$EX/images/$a_tag" ]; then echo present; else echo absent; fi ;;
prepare) mkdir -p "$EX/checkouts"; echo "$a_commit" > "$EX/checkouts/$a_name" ;;
run)
  cat > "$EX/job.json"
  cd "$EX/work" && pwd > ran-here
  echo "the pass log"
  d=round-work/.runtime/spira/batch-results
  mkdir -p $d; echo ok > $d/a.result
  echo "runner said this" > round-runner.out
  touch "$EX/running"
  # waits-on: the marker a fetch leaves while the run is on, or the stop marker; cap 600 tries
  if [ -e "$EX/hold-run" ]; then
    n=0; while [ ! -e "$EX/fetched-during-run" ] && [ ! -e "$EX/stopped" ] && [ $n -lt 600 ]; do n=$((n+1)); sleep 0.05; done
  fi
  rm -f "$EX/running" ;;
stop) touch "$EX/stopped"; [ -e "$EX/passes/$a_round/started" ] && echo stopped > "$EX/passes/$a_round/state" ;;
start)
  p="$EX/passes/$a_round"
  [ -e "$p/started" ] && exit 0
  mkdir -p "$p"; cat > "$p/job.json"; touch "$p/started"
  echo "$a_round" >> "$EX/suite-runs"
  echo running > "$p/state"
  [ -e "$EX/hold-pass" ] || finish_pass
  [ -e "$EX/start-reply-lost" ] && exit 69 ;;
status)
  p="$EX/passes/$a_round"
  [ -e "$p/started" ] || { echo unknown; exit 0; }
  [ "$(cat "$p/state")" = running ] && [ -e "$EX/finish-pass" ] && finish_pass
  cat "$p/state" ;;
ack)
  touch "$EX/acked-$a_round"
  rm -rf "$EX/passes/$a_round" "$EX/work/round-work" "$EX/work/round-runner.out" "$EX/work/round-pass.log" ;;
attr)
  [ -e "$EX/attr-exits-255" ] && exit 255
  cat > "$EX/attr-$a_name.json"
  d="$EX/work/attr-results/${a_name#attr-}"
  mkdir -p "$d"; echo ok > "$d/a.result" ;;
fetch)
  [ -e "$EX/running" ] && touch "$EX/fetched-during-run"
  src="$EX/work/$a_path"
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
            f.executor().join("work"),
            f.controller().join("bin"),
            f.executor().join("images"),
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        testkit::write_exe(
            f.controller().join("bin/podman"),
            &format!(
                "#!/bin/sh\necho \"$@\" >> {:?}\nexit 0\n",
                f.controller().join("podman-calls")
            ),
        );
        testkit::write_exe(
            f.adapter(),
            &ADAPTER
                .to_string()
                .replacen("EX=\"$1\"; shift", &format!("EX={:?}", f.executor()), 1),
        );
        f.install_driver(&installed_driver());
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

    fn forget_calls(&self) {
        let _ = std::fs::remove_file(self.executor().join("calls"));
    }

    fn install_driver(&self, report: &str) {
        std::fs::write(self.executor().join("driver"), report).unwrap();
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
        let path = format!(
            "{}:{}:/usr/bin:/bin",
            self.controller().join("bin").display(),
            testenv.parent().unwrap().display()
        );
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
        self.run_command(extra).output().unwrap()
    }

    fn run_command(&self, extra: &[&str]) -> Command {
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
        self.command(&args)
    }

    fn suite_invocations(&self) -> usize {
        std::fs::read_to_string(self.executor().join("suite-runs"))
            .map(|t| t.lines().count())
            .unwrap_or(0)
    }

    fn pass_calls(&self, verb: &str, pass: &str) -> usize {
        std::fs::read_to_string(self.executor().join("pass-calls"))
            .unwrap_or_default()
            .lines()
            .filter(|l| *l == format!("{verb} {pass}"))
            .count()
    }

    /// A pass held running on the executor, started by a controller that is then killed.
    fn dispatched_then_controller_killed(&self, pass: &str) {
        put(&self.executor(), "hold-pass");
        let mut child = self
            .run_command(&["--pass-id", pass])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        wait_for(&self.executor().join("suite-runs"));
        child.kill().unwrap();
        child.wait().unwrap();
    }
}

/// Waits for the marker `path` that the system under test leaves; the cap only bounds a hang.
fn wait_for(path: &Path) {
    // clock-safe: the marker is the signal; the count only caps a wait that would never end
    for _ in 0..1200 {
        if path.exists() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("{} never appeared", path.display());
}

fn installed_driver() -> String {
    let out = Command::new(testkit::bin_exe("round-vm"))
        .arg("driver")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", said(&out));
    String::from_utf8(out.stdout).unwrap()
}

fn contract_of(report: &str) -> String {
    report
        .lines()
        .find_map(|l| l.strip_prefix("contract="))
        .unwrap()
        .to_string()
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
    let ran = std::fs::read_to_string(f.executor().join("work/ran-here")).unwrap();
    assert_eq!(
        Path::new(ran.trim()),
        f.executor().join("work").canonicalize().unwrap()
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
    assert!(
        !f.controller().join("podman-calls").exists(),
        "the controller's container store was asked"
    );
}

#[test_id(tvqylf0)]
#[test]
fn a_repository_with_no_executor_asks_the_host_store_not_the_adapter() {
    let f = Fixture::new("exec-none");
    let out = f.image_check("unlisted");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "present",
        "{}",
        said(&out)
    );
    assert!(f.controller().join("podman-calls").exists());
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

#[test_id(tdso1x0)]
#[test]
fn results_are_fetched_while_the_pass_is_still_running() {
    let f = Fixture::new("exec-streaming");
    let tag = f.tag();
    put(&f.executor().join("images"), &tag);
    put(&f.executor(), "hold-run");
    let (tree, results) = (f.tree(), f.results());
    let out = f
        .command(&[
            "run",
            tree.to_str().unwrap(),
            "--round-repo",
            REPO,
            "--suites",
            "a",
            "--results-dir",
            results.to_str().unwrap(),
        ])
        .env("SPIRA_ROUND_VM_STREAM_SECS", "1")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    assert!(
        f.executor().join("fetched-during-run").exists(),
        "{}",
        f.calls()
    );
    assert!(results.join("a.result").is_file());
}

#[test_id(tvhjhi0)]
#[test]
fn a_signalled_run_stops_the_pass_on_the_executor() {
    let f = Fixture::new("exec-stop");
    let tag = f.tag();
    put(&f.executor().join("images"), &tag);
    put(&f.executor(), "hold-run");
    let (tree, results) = (f.tree(), f.results());
    let mut child = testkit::ChildGuard::spawn(&mut f.command(&[
        "run",
        tree.to_str().unwrap(),
        "--round-repo",
        REPO,
        "--suites",
        "a",
        "--results-dir",
        results.to_str().unwrap(),
    ]));
    testkit::polled("the pass starts on the executor", || {
        f.executor().join("running").exists().then_some(())
    });
    let sent = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
    testkit::polled("the executor is told to stop", || {
        f.executor().join("stopped").exists().then_some(())
    });
    child.kill();
    assert!(f.calls().contains("stop "), "{}", f.calls());
}

#[test_id(tml3emt)]
#[test]
fn an_executor_unreachable_at_prepare_ends_the_pass_before_it_runs() {
    let f = Fixture::new("exec-down-prepare");
    let tag = f.tag();
    put(&f.executor().join("images"), &tag);
    put(&f.executor(), "down-at-prepare");
    let out = f.run(&[]);
    assert_eq!(out.status.code(), Some(2), "{}", said(&out));
    assert!(
        said(&out).contains("is unreachable") && said(&out).contains(f.adapter().to_str().unwrap()),
        "{}",
        said(&out)
    );
    assert!(!f.calls().contains("\nrun "), "{}", f.calls());
}

#[test_id(t6urrze)]
#[test]
fn an_attribution_rerun_whose_adapter_exits_255_is_a_fault_not_a_verdict() {
    let f = Fixture::new("exec-attr-255");
    let tag = f.tag();
    put(&f.executor().join("images"), &tag);
    put(&f.executor(), "attr-exits-255");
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
    assert_eq!(done.trim(), "rc=2");
}

const OLD_CONTRACT: &str = "0000000000000000000000000000000000000000000000000000000000000000";

fn assert_nothing_started(f: &Fixture, out: &Output) {
    assert_eq!(out.status.code(), Some(2), "{}", said(out));
    for verb in ["image ", "prepare ", "run ", "fetch "] {
        assert!(
            !f.calls().lines().any(|l| l.starts_with(verb)),
            "{verb}: {}",
            f.calls()
        );
    }
    assert!(!f.executor().join("checkouts").exists());
    assert!(!f.results().join("runner.place").exists());
    assert!(!f.state().join("pool.json").exists());
}

#[test_id(tdr1ab2)]
#[test]
fn a_driver_whose_contract_lacks_the_binary_build_is_refused_before_anything_is_prepared_and_the_compatible_one_runs(
) {
    let f = Fixture::new("exec-driver-old");
    put(&f.executor().join("images"), &f.tag());
    f.forget_calls();
    f.install_driver(&format!("release=0.0.1-old\ncontract={OLD_CONTRACT}\n"));
    let out = f.run(&[]);
    assert_nothing_started(&f, &out);
    let text = said(&out);
    let required = contract_of(&installed_driver());
    for part in [
        f.adapter().to_str().unwrap(),
        "0.0.1-old",
        OLD_CONTRACT,
        &required,
        "install a round driver",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    f.install_driver(&installed_driver());
    let out = f.run(&[]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    assert!(f.results().join("a.result").is_file());
}

#[test_id(tdr2cd3)]
#[test]
fn a_driver_of_another_release_with_the_same_contract_is_accepted_and_recorded_with_the_pass() {
    let f = Fixture::new("exec-driver-release");
    put(&f.executor().join("images"), &f.tag());
    f.forget_calls();
    let contract = contract_of(&installed_driver());
    f.install_driver(&format!("release=99.1.0\ncontract={contract}\n"));
    let out = f.run(&[]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    let recorded = std::fs::read_to_string(f.results().join("runner.driver")).unwrap();
    assert_eq!(recorded, format!("release=99.1.0\ncontract={contract}\n"));
}

#[test_id(tdr3ef4)]
#[test]
fn a_driver_that_reports_no_contract_is_refused() {
    for (tag, report) in [("silent", None), ("partial", Some("release=1.0\n"))] {
        let f = Fixture::new(&format!("exec-driver-{tag}"));
        put(&f.executor().join("images"), &f.tag());
        f.forget_calls();
        match report {
            Some(r) => f.install_driver(r),
            None => std::fs::remove_file(f.executor().join("driver")).unwrap(),
        }
        let out = f.run(&[]);
        assert_nothing_started(&f, &out);
        assert!(
            said(&out).contains("DRIVER-INCOMPATIBLE")
                && said(&out).contains("install a round driver"),
            "{}",
            said(&out)
        );
    }
}

#[test_id(tdr4gh5)]
#[test]
fn an_executor_unreachable_at_the_driver_check_is_unreachable_not_incompatible() {
    let f = Fixture::new("exec-driver-down");
    put(&f.executor().join("images"), &f.tag());
    f.forget_calls();
    put(&f.executor(), "down-at-driver");
    let out = f.run(&[]);
    assert_nothing_started(&f, &out);
    assert!(
        said(&out).contains("is unreachable") && !said(&out).contains("DRIVER-INCOMPATIBLE"),
        "{}",
        said(&out)
    );
}

const PASS: &str = "round-7.p1";

fn ready(name: &str) -> Fixture {
    let f = Fixture::new(name);
    put(&f.executor().join("images"), &f.tag());
    f
}

#[test_id(t5kvc3a)]
#[test]
fn a_pass_that_finished_while_the_controller_was_gone_is_collected_and_the_suite_ran_once() {
    let f = ready("exec-recover-finished");
    f.dispatched_then_controller_killed(PASS);
    put(&f.executor(), "finish-pass");
    let out = f.run(&["--pass-id", PASS]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    assert_eq!(f.suite_invocations(), 1, "{}", f.calls());
    assert_eq!(f.pass_calls("start", PASS), 1);
    assert!(f.results().join("a.result").is_file(), "{}", said(&out));
    assert!(f.results().join("runner.out").is_file(), "{}", said(&out));
    assert!(
        said(&out).contains(&format!("the pass log of {PASS}")),
        "{}",
        said(&out)
    );
    let prepares = f
        .calls()
        .lines()
        .filter(|l| l.starts_with("prepare"))
        .count();
    assert_eq!(
        prepares,
        1,
        "the recovered pass was prepared again: {}",
        f.calls()
    );
}

#[test_id(th6jr6d)]
#[test]
fn a_pass_still_running_at_the_restart_is_attached_to_and_the_suite_ran_once() {
    let f = ready("exec-recover-running");
    f.dispatched_then_controller_killed(PASS);
    let mut child = f
        .run_command(&["--pass-id", PASS])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    wait_for_status_calls(&f, 2);
    put(&f.executor(), "finish-pass");
    assert_eq!(child.wait().unwrap().code(), Some(0));
    assert_eq!(f.suite_invocations(), 1);
    assert_eq!(f.pass_calls("start", PASS), 1);
    assert!(f.results().join("a.result").is_file());
}

fn wait_for_status_calls(f: &Fixture, n: usize) {
    // clock-safe: the adapter's call log is the signal; the count only caps a wait that would never end
    for _ in 0..1200 {
        if f.pass_calls("status", PASS) >= n {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("the restarted controller never asked for the pass's status");
}

#[test_id(tvjnf0b)]
#[test]
fn a_start_whose_reply_was_lost_is_not_started_again_and_the_pass_is_collected() {
    let f = ready("exec-recover-lost-reply");
    put(&f.executor(), "start-reply-lost");
    let out = f.run(&["--pass-id", PASS]);
    assert_eq!(out.status.code(), Some(2), "{}", said(&out));
    assert!(
        f.results().join("runner.unavailable").is_file(),
        "{}",
        said(&out)
    );
    std::fs::remove_file(f.executor().join("start-reply-lost")).unwrap();
    let out = f.run(&["--pass-id", PASS]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    assert_eq!(f.suite_invocations(), 1);
    assert!(f.results().join("a.result").is_file());
}

#[test_id(tbkmnfc)]
#[test]
fn an_unreachable_executor_gives_no_verdict_and_the_same_pass_is_collected_once_it_answers() {
    let f = ready("exec-recover-down");
    f.dispatched_then_controller_killed(PASS);
    put(&f.executor(), "finish-pass");
    put(&f.executor(), "down-at-driver");
    let out = f.run(&["--pass-id", PASS]);
    assert_eq!(out.status.code(), Some(2), "{}", said(&out));
    assert!(
        f.results().join("runner.unavailable").is_file(),
        "{}",
        said(&out)
    );
    assert!(!f.results().join("a.result").exists());
    std::fs::remove_file(f.executor().join("down-at-driver")).unwrap();
    let out = f.run(&["--pass-id", PASS]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    assert!(!f.results().join("runner.unavailable").exists());
    assert_eq!(f.suite_invocations(), 1);
    assert!(f.pass_calls("status", PASS) >= 1);
    assert_eq!(f.pass_calls("start", PASS), 1);
}

#[test_id(tm7paqp)]
#[test]
fn collecting_a_finished_pass_again_before_it_is_acknowledged_gives_the_same_single_result() {
    let f = ready("exec-recover-unacked");
    let first = f.run(&["--pass-id", PASS]);
    assert_eq!(first.status.code(), Some(0), "{}", said(&first));
    let kept = std::fs::read_to_string(f.results().join("a.result")).unwrap();
    std::fs::remove_dir_all(f.results()).unwrap();
    let again = f.run(&["--pass-id", PASS]);
    assert_eq!(again.status.code(), Some(0), "{}", said(&again));
    assert_eq!(
        std::fs::read_to_string(f.results().join("a.result")).unwrap(),
        kept
    );
    assert_eq!(f.suite_invocations(), 1);
    assert!(
        !f.executor().join(format!("acked-{PASS}")).exists(),
        "a pass is released only when the controller acknowledges it"
    );
}

#[test_id(t3gllys)]
#[test]
fn an_acknowledged_pass_leaves_nothing_kept_and_an_unreachable_release_is_made_when_it_answers() {
    let f = ready("exec-ack");
    let out = f.run(&["--pass-id", PASS]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    put(&f.executor(), "down-at-ack");
    let ack = |pass: &str| f.round_vm(&["end-pass", "--repo", REPO, "--pass", pass, "--ack"]);
    let out = ack(PASS);
    assert_eq!(
        out.status.code(),
        Some(0),
        "an owed release is not a failure: {}",
        said(&out)
    );
    assert!(f.executor().join(format!("passes/{PASS}")).exists());
    std::fs::remove_file(f.executor().join("down-at-ack")).unwrap();
    let out = ack("another");
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    assert!(
        f.executor().join(format!("acked-{PASS}")).exists(),
        "{}",
        f.calls()
    );
    assert!(!f.executor().join(format!("passes/{PASS}")).exists());
    assert!(!f.executor().join("work/round-work").exists());
}

#[test_id(td6dtkb)]
#[test]
fn ending_a_running_pass_stops_it_and_leaves_no_kept_results_on_the_executor() {
    let f = ready("exec-end-running");
    f.dispatched_then_controller_killed(PASS);
    let out = f.round_vm(&["end-pass", "--repo", REPO, "--pass", PASS]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    assert!(f.executor().join("stopped").exists());
    assert!(f.executor().join(format!("acked-{PASS}")).exists());
    assert!(!f.executor().join(format!("passes/{PASS}")).exists());
}

#[test_id(t8giuq8)]
#[test]
fn a_pass_the_controller_ended_with_a_signal_is_left_running_on_the_executor() {
    let f = ready("exec-signal");
    put(&f.executor(), "hold-pass");
    let mut child = f
        .run_command(&["--pass-id", PASS])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    wait_for(&f.executor().join("suite-runs"));
    // SAFETY: signals a child this test spawned
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    child.wait().unwrap();
    assert!(!f.executor().join("stopped").exists(), "{}", f.calls());
    assert_eq!(f.pass_calls("stop", PASS), 0);
}
