//! The built `round-vm` against a synthetic round executor: a shell adapter whose "remote host" is
//! a directory of its own, apart from the controller's.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use testkit::ClearedEnv as _;

const REPO: &str = "spira";

const ADAPTER: &str = r#"#!/bin/sh
EX="$1"; shift
verb=$1; shift
while [ $# -gt 0 ]; do
  case $1 in --*) eval "a_$(echo "${1#--}" | tr - _)=\$2"; shift 2 ;; *) shift ;; esac
done
run_entry() {
  entry=$(jq -r '.ci_entry // empty' < "$1")
  [ -n "$entry" ] || return 0
  mkdir -p "$EX/bin" "$EX/work/round-work/.runtime/spira/batch-results"
  printf '%s\n' "$entry" > "$EX/entry.sh"
  # A process group of its own, which `stop` can end.
  ( cd "$EX/work/round-work" && HOME="$EX/work" PATH="$EX/bin:$([ -e "$EX/no-round-vm" ] || echo @ROUND_VM_DIR@):@PATH@" SPIRA_CONTAINER_BACKEND=podman pids_limit=100 exec setsid bash "$EX/entry.sh" ) >> "$EX/entry.out" 2>&1 &
  echo $! > "$EX/entry.pgid"
  wait $!
  rc=$?
  rm -f "$EX/entry.pgid"
  r="$EX/work/round-work/.runtime/spira/batch-results"
  if [ $rc -eq 0 ]; then st=ok; else st=red; fi
  cp "$EX/entry.out" "$r/ci.out"; printf '%s 1 1 - - - %s\n' "$st" "$rc" > "$r/ci.result"
  return $rc
}
# What a full harness pass leaves: the tested tree, the binaries and their manifest.
release_of() {
  [ -z "$(jq -r '(.ci_entry // "") + (.only // "")' < "$1")" ] || return 0
  d="$EX/work/round-work/.runtime/spira/batch-results"; mkdir -p "$d"
  stage_release "$(jq -r .commit < "$1")" "$d"
}
stage_release() {
  tree=$(git -C "$EX/../tree" rev-parse "$1^{tree}")
  echo "tree=$tree" > "$2/batch.meta"
  b="$EX/work/round-bins"; rm -rf "$b"
  [ -e "$EX/bins-missing" ] && return 0
  mkdir -p "$b"
  for n in alpha beta; do printf 'built %s\n' $n > "$b/$n"; chmod +x "$b/$n"; done
  [ -e "$EX/bins-other-tree" ] && tree=0000000000000000000000000000000000000000
  printf '{"schema":1,"tree":"%s","executables":[{"name":"alpha","sha256":"%s"},{"name":"beta","sha256":"%s"}]}\n' \
    "$tree" "$(sha256sum < "$b/alpha" | cut -c1-64)" "$(sha256sum < "$b/beta" | cut -c1-64)" > "$b/round-bins.json"
  [ -e "$EX/bins-partial" ] && rm "$b/beta"
  return 0
}
put_state() { t=$(mktemp "$p/.state.XXXXXX") && printf '%s\n' "$1" > "$t" && mv "$t" "$p/state"; }
finish_pass() {
  cd "$EX/work"
  d=round-work/.runtime/spira/batch-results
  mkdir -p $d; echo ok > $d/a.result
  release_of "$p/job.json"
  run_entry "$p/job.json"; entry_rc=$?
  echo "runner said this" > round-runner.out
  echo "the pass log of $a_round" > round-pass.log
  put_state "finished $((entry_rc != 0))"
}
echo "$verb $a_name $a_path $a_tag" >> "$EX/calls"
[ -n "$a_round" ] && echo "$verb $a_round" >> "$EX/pass-calls"
[ -e "$EX/down-at-$verb" ] && { echo "no route to the executor" >&2; exit 69; }
# One call, held until the test writes to the gate.
if mv "$EX/pause-$verb-$a_round" "$EX/gate" 2>/dev/null; then exec 3<>"$EX/gate"; touch "$EX/paused"; timeout 60 head -n1 <&3 >/dev/null; exec 3<&-; fi
# The adapter that delegates to the stock worker: the site places the checkouts and names them.
if [ -e "$EX/worker" ]; then
  worker() { @ROUND_VM_DIR@/round-vm worker "$@"; }
  job() { if [ -e "$EX/foreign-contract" ]; then jq -c '.contract="0ld"'; else cat; fi; }
  batch() {
    base=; [ -d "$EX/trees/base" ] && base="--base $EX/trees/base"
    mkdir -p "$EX/cargo"
    job | worker batch --checkout "$EX/trees/round" $base --home "$EX/work" --cargo-home "$EX/cargo"
  }
  case $verb in
  image) PATH="$EX/imagebin:@PATH@" worker image --tag "$a_tag"; exit $? ;;
  prepare) rm -rf "$EX/trees/$a_name"; mkdir -p "$EX/trees"
    git clone -q "$a_tree" "$EX/trees/$a_name" && git -C "$EX/trees/$a_name" checkout -q --detach "$a_commit" || exit 1
    [ ! -e "$EX/wrong-commit" ] || git -C "$EX/trees/$a_name" -c user.name=t -c user.email=t@example commit -q --allow-empty -m other
    exit 0 ;;
  run) batch; exit $? ;;
  start) p="$EX/passes/$a_round"; mkdir -p "$p"; touch "$p/started"
    batch > "$EX/work/round-pass.log" 2>&1; put_state "finished $?"; exit 0 ;;
  attr) job | worker attr --checkout "$EX/trees/$a_name" --home "$EX/work" 2>"$EX/attr.err"; exit $? ;;
  esac
fi
case $verb in
driver) [ -e "$EX/driver" ] || exit 1; cat "$EX/driver" ;;
image) if [ -e "$EX/images/$a_tag" ]; then echo present; else echo absent; fi ;;
prepare) mkdir -p "$EX/checkouts"; echo "$a_commit" > "$EX/checkouts/$a_name" ;;
run)
  cat > "$EX/job.json"
  cd "$EX/work" && pwd > ran-here
  run_entry "$EX/job.json"; entry_rc=$?
  echo "the pass log"
  d=round-work/.runtime/spira/batch-results
  mkdir -p $d; echo ok > $d/a.result
  release_of "$EX/job.json"
  echo "runner said this" > round-runner.out
  touch "$EX/running"
  # waits-on: the marker a fetch leaves while the run is on, or the stop marker; cap 600 tries
  if [ -e "$EX/hold-run" ]; then
    n=0; while [ ! -e "$EX/fetched-during-run" ] && [ ! -e "$EX/stopped" ] && [ $n -lt 600 ]; do n=$((n+1)); sleep 0.05; done
  fi
  rm -f "$EX/running"
  [ -e "$EX/no-results" ] && { rm -rf "$d"; exit 0; }
  [ -e "$EX/run-exits-2" ] && exit 2
  exit $((entry_rc != 0)) ;;
fixtures)
  [ -e "$EX/no-fixtures-verb" ] && { echo "unknown verb fixtures" >&2; exit 64; }
  [ -e "$EX/drop-fixtures" ] && exit 0
  mkdir -p "$EX/work/round-fixtures"; cp -r "$a_dir"/. "$EX/work/round-fixtures/"
  [ -e "$EX/corrupt-fixtures" ] && echo tampered >> "$EX/work/round-fixtures/data" ;;
stop) touch "$EX/stopped"; [ -e "$EX/passes/$a_round/started" ] && p="$EX/passes/$a_round" put_state stopped
  # End the pass's processes first, so no further check starts, then remove what they left.
  [ -e "$EX/entry.pgid" ] && kill -KILL -- "-$(cat "$EX/entry.pgid")" 2>/dev/null
  if [ -d "$EX/work" ]; then HOME="$EX/work" @ROUND_VM_DIR@/round-vm reap-checks || exit 1; fi ;;
start)
  p="$EX/passes/$a_round"
  [ -e "$p/started" ] && exit 0
  mkdir -p "$p"; cat > "$p/job.json"; cp "$p/job.json" "$EX/start-job.json"; touch "$p/started"
  # Read before `suite-runs`: a test lifts the hold once it sees that marker.
  held=; [ -e "$EX/hold-pass" ] && held=1
  put_state running
  echo "$a_round" >> "$EX/suite-runs"
  if [ -e "$EX/live-pass" ]; then finish_pass </dev/null >/dev/null 2>&1 &
  else [ -n "$held" ] || finish_pass; fi
  [ -e "$EX/start-reply-lost" ] && exit 69 ;;
status)
  p="$EX/passes/$a_round"
  [ -e "$p/started" ] || { echo unknown; exit 0; }
  [ "$(cat "$p/state")" = running ] && [ -e "$EX/finish-pass" ] && mkdir "$p/finishing" 2>/dev/null && finish_pass
  cat "$p/state" ;;
ack)
  touch "$EX/acked-$a_round"
  rm -rf "$EX/passes/$a_round" "$EX/work/round-work" "$EX/work/round-runner.out" "$EX/work/round-pass.log" ;;
attr)
  [ -e "$EX/attr-exits-255" ] && exit 255
  cat > "$EX/attr-$a_name.json"
  d="$EX/work/attr-results/${a_name#attr-}"
  mkdir -p "$d"; echo ok > "$d/a.result"
  [ "$(jq -r .build < "$EX/attr-$a_name.json")" != round ] || stage_release "$(cat "$EX/checkouts/$a_name")" "$d"
  [ -e "$EX/attr-red" ] && exit 1
  [ -e "$EX/attr-build-failed" ] && exit 4 ;;
fetch)
  [ -e "$EX/running" ] && touch "$EX/fetched-during-run"
  [ "$a_path" = round-bins/ ] && [ -e "$EX/bins-fail" ] && { echo "bins link torn" >&2; exit 3; }
  src="$EX/work/$a_path"
  [ -e "$src" ] || exit 66
  case $a_path in */) cp -r "$src". "$a_into/" ;; *) cp "$src" "$a_into/" ;; esac ;;
esac
exit 0
"#;

/// Runs a check's argv natively: the fixture mounts become their host paths, so the check reads
/// the bytes the entry mounted, and each run is logged.
const FAKE_PODMAN: &str = r#"#!/bin/sh
for id; do :; done
case $1 in
  pull) exit 0 ;;
  rm) [ -e "$HOME/rm-fails" ] && { echo "cannot remove: daemon busy" >&2; exit 1; }
      rm -f "$HOME/container-$id"; exit 0 ;;
  container) [ -e "$HOME/container-$id" ] && { echo "$id"; exit 0; }; echo "Error: no such container $id" >&2; exit 1 ;;
esac
shift
maps=""; envs=""; cidfile=
while [ $# -gt 0 ]; do
  case $1 in
    --rm) shift ;;
    --cidfile) cidfile=$2; shift 2 ;;
    --pids-limit|-w) shift 2 ;;
    -v) maps="$maps $2"; shift 2 ;;
    -e) envs="$envs $2"; shift 2 ;;
    *) break ;;
  esac
done
shift
echo ran >> "$HOME/check-runs"
for m in $maps; do
  src=${m%%:*}; rest=${m#*:}; dst=${rest%%:*}
  envs=$(echo "$envs" | sed "s|=$dst\$|=$src|; s|=$dst |=$src |g")
done
: > "$HOME/container-c$$"
[ -z "$cidfile" ] || echo "c$$" > "$cidfile"
env $envs "$@"; rc=$?
[ -e "$HOME/rm-fails" ] || rm -f "$HOME/container-c$$"
exit $rc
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
        for rel in spira_config::recipe::TAG_INPUTS {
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
            f.executor().join("bin"),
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
                .replacen("EX=\"$1\"; shift", &format!("EX={:?}", f.executor()), 1)
                .replace("@PATH@", &testkit::script_path())
                .replace(
                    "@ROUND_VM_DIR@",
                    testkit::bin_exe("round-vm")
                        .parent()
                        .unwrap()
                        .to_str()
                        .unwrap(),
                ),
        );
        testkit::write_exe(f.executor().join("bin/podman"), FAKE_PODMAN);
        f.install_driver(&installed_driver());
        let (run, state) = (f.dir.path().join("run"), f.state());
        let config = testkit::config_fixture::fixture(
            &root.join("spira"),
            f.dir.path(),
            &[
                ("SPIRA_RUN", run.to_str().unwrap()),
                ("SPIRA_ROUND_VM_STATE_DIR", state.to_str().unwrap()),
                ("SPIRA_TESTENV_NETWORK", "offline"),
                ("SPIRA_ROUND_VM_HOST_ADDR", "127.0.0.1"),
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

    fn register_executor(&self, program: &Path) {
        let out = Command::new(testkit::bin_exe("spira-config"))
            .args(["set", "repo.spira.round_executor"])
            .arg(program)
            .arg(self.dir.path().join("config.toml"))
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", said(&out));
    }

    /// Registers an executor in the fixture's place that only records what it is asked.
    fn replace_executor(&self) -> PathBuf {
        let (program, asked) = (
            self.dir.path().join("adapter-two"),
            self.dir.path().join("asked-of-two"),
        );
        testkit::write_exe(
            &program,
            &format!("#!/bin/sh\necho \"$@\" >> {asked:?}\nexit 0\n"),
        );
        self.register_executor(&program);
        asked
    }

    fn forget_calls(&self) {
        let _ = std::fs::remove_file(self.executor().join("calls"));
    }

    fn install_driver(&self, report: &str) {
        std::fs::write(self.executor().join("driver"), report).unwrap();
    }

    fn declare_toolchain(&self, components: &str) {
        std::fs::write(
            self.tree().join("rust-toolchain.toml"),
            format!("[toolchain]\nchannel = \"1.2.3\"\n{components}"),
        )
        .unwrap();
        testkit::git(&self.tree(), &["commit", "-qam", "toolchain"]);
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
            "{}:{}:{}",
            self.controller().join("bin").display(),
            testenv.parent().unwrap().display(),
            testkit::script_path()
        );
        let mut c = Command::new(testkit::bin_exe("round-vm"));
        c.args(args)
            .env_cleared()
            .env("HOME", self.dir.path())
            .env("PATH", path)
            .env("TMPDIR", self.dir.path())
            .env("SPIRA_HOME", testkit::manifest_dir().join("../spira"))
            .env("SPIRA_TOML", self.dir.path().join("config.toml"))
            // A retried fetch waits between tries.
            .env("SPIRA_ROUND_VM_BOOT_POLL", "0");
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

    fn image_build_check(&self, repo: &str) -> Output {
        let tree = self.tree();
        self.round_vm(&[
            "image-check",
            "--build",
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

    /// The containers the executor's daemon holds.
    fn containers(&self) -> Vec<String> {
        let mut held: Vec<String> = std::fs::read_dir(self.executor().join("work"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("container-"))
            .collect();
        held.sort();
        held
    }

    /// A policy-run spec whose one round check reads the fixture `data` holding `bytes`.
    fn policy_spec(&self, bytes: &str) -> PathBuf {
        self.policy_spec_running("cat $SPIRA_FIXTURE_DATA", bytes)
    }

    fn policy_spec_running(&self, script: &str, bytes: &str) -> PathBuf {
        let data = self.dir.path().join("fixture-data");
        std::fs::write(&data, bytes).unwrap();
        let digest = spira_config::check_policy::digest_path(&data).unwrap();
        let policy = spira_config::check_policy::CheckPolicy::parse(
            REPO,
            &format!(
                "[[check]]\nname = \"fast\"\nargv = [\"true\"]\nimage = \"i\"\n[[round_check]]\nname = \"slow\"\nargv = [\"sh\", \"-c\", {script}]\nimage = \"img:1\"\nfixtures = [\"data\"]\n[[fixture]]\nname = \"data\"\npath = \"{}\"\nsha256 = \"{digest}\"\n",
                data.display(),
                script = serde_json::to_string(script).unwrap(),
            ),
        )
        .unwrap();
        let spec = self.dir.path().join("policy-run.json");
        std::fs::write(&spec, serde_json::to_string(&policy.round_run()).unwrap()).unwrap();
        spec
    }

    fn policy_run(&self, spec: &Path, extra: &[&str]) -> Output {
        self.policy_command(spec, extra).output().unwrap()
    }

    fn policy_command(&self, spec: &Path, extra: &[&str]) -> Command {
        let (tree, results) = (self.tree(), self.results());
        let mut args = vec![
            "run",
            tree.to_str().unwrap(),
            "--round-repo",
            REPO,
            "--policy-run",
            spec.to_str().unwrap(),
            "--results-dir",
            results.to_str().unwrap(),
        ];
        args.extend_from_slice(extra);
        self.command(&args)
    }

    fn present_image(&self) {
        let tag = self.tag();
        put(&self.executor().join("images"), &tag);
    }

    fn check_runs(&self) -> usize {
        std::fs::read_to_string(self.executor().join("work/check-runs"))
            .map(|t| t.lines().count())
            .unwrap_or(0)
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

/// The deadline on a marker the system under test leaves; it only bounds a hang.
const CAP: std::time::Duration = std::time::Duration::from_secs(60);

fn wait_for(path: &Path) {
    testkit::await_file(path, CAP, |p| p.exists().then_some(()));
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
        f.results().join("runner.unavailable").is_file(),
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

#[test_id(thk55n0)]
#[test]
fn a_preflight_refusal_says_the_refusal_line_the_queue_reads() {
    let f = Fixture::new("exec-refusal");
    let gone = f.dir.path().join("not-a-tree");
    let out = f.round_vm(&["run", gone.to_str().unwrap(), "--round-repo", REPO]);
    assert_eq!(out.status.code(), Some(2), "{}", said(&out));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.lines()
            .any(|l| l.starts_with("round-vm: REFUSED: not a git checkout: ")),
        "{err}"
    );
}

fn refusal_of_a_run(tag: &str, marker: &str) -> String {
    let f = Fixture::new(tag);
    let tag = f.tag();
    put(&f.executor().join("images"), &tag);
    put(&f.executor(), marker);
    let out = f.run(&[]);
    assert_eq!(out.status.code(), Some(2), "{}", said(&out));
    String::from_utf8_lossy(&out.stderr)
        .lines()
        .find(|l| l.starts_with("round-vm: REFUSED: "))
        .unwrap_or_else(|| panic!("no refusal line: {}", said(&out)))
        .to_string()
}

#[test_id(ten0s7r)]
#[test]
fn a_runner_exit_2_says_the_refusal_line() {
    let line = refusal_of_a_run("exec-rc2", "run-exits-2");
    assert!(line.contains("the VM's runner exited 2"), "{line}");
}

#[test_id(t44sxa8)]
#[test]
fn a_pass_whose_results_cannot_be_pulled_says_so_in_its_refusal_line() {
    let line = refusal_of_a_run("exec-noresults", "no-results");
    assert!(line.contains("the results pull from"), "{line}");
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
    let done = testkit::await_file(&spool.join("res/j1.done"), CAP, |p| {
        std::fs::read_to_string(p).ok()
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
    wait_for(&f.executor().join("running"));
    let sent = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
    wait_for(&f.executor().join("stopped"));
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
    let done = testkit::await_file(&spool.join("res/j1.done"), CAP, |p| {
        std::fs::read_to_string(p).ok()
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

fn components_of(job: &Path) -> serde_json::Value {
    let body = std::fs::read_to_string(job).unwrap();
    let job: serde_json::Value = serde_json::from_str(&body).unwrap();
    job.get("components")
        .unwrap_or_else(|| panic!("the job has no components key: {body}"))
        .clone()
}

fn components_on_a_run(tag: &str, declared: &str) -> serde_json::Value {
    let f = Fixture::new(tag);
    f.declare_toolchain(declared);
    f.present_image();
    let out = f.run(&[]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    components_of(&f.executor().join("job.json"))
}

#[test_id(tdsf8tk)]
#[test]
fn the_run_job_names_the_toolchain_components_the_tree_declares() {
    let got = components_on_a_run(
        "exec-components",
        "components = [\"clippy\", \"rustfmt\"]\n",
    );
    assert_eq!(got, serde_json::json!(["clippy", "rustfmt"]));
}

#[test_id(tzetmrk)]
#[test]
fn the_run_job_of_a_tree_that_declares_no_components_names_an_empty_list() {
    let got = components_on_a_run("exec-no-components", "");
    assert_eq!(got, serde_json::json!([]));
}

#[test_id(t101exg)]
#[test]
fn the_job_an_executor_holds_for_a_recoverable_pass_names_the_components() {
    let f = Fixture::new("exec-held-components");
    f.declare_toolchain("components = [\"clippy\", \"rustfmt\"]\n");
    f.present_image();
    f.dispatched_then_controller_killed(PASS);
    let held = f.executor().join("passes").join(PASS).join("job.json");
    assert_eq!(
        components_of(&held),
        serde_json::json!(["clippy", "rustfmt"])
    );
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
    for _ in 0..1200 {
        if f.pass_calls("status", PASS) >= n {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50)); // clock-safe: caps a wait for the named marker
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

#[test_id(t8k7bwx)]
#[test]
fn a_pass_is_ended_on_the_executor_named_for_it_not_the_one_registered_now() {
    let f = ready("exec-end-named");
    f.dispatched_then_controller_killed(PASS);
    let asked_of_two = f.replace_executor();
    let adapter = f.adapter();
    let out = f.round_vm(&[
        "end-pass",
        "--repo",
        REPO,
        "--pass",
        PASS,
        "--executor",
        adapter.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    assert!(f.executor().join("stopped").exists(), "{}", f.calls());
    assert!(f.executor().join(format!("acked-{PASS}")).exists());
    assert!(!asked_of_two.exists(), "the new executor holds nothing");
}

#[test_id(teuwtov)]
#[test]
fn a_release_owed_by_a_replaced_executor_is_still_made_when_it_answers() {
    let f = ready("exec-owed-replaced");
    let out = f.run(&["--pass-id", PASS]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    put(&f.executor(), "down-at-ack");
    let adapter = f.adapter();
    let end = |pass: &str, more: &[&str]| {
        let mut args = vec!["end-pass", "--repo", REPO, "--pass", pass, "--ack"];
        args.extend_from_slice(more);
        f.round_vm(&args)
    };
    let out = end(PASS, &["--executor", adapter.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    f.replace_executor();
    std::fs::remove_file(f.executor().join("down-at-ack")).unwrap();
    let out = end("another", &[]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    assert!(
        f.executor().join(format!("acked-{PASS}")).exists(),
        "{}",
        f.calls()
    );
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

fn assert_check_read(f: &Fixture, out: &Output, bytes: &str) {
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}{}",
        said(out),
        std::fs::read_to_string(f.executor().join("entry.out")).unwrap_or_default()
    );
    let result = std::fs::read_to_string(f.results().join("check.slow.result")).unwrap();
    assert!(result.starts_with("ok "), "{result}");
    let read = std::fs::read_to_string(f.results().join("check.slow.out")).unwrap();
    assert_eq!(read, bytes);
}

#[test_id(tz8hc1v)]
#[test]
fn a_policy_run_on_an_executor_reads_the_registered_fixture_bytes() {
    let f = Fixture::new("exec-fixture");
    f.present_image();
    let spec = f.policy_spec("registered bytes");
    let out = f.policy_run(&spec, &[]);
    assert_check_read(&f, &out, "registered bytes");
    assert_eq!(
        f.calls().matches("\nfixtures ").count() + f.calls().starts_with("fixtures ") as usize,
        1,
        "{}",
        f.calls()
    );
    assert!(!f.state().join("host-round.lock").exists() && !f.state().join("pool.json").exists());
}

#[test_id(ti0ine0)]
#[test]
fn a_recoverable_policy_pass_on_an_executor_reads_the_registered_fixture_bytes() {
    let f = Fixture::new("exec-fixture-pass");
    f.present_image();
    let spec = f.policy_spec("registered bytes");
    let out = f.policy_run(&spec, &["--pass-id", "pass-fx"]);
    assert_check_read(&f, &out, "registered bytes");
    assert_eq!(f.pass_calls("fixtures", "pass-fx"), 1);
    assert_eq!(f.pass_calls("start", "pass-fx"), 1);
}

#[test_id(t6xezkc)]
#[test]
fn a_fixture_whose_bytes_on_the_executor_differ_from_its_digest_runs_no_check_and_ends_with_no_verdict(
) {
    let f = Fixture::new("exec-fixture-mismatch");
    f.present_image();
    put(&f.executor(), "corrupt-fixtures");
    let spec = f.policy_spec("registered bytes");
    let digest =
        spira_config::check_policy::digest_path(&f.dir.path().join("fixture-data")).unwrap();
    let out = f.policy_run(&spec, &[]);
    let said = said(&out);
    assert_eq!(out.status.code(), Some(2), "{said}");
    assert!(
        said.contains("fixture data") && said.contains(&digest) && said.contains("holds"),
        "{said}"
    );
    assert_eq!(f.check_runs(), 0, "a check ran: {said}");
    assert!(!f.results().join("check.slow.result").exists());
}

#[test_id(ttysnxj)]
#[test]
fn a_fixture_the_executor_does_not_hold_runs_no_check_and_ends_with_no_verdict() {
    let f = Fixture::new("exec-fixture-absent");
    f.present_image();
    put(&f.executor(), "drop-fixtures");
    let spec = f.policy_spec("registered bytes");
    let out = f.policy_run(&spec, &[]);
    let said = said(&out);
    assert_eq!(out.status.code(), Some(2), "{said}");
    assert!(said.contains("fixture data: absent at"), "{said}");
    assert_eq!(f.check_runs(), 0, "{said}");
}

#[test_id(t06df3z)]
#[test]
fn an_adapter_without_the_fixtures_verb_is_refused_by_name_before_the_pass_starts() {
    let f = Fixture::new("exec-fixture-old-adapter");
    f.present_image();
    put(&f.executor(), "no-fixtures-verb");
    let spec = f.policy_spec("registered bytes");
    let out = f.policy_run(&spec, &["--pass-id", "pass-old"]);
    let said = said(&out);
    assert_eq!(out.status.code(), Some(2), "{said}");
    assert!(
        said.contains(f.adapter().to_str().unwrap()) && said.contains("fixtures exited 64"),
        "{said}"
    );
    assert_eq!(f.pass_calls("start", "pass-old"), 0);
    assert_eq!(f.check_runs(), 0);
}

#[test_id(tiqdbqk)]
#[test]
fn a_restarted_policy_pass_the_executor_holds_running_is_attached_with_nothing_sent_again() {
    let f = Fixture::new("exec-fixture-restart");
    f.present_image();
    let spec = f.policy_spec("registered bytes");
    put(&f.executor(), "hold-pass");
    let mut child = f
        .policy_command(&spec, &["--pass-id", "pass-held"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    wait_for(&f.executor().join("suite-runs"));
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(f.pass_calls("fixtures", "pass-held"), 1);
    std::fs::remove_file(f.executor().join("hold-pass")).unwrap();
    put(&f.executor(), "finish-pass");
    let out = f.policy_run(&spec, &["--pass-id", "pass-held"]);
    assert_check_read(&f, &out, "registered bytes");
    assert_eq!(
        f.pass_calls("fixtures", "pass-held"),
        1,
        "fixtures were sent again"
    );
    assert_eq!(f.pass_calls("start", "pass-held"), 1);
    assert_eq!(f.suite_invocations(), 1);
}

#[test_id(th1s2kk)]
#[test]
fn a_policy_run_against_a_driver_that_predates_the_fixture_check_is_refused_before_fixtures_or_start(
) {
    let f = Fixture::new("exec-fixture-old-driver");
    f.present_image();
    f.forget_calls();
    f.install_driver(&format!("release=0.0.1-old\ncontract={OLD_CONTRACT}\n"));
    let spec = f.policy_spec("registered bytes");
    let out = f.policy_run(&spec, &["--pass-id", "pass-old-driver"]);
    let text = said(&out);
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(
        text.contains("DRIVER-INCOMPATIBLE") && text.contains("install a round driver"),
        "{text}"
    );
    assert_eq!(f.pass_calls("fixtures", "pass-old-driver"), 0);
    assert_eq!(f.pass_calls("start", "pass-old-driver"), 0);
}

#[test_id(trapmsq)]
#[test]
fn a_pass_that_finds_no_round_vm_to_check_the_fixtures_with_runs_no_check() {
    let f = Fixture::new("exec-fixture-no-round-vm");
    f.present_image();
    put(&f.executor(), "no-round-vm");
    let spec = f.policy_spec("registered bytes");
    let out = f.policy_run(&spec, &[]);
    let text = said(&out);
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(
        text.contains("finds no round-vm to check the fixtures with"),
        "{text}"
    );
    assert_eq!(f.check_runs(), 0, "{text}");
}

#[test_id(t2wvvbz)]
#[test]
fn ending_an_attached_pass_leaves_no_container_of_its_running_check_and_keeps_any_other() {
    let f = ready("exec-end-attached");
    let spec = f.policy_spec_running("touch \"$HOME/check-running\"; exec sleep 300", "bytes");
    put(&f.executor(), "live-pass");
    put(&f.executor().join("work"), "container-unrelated");
    let quiet = |mut c: Command| {
        c.stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        c
    };
    let mut first =
        testkit::ChildGuard::spawn(&mut quiet(f.policy_command(&spec, &["--pass-id", PASS])));
    wait_for(&f.executor().join("work/check-running"));
    first.kill();
    let asked = f.pass_calls("status", PASS);
    let mut attached =
        testkit::ChildGuard::spawn(&mut quiet(f.policy_command(&spec, &["--pass-id", PASS])));
    wait_for_status_calls(&f, asked + 2);
    assert_eq!(f.containers().len(), 2, "the check is not running");
    let out = f.round_vm(&["end-pass", "--repo", REPO, "--pass", PASS]);
    attached.kill();
    assert_eq!(f.containers(), ["container-unrelated"], "{}", said(&out));
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
}

#[test_id(tg8rg1j)]
#[test]
fn a_run_names_each_container_it_could_not_remove_and_keeps_no_stale_one() {
    let f = Fixture::new("exec-unremoved");
    f.present_image();
    put(&f.executor().join("work"), "rm-fails");
    std::fs::create_dir_all(f.results()).unwrap();
    std::fs::write(
        f.results().join("check.gone.unremoved"),
        "c0\nan earlier run\n",
    )
    .unwrap();
    let spec = f.policy_spec("registered bytes");
    let out = f.policy_run(&spec, &[]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    let left =
        std::fs::read_to_string(f.results().join("check.slow.unremoved")).unwrap_or_default();
    let (id, why) = left.split_once('\n').unwrap_or_default();
    assert!(why.contains("daemon busy"), "{left:?} / {}", said(&out));
    let line = format!("round-vm run: check slow: container {id} could not be removed: ");
    assert!(said(&out).contains(&line), "{}", said(&out));
    assert!(!f.results().join("check.gone.unremoved").exists());
}

#[test_id(tst9aev)]
#[test]
fn the_job_an_executor_is_handed_names_the_controllers_network_profile_on_run_and_on_start() {
    for (name, pass, job) in [
        ("exec-net-run", None, "job.json"),
        ("exec-net-start", Some(PASS), "start-job.json"),
    ] {
        let f = ready(name);
        let args: Vec<&str> = pass.iter().flat_map(|p| ["--pass-id", p]).collect();
        let out = f.run(&args);
        assert_eq!(out.status.code(), Some(0), "{}", said(&out));
        let body = std::fs::read_to_string(f.executor().join(job)).unwrap();
        assert!(body.contains("\"testenv_network\":\"offline\""), "{body}");
    }
}

#[test_id(tzsgpfv)]
#[test]
fn the_job_an_executor_is_handed_carries_the_controllers_site_fixture_security_list() {
    let f = ready("exec-security");
    let config = f.dir.path().join("config.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    let builtin = "testenv_fixture_security = [\"builtin\"]";
    assert!(text.contains(builtin), "{text}");
    let site = "testenv_fixture_security = [\"--security-opt\", \"seccomp=/etc/a b.json\"]";
    std::fs::write(&config, text.replace(builtin, site)).unwrap();
    let out = f.run(&[]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    let body = std::fs::read_to_string(f.executor().join("job.json")).unwrap();
    let job: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        job["testenv_fixture_security"],
        serde_json::json!(["--security-opt", "seccomp=/etc/a b.json"])
    );
}

fn end_pass(f: &Fixture, repo: &str, pass: &str) {
    let out = f.round_vm(&["end-pass", "--repo", repo, "--pass", pass, "--ack"]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
}

fn owed(f: &Fixture) -> String {
    std::fs::read_to_string(f.state().join("executor-owed")).unwrap_or_default()
}

fn owed_line(adapter: &Path, pass: &str, stop: u8) -> String {
    format!("{}\t{pass}\t{stop}\n", adapter.display())
}

fn owe_while_down(f: &Fixture, executor: &Path, repo: &str, pass: &str) {
    put(executor, "down-at-ack");
    end_pass(f, repo, pass);
    std::fs::remove_file(executor.join("down-at-ack")).unwrap();
}

/// An `end-pass` held inside its settle's `ack` of `owed_pass`, until `lift`.
struct PausedSettle {
    child: testkit::ChildGuard,
    gate: PathBuf,
}

impl PausedSettle {
    fn on(f: &Fixture, owed_pass: &str) -> PausedSettle {
        let gate = f.executor().join("gate");
        let armed = f.executor().join(format!("pause-ack-{owed_pass}"));
        let armed = std::ffi::CString::new(armed.into_os_string().into_encoded_bytes()).unwrap();
        // SAFETY: mkfifo reads a NUL-terminated path this test owns.
        assert_eq!(unsafe { libc::mkfifo(armed.as_ptr(), 0o600) }, 0);
        let child = testkit::ChildGuard::spawn(
            f.command(&["end-pass", "--repo", REPO, "--pass", "settler", "--ack"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null()),
        );
        wait_for(&f.executor().join("paused"));
        PausedSettle { child, gate }
    }

    fn lift(mut self) {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        // Fails with no reader: what ran meanwhile waited the held call out.
        std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&self.gate)
            .expect("the settle is no longer held")
            .write_all(b"go\n")
            .unwrap();
        assert_eq!(self.child.wait().code(), Some(0));
    }
}

#[test_id(t0bqp82)]
#[test]
fn a_release_owed_while_an_older_one_is_being_settled_stays_owed_and_is_made_later() {
    let f = Fixture::new("exec-owed-race");
    owe_while_down(&f, &f.executor(), REPO, "old.p1");
    let settle = PausedSettle::on(&f, "old.p1");
    owe_while_down(&f, &f.executor(), REPO, "new.p1");
    settle.lift();
    assert_eq!(owed(&f), owed_line(&f.adapter(), "new.p1", 0));
    end_pass(&f, REPO, "later");
    assert!(f.executor().join("acked-new.p1").exists(), "{}", f.calls());
    assert_eq!(owed(&f), "");
}

#[test_id(t08x1aq)]
#[test]
fn a_duplicate_of_a_release_being_settled_stays_owed_and_no_second_settle_joins_it() {
    let f = Fixture::new("exec-owed-duplicate");
    owe_while_down(&f, &f.executor(), REPO, "old.p1");
    let settle = PausedSettle::on(&f, "old.p1");
    owe_while_down(&f, &f.executor(), REPO, "old.p1");
    let asked = f.pass_calls("ack", "old.p1");
    end_pass(&f, REPO, "bystander");
    assert_eq!(f.pass_calls("ack", "old.p1"), asked, "{}", f.calls());
    settle.lift();
    assert_eq!(owed(&f), owed_line(&f.adapter(), "old.p1", 0));
    end_pass(&f, REPO, "later");
    assert_eq!(owed(&f), "");
}

#[test_id(t5hell2)]
#[test]
fn another_repositorys_release_recorded_during_a_settle_stays_owed_and_is_made_by_it() {
    let f = Fixture::new("exec-owed-two-repos");
    let other = f.dir.path().join("other-executor");
    std::fs::create_dir_all(&other).unwrap();
    let adapter = f.dir.path().join("other-adapter");
    testkit::write_exe(
        &adapter,
        &ADAPTER.replacen("EX=\"$1\"; shift", &format!("EX={other:?}"), 1),
    );
    let config = f.dir.path().join("config.toml");
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str(&format!(
        "\n[repo.other]\npath = {:?}\nmode = \"push\"\nround_executor = {adapter:?}\n",
        f.tree()
    ));
    std::fs::write(&config, text).unwrap();
    owe_while_down(&f, &f.executor(), REPO, "old.p1");
    let settle = PausedSettle::on(&f, "old.p1");
    owe_while_down(&f, &other, "other", "theirs.p1");
    settle.lift();
    assert_eq!(owed(&f), owed_line(&adapter, "theirs.p1", 0));
    end_pass(&f, "other", "later");
    assert!(other.join("acked-theirs.p1").exists());
    assert_eq!(owed(&f), "");
}

#[test_id(tws0azs)]
#[test]
fn a_release_owed_by_a_controller_that_exited_is_made_once_by_a_later_run() {
    let f = ready("exec-owed-restart");
    owe_while_down(&f, &f.executor(), REPO, "old.p1");
    std::fs::remove_file(f.executor().join("pass-calls")).unwrap();
    let out = f.run(&["--pass-id", PASS]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    assert_eq!(f.pass_calls("ack", "old.p1"), 1);
    assert_eq!(owed(&f), "");
}

#[test_id(t0wkamy)]
#[test]
fn a_release_whose_settle_fails_keeps_its_stop_flag_and_is_made_when_the_executor_answers() {
    let f = Fixture::new("exec-owed-failed");
    put(&f.executor(), "down-at-ack");
    let out = f.round_vm(&["end-pass", "--repo", REPO, "--pass", "old.p1"]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    end_pass(&f, REPO, "old.p2");
    assert_eq!(
        owed(&f),
        owed_line(&f.adapter(), "old.p1", 1) + &owed_line(&f.adapter(), "old.p2", 0)
    );
    std::fs::remove_file(f.executor().join("down-at-ack")).unwrap();
    let stops = f.pass_calls("stop", "old.p1");
    end_pass(&f, REPO, "later");
    assert_eq!(f.pass_calls("stop", "old.p1"), stops + 1);
    assert!(f.executor().join("acked-old.p1").exists());
    assert_eq!(owed(&f), "");
}

/// A green pass of the harness, over whatever `marker` does to the executor's binaries, into a
/// worktree whose `target/release` already holds an older build.
struct Release {
    f: Fixture,
}

impl Release {
    fn new(tag: &str, marker: Option<&str>) -> Release {
        let f = ready(tag);
        if let Some(marker) = marker {
            put(&f.executor(), marker);
        }
        let release = f.tree().join("target/release");
        std::fs::create_dir_all(release.join("deps")).unwrap();
        std::fs::write(release.join("deps/unit.d"), "kept").unwrap();
        for (name, body) in [("alpha", "older alpha"), ("stale", "stale bytes")] {
            testkit::write_exe(release.join(name), body);
        }
        Release { f }
    }

    /// Every executable directly in `target/release`, with its bytes.
    fn installed(&self) -> Vec<(String, String)> {
        use std::os::unix::fs::PermissionsExt;
        let release = self.f.tree().join("target/release");
        let mut found: Vec<(String, String)> = std::fs::read_dir(&release)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.is_file() && p.metadata().unwrap().permissions().mode() & 0o111 != 0)
            .map(|p| {
                (
                    p.file_name().unwrap().to_string_lossy().into_owned(),
                    std::fs::read_to_string(&p).unwrap(),
                )
            })
            .collect();
        found.sort();
        assert_eq!(
            std::fs::read_to_string(release.join("deps/unit.d")).unwrap(),
            "kept"
        );
        found
    }

    fn untouched(&self) -> bool {
        self.installed() == owned(&[("alpha", "older alpha"), ("stale", "stale bytes")])
    }

    /// The run ends INCOMPLETE, installing nothing and leaving the pass unacknowledged.
    fn refused(&self, extra: &[&str]) -> String {
        let out = self.f.run(extra);
        let said = said(&out);
        assert_eq!(out.status.code(), Some(2), "{said}");
        assert!(said.contains("REFUSED: INCOMPLETE"), "{said}");
        assert!(self.untouched(), "{:?}", self.installed());
        assert!(!self.f.calls().contains("\nack "), "{}", self.f.calls());
        said
    }
}

fn owned(files: &[(&str, &str)]) -> Vec<(String, String)> {
    files
        .iter()
        .map(|(n, b)| (n.to_string(), b.to_string()))
        .collect()
}

#[test_id(td7lux3)]
#[test]
fn a_green_pass_whose_binaries_are_missing_is_incomplete() {
    let said = Release::new("bins-missing", Some("bins-missing")).refused(&[]);
    assert!(said.contains("round-bins/ is missing"), "{said}");
}

#[test_id(tnnke2c)]
#[test]
fn a_green_pass_whose_binaries_cannot_be_fetched_is_incomplete_and_names_why() {
    let said = Release::new("bins-fail", Some("bins-fail")).refused(&[]);
    assert!(said.contains("bins link torn"), "{said}");
}

#[test_id(txnebys)]
#[test]
fn a_partial_set_of_binaries_changes_nothing_in_the_release() {
    let said = Release::new("bins-partial", Some("bins-partial")).refused(&[]);
    assert!(said.contains("beta is absent"), "{said}");
}

#[test_id(tlem7ej)]
#[test]
fn binaries_the_manifest_says_another_tree_built_are_refused() {
    let r = Release::new("bins-tree", Some("bins-other-tree"));
    let said = r.refused(&[]);
    let sent = testkit::git(&r.f.tree(), &["rev-parse", "HEAD^{tree}"]);
    assert!(
        said.contains(&"0".repeat(40)) && said.contains(sent.trim()),
        "{said}"
    );
}

#[test_id(t87t0n0)]
#[test]
fn a_complete_set_replaces_every_executable_of_an_older_build() {
    let r = Release::new("bins-complete", None);
    let out = r.f.run(&[]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    assert_eq!(
        r.installed(),
        owned(&[("alpha", "built alpha\n"), ("beta", "built beta\n")])
    );
}

#[test_id(tpzwi8f)]
#[test]
fn a_pass_whose_binaries_were_not_collected_is_collected_again_without_running_again() {
    let r = Release::new("bins-recollect", Some("bins-fail"));
    r.refused(&["--pass-id", "pass-bins"]);
    std::fs::remove_file(r.f.executor().join("bins-fail")).unwrap();
    let out = r.f.run(&["--pass-id", "pass-bins"]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    assert_eq!(
        r.installed(),
        owned(&[("alpha", "built alpha\n"), ("beta", "built beta\n")])
    );
    assert_eq!(r.f.pass_calls("start", "pass-bins"), 1);
    assert_eq!(r.f.suite_invocations(), 1);
}

/// The `rc=` line of one attribution rerun over an executor whose binaries cannot be fetched.
fn attribution_rc(tag: &str, build: &str, markers: &[&str]) -> String {
    let f = ready(tag);
    for marker in markers {
        put(&f.executor(), marker);
    }
    let spool = f.dir.path().join("spool");
    for d in ["req", "res"] {
        std::fs::create_dir_all(spool.join(d)).unwrap();
    }
    let branch = testkit::git(&f.tree(), &["rev-parse", "HEAD"]);
    std::fs::write(
        spool.join("req/j1.req"),
        format!("branch={branch}\nsuites=a\nbuild={build}\n"),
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
    let done = testkit::await_file(&spool.join("res/j1.done"), CAP, |p| {
        std::fs::read_to_string(p).ok()
    });
    put(&spool, "close");
    child.kill();
    done.trim().to_string()
}

#[test_id(tlae1qu)]
#[test]
fn a_round_rerun_counts_only_with_its_binaries_collected_complete() {
    assert_eq!(attribution_rc("attr-bins-ok", "round", &[]), "rc=0");
    for marker in ["bins-fail", "bins-missing", "bins-partial"] {
        let tag = format!("attr-{marker}");
        assert_eq!(attribution_rc(&tag, "round", &[marker]), "rc=2", "{marker}");
    }
}

#[test_id(t6wx9qx)]
#[test]
fn a_red_round_rerun_needs_its_binaries_and_a_failed_build_keeps_its_own_code() {
    assert_eq!(
        attribution_rc("attr-red-ok", "round", &["attr-red"]),
        "rc=1"
    );
    assert_eq!(
        attribution_rc("attr-red-bins", "round", &["attr-red", "bins-fail"]),
        "rc=2"
    );
    assert_eq!(
        attribution_rc(
            "attr-built-not",
            "round",
            &["attr-build-failed", "bins-fail"]
        ),
        "rc=4"
    );
}

#[test_id(tst4r9u)]
#[test]
fn a_rerun_that_builds_no_release_needs_no_binaries() {
    assert_eq!(
        attribution_rc("attr-artifacts", "artifacts", &["bins-fail"]),
        "rc=0"
    );
}

#[test_id(tji70qr)]
#[test]
fn a_pass_that_produces_no_release_passes_without_binaries() {
    let f = ready("bins-none");
    let (tree, results) = (f.tree(), f.results());
    let run = |extra: &[&str]| {
        let mut args = vec![
            "run",
            tree.to_str().unwrap(),
            "--round-repo",
            REPO,
            "--results-dir",
            results.to_str().unwrap(),
        ];
        args.extend_from_slice(extra);
        let out = f.round_vm(&args);
        assert_eq!(out.status.code(), Some(0), "{extra:?}: {}", said(&out));
    };
    run(&["--only", "a"]);
    run(&["--ci-entry", "true", "--ci-on-host"]);
    let spec = f.policy_spec("registered bytes");
    run(&["--policy-run", spec.to_str().unwrap()]);
    assert!(!f.executor().join("work/round-bins").exists());
}

/// An executor whose adapter hands `run`, `start`, `attr` and `image` to the built worker.
fn delegating(name: &str) -> Fixture {
    let f = Fixture::new(name);
    put(&f.executor(), "worker");
    std::fs::create_dir_all(f.executor().join("imagebin")).unwrap();
    testkit::write_exe(
        f.executor().join("imagebin/podman"),
        &format!(
            "#!/bin/sh\n[ \"$1\" = image ] || exit 0\nfor ref; do :; done\n[ -e {:?}/\"${{ref##*:}}\" ] && exit 0\necho \"Error: $ref: image not known\" >&2; exit 125\n",
            f.executor().join("images")
        ),
    );
    f
}

fn assert_contract_refusal(f: &Fixture, out: &Output) {
    let text = said(out);
    assert_eq!(out.status.code(), Some(2), "{text}");
    for part in [
        "0ld",
        &contract_of(&installed_driver()),
        "install a round driver",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(
        !f.executor().join("work/round-script.log").exists(),
        "{text}"
    );
    assert!(!f.executor().join("work/mirror.git").exists(), "{text}");
}

#[test_id(tmxqfzv)]
#[test]
fn the_worker_refuses_a_run_or_start_job_of_another_contract_before_any_stage() {
    for (name, pass) in [
        ("exec-worker-old-run", None),
        ("exec-worker-old-start", Some(PASS)),
    ] {
        let f = delegating(name);
        f.present_image();
        put(&f.executor(), "foreign-contract");
        let args: Vec<&str> = pass.iter().flat_map(|p| ["--pass-id", p]).collect();
        let out = f.run(&args);
        assert_contract_refusal(&f, &out);
    }
}

/// Runs the controller's attribution spool for one job and returns its `.done` and the output.
fn attribute(f: &Fixture, build: &str) -> (String, String) {
    let spool = f.dir.path().join("spool");
    for d in ["req", "res"] {
        std::fs::create_dir_all(spool.join(d)).unwrap();
    }
    let branch = testkit::git(&f.tree(), &["rev-parse", "HEAD"]);
    std::fs::write(
        spool.join("req/j1.req"),
        format!("branch={branch}\nsuites=a\nbuild={build}\n"),
    )
    .unwrap();
    let (tree, results, log) = (f.tree(), f.results(), f.dir.path().join("attr.log"));
    let mut command = f.command(&[
        "run",
        tree.to_str().unwrap(),
        "--round-repo",
        REPO,
        "--results-dir",
        results.to_str().unwrap(),
        "--attr-spool",
        spool.to_str().unwrap(),
        "--no-corpus",
    ]);
    command.stderr(std::fs::File::create(&log).unwrap());
    let mut child = testkit::ChildGuard::spawn(&mut command);
    let done = testkit::await_file(&spool.join("res/j1.done"), CAP, |p| {
        std::fs::read_to_string(p).ok()
    });
    put(&spool, "close");
    child.kill();
    (done, std::fs::read_to_string(log).unwrap_or_default())
}

#[test_id(tppuqhw)]
#[test]
fn the_worker_refuses_an_attribution_job_of_another_contract_before_any_stage() {
    let f = delegating("exec-worker-old-attr");
    f.present_image();
    put(&f.executor(), "foreign-contract");
    let (done, log) = attribute(&f, "artifacts");
    assert_eq!(done.trim(), "rc=2", "{log}");
    // The controller keeps an attribution rerun's stderr to itself; the executor's copy has it.
    let err = std::fs::read_to_string(f.executor().join("attr.err")).unwrap();
    for part in [
        "0ld",
        &contract_of(&installed_driver()),
        "install a round driver",
    ] {
        assert!(err.contains(part), "{part}: {err}");
    }
    assert!(!f.executor().join("work/mirror.git").exists(), "{log}");
}

#[test_id(tnl6m9t)]
#[test]
fn an_attribution_job_run_by_the_worker_leaves_its_results_under_attr_results() {
    let f = delegating("exec-worker-attr");
    f.present_image();
    // What the batch pass leaves in the home for a rerun: its clone, its testenv and launcher.
    let home = f.executor().join("work");
    testkit::git(
        &home,
        &["clone", "-q", f.tree().to_str().unwrap(), "round-work"],
    );
    std::fs::create_dir_all(home.join("round-work/target/release")).unwrap();
    testkit::write_exe(
        home.join("round-work/target/release/testenv"),
        "#!/bin/sh\necho ok > \"$SPIRA_BATCH_RESULTS/a.result\"\n",
    );
    put(&home, "round-launcher.env");
    let (done, log) = attribute(&f, "artifacts");
    assert_eq!(done.trim(), "rc=0", "{log}");
    assert!(home.join("attr-results/j1/a.result").is_file(), "{log}");
    let refs = testkit::git(&home.join("mirror.git"), &["for-each-ref"]);
    assert!(refs.contains("attr-j1"), "removed beside reruns: {refs}");
    assert!(
        f.dir.path().join("spool/res/j1/a.result").is_file(),
        "{log}"
    );
}

#[test_id(tj9ma49)]
#[test]
fn a_policy_pass_run_by_the_worker_leaves_ci_result_where_fetch_reads_it() {
    for (name, pass) in [
        ("exec-worker-policy", None),
        ("exec-worker-policy-start", Some(PASS)),
    ] {
        let f = delegating(name);
        f.present_image();
        let policy = spira_config::check_policy::CheckPolicy::parse(
            REPO,
            "[[check]]\nname = \"fast\"\nargv = [\"true\"]\nimage = \"i\"\n[[round_check]]\nname = \"slow\"\nargv = [\"sh\", \"-c\", \"echo ran in $PWD\"]\nimage = \"img:1\"\nneeds = [\"sh\"]\n",
        )
        .unwrap();
        let spec = f.dir.path().join("policy-run.json");
        std::fs::write(&spec, serde_json::to_string(&policy.round_run()).unwrap()).unwrap();
        let args: Vec<&str> = pass.iter().flat_map(|p| ["--pass-id", p]).collect();
        let out = f.policy_run(&spec, &args);
        assert_eq!(out.status.code(), Some(0), "{}", said(&out));
        let results = f
            .executor()
            .join("work/round-work/.runtime/spira/batch-results");
        let ci = std::fs::read_to_string(results.join("ci.result")).unwrap();
        assert!(ci.starts_with("ok "), "{ci}");
        assert!(
            f.results().join("check.slow.result").is_file(),
            "{}",
            said(&out)
        );
        assert!(f.executor().join("work/round-script.sh").is_file());
    }
}

#[test_id(t2w5x9e)]
#[test]
fn the_worker_answers_image_as_the_adapter_verb_must() {
    let f = delegating("exec-worker-image");
    let out = f.image_check(REPO);
    let line = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(line.starts_with("absent "), "{}", said(&out));
    put(
        &f.executor().join("images"),
        line.split_whitespace().nth(1).unwrap(),
    );
    let out = f.image_check(REPO);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "present",
        "{}",
        said(&out)
    );
}

#[test_id(tu2jynu)]
#[test]
fn a_checkout_at_another_commit_than_the_jobs_is_refused_before_any_stage() {
    let f = delegating("exec-worker-head");
    f.present_image();
    put(&f.executor(), "wrong-commit");
    let out = f.run(&[]);
    let text = said(&out);
    let sent = testkit::git(&f.tree(), &["rev-parse", "HEAD"]);
    let held = testkit::git(&f.executor().join("trees/round"), &["rev-parse", "HEAD"]);
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(text.contains(&sent) && text.contains(&held), "{text}");
    assert!(
        !f.executor().join("work/round-script.log").exists(),
        "{text}"
    );
}

#[test_id(t8z5dba)]
#[test]
fn a_signal_to_the_worker_ends_the_pass_it_started() {
    let f = ready("exec-worker-signal");
    let out = f.run(&[]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    let sent = std::fs::read_to_string(f.executor().join("job.json")).unwrap();
    let mut job: serde_json::Value = serde_json::from_str(&sent).unwrap();
    job["ci_entry"] =
        "echo $$ > \"$HOME/entry.pid\"; touch \"$HOME/started\"; exec sleep 300".into();
    job["ci_image"] = "-".into();
    let (home, cargo) = (f.dir.path().join("pass"), f.dir.path().join("cargo"));
    for d in [&home, &cargo] {
        std::fs::create_dir_all(d).unwrap();
    }
    let tree = f.tree();
    let mut command = f.command(&[
        "worker",
        "batch",
        "--checkout",
        tree.to_str().unwrap(),
        "--home",
        home.to_str().unwrap(),
        "--cargo-home",
        cargo.to_str().unwrap(),
    ]);
    command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut worker = command.spawn().unwrap();
    std::io::Write::write_all(
        &mut worker.stdin.take().unwrap(),
        job.to_string().as_bytes(),
    )
    .unwrap();
    wait_for(&home.join("started"));
    let entry: i32 = std::fs::read_to_string(home.join("entry.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // SAFETY: signals a child this test spawned
    unsafe { libc::kill(worker.id() as i32, libc::SIGTERM) };
    assert_eq!(worker.wait().unwrap().code(), Some(128 + libc::SIGTERM));
    assert!(!home.join("round-pass.group").exists());
    // SAFETY: signal 0 sends nothing
    let alive = unsafe { libc::kill(entry, 0) } == 0;
    let stat = std::fs::read_to_string(
        Path::new(system_paths::PROC)
            .join(entry.to_string())
            .join("stat"),
    )
    .unwrap_or_default();
    assert!(
        !alive || stat.contains(") Z "),
        "the entry outlived the worker: {stat}"
    );
}

/// The job the controller sends, as a delegating adapter's `run` would hand it on.
fn sent_job(f: &Fixture) -> serde_json::Value {
    let out = f.run(&[]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    let sent = std::fs::read_to_string(f.executor().join("job.json")).unwrap();
    serde_json::from_str(&sent).unwrap()
}

#[test_id(tjiohz7)]
#[test]
fn a_harness_job_checks_out_its_commit_and_the_base_in_the_pass_home() {
    let f = ready("exec-worker-harness");
    let mut job = sent_job(&f);
    job["image_tag"] = serde_json::Value::Null;
    // No flake, so the harness round stops once it has checked out.
    testkit::git(&f.tree(), &["rm", "-q", "flake.nix", "flake.lock"]);
    testkit::git(&f.tree(), &["commit", "-q", "-m", "no flake"]);
    let commit = testkit::git(&f.tree(), &["rev-parse", "HEAD"]);
    job["commit"] = commit.clone().into();
    let base = f.dir.path().join("base");
    testkit::git(
        f.dir.path(),
        &["clone", "-q", f.tree().to_str().unwrap(), "base"],
    );
    testkit::git(&base, &["commit", "-q", "--allow-empty", "-m", "base"]);
    let (home, cargo) = (f.dir.path().join("pass"), f.dir.path().join("cargo"));
    std::fs::create_dir_all(cargo.join("bin")).unwrap();
    // The preflight asks only that there is a cargo; the pass ends before it would run one.
    testkit::write_exe(cargo.join("bin/cargo"), "#!/bin/sh\nexit 1\n");
    let tree = f.tree();
    let args = [
        "worker",
        "batch",
        "--checkout",
        tree.to_str().unwrap(),
        "--home",
        home.to_str().unwrap(),
        "--cargo-home",
        cargo.to_str().unwrap(),
    ];
    let run = |extra: &[&str]| {
        let mut all = args.to_vec();
        all.extend_from_slice(extra);
        let mut command = f.command(&all);
        command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = command.spawn().unwrap();
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), job.to_string().as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    let out = run(&[]);
    assert_eq!(out.status.code(), Some(2), "{}", said(&out));
    assert!(said(&out).contains("--base is missing"), "{}", said(&out));
    assert!(!home.exists(), "{}", said(&out));

    let out = run(&["--base", base.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(3), "{}", said(&out));
    assert!(said(&out).contains("flake.nix"), "{}", said(&out));
    let at = |dir: &Path, rev: &str| testkit::git(dir, &["rev-parse", rev]);
    assert_eq!(at(&home.join("round-work"), "HEAD"), commit);
    assert_eq!(
        at(&home.join("round-work"), "origin/base"),
        at(&base, "HEAD")
    );
}

#[test_id(tfxw75h)]
#[test]
fn a_host_setting_the_executors_config_lacks_is_refused_by_name() {
    let f = ready("exec-worker-config");
    let job = sent_job(&f);
    let config = std::fs::read_to_string(f.dir.path().join("config.toml")).unwrap();
    let without: String = config
        .lines()
        .filter(|l| !l.starts_with("round_vm_host_addr "))
        .map(|l| format!("{l}\n"))
        .collect();
    assert_ne!(without.lines().count(), config.lines().count());
    let lacking = f.dir.path().join("lacking.toml");
    std::fs::write(&lacking, without).unwrap();
    let (tree, home) = (f.tree(), f.dir.path().join("pass"));
    let mut command = f.command(&[
        "worker",
        "attr",
        "--checkout",
        tree.to_str().unwrap(),
        "--home",
        home.to_str().unwrap(),
    ]);
    command
        .env("SPIRA_TOML", &lacking)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = command.spawn().unwrap();
    let attr = serde_json::json!({"job": "j1", "name": "attr-j1", "suites": "a",
        "build": "unit", "toolchain": null, "contract": job["contract"]});
    std::io::Write::write_all(
        &mut child.stdin.take().unwrap(),
        attr.to_string().as_bytes(),
    )
    .unwrap();
    let out = child.wait_with_output().unwrap();
    let text = said(&out);
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(text.to_lowercase().contains("round_vm_host_addr"), "{text}");
    assert!(!home.exists(), "{text}");
}

/// One pass's cache stanza as the round script runs it: its own `sccache_begin` and `sccache_end`,
/// then it holds until the test says `go` in its home.
fn cache_pass(home: &Path, wrapper: &Path) -> std::process::Child {
    std::fs::create_dir_all(home.join("round-scratch/tmp")).unwrap();
    let script = format!(
        r#"set -Eeuo pipefail
export HOME="$1" RUSTC_WRAPPER="$2" SCCACHE_IGNORE_SERVER_IO_ERROR=1
export TMPDIR="$HOME/round-scratch/tmp" SCCACHE_DIR="$HOME/sccache-dir" SCCACHE_ERROR_LOG="$HOME/sccache-error.log"
{functions}
trap sccache_end EXIT
if sccache_begin; then mode=with; else mode=without; echo "round-vm: sccache server would not start; building WITHOUT sccache (cold, slower)" >&2; fi
echo "$mode" > "$HOME/mode"
echo "${{SCCACHE_SERVER_PORT:-}}" > "$HOME/port"
touch "$HOME/up"
while [ ! -e "$HOME/go" ]; do sleep 0.05; done
"#,
        functions = round_vm::run::SCCACHE_SERVER_FNS
    );
    let file = home.with_extension("sh");
    std::fs::write(&file, script).unwrap();
    Command::new("bash")
        .env_cleared()
        .env("PATH", std::env::var_os("PATH").unwrap())
        // A harness build's guard, which the round's own server must shed.
        .env(
            spira_config::build::NO_SERVER.0,
            spira_config::build::NO_SERVER.1,
        )
        .arg(&file)
        .arg(home)
        .arg(wrapper)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::fs::File::create(home.with_extension("log")).unwrap())
        .spawn()
        .unwrap()
}

fn log_of(home: &Path) -> String {
    std::fs::read_to_string(home.with_extension("log")).unwrap_or_default()
}

fn assert_caching(home: &Path) {
    wait_for(&home.join("up"));
    let mode = std::fs::read_to_string(home.join("mode")).unwrap();
    assert_eq!(mode.trim(), "with", "{}", log_of(home));
}

fn sccache_on_path() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|d| d.join("sccache"))
        .find(|p| p.is_file())
        .expect("a sccache on PATH")
}

fn port_of(home: &Path) -> u16 {
    std::fs::read_to_string(home.join("port"))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

fn listening(port: u16) -> bool {
    std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
}

/// Stopped means no listener while this test holds the port's claim lock; a port another pass has claimed is not ours.
fn stopped(port: u16) -> bool {
    let probe = r#"exec 9>"/tmp/spira-sccache-port-$1"; flock -n 9 || exit 99; ! (exec 3<>"/dev/tcp/127.0.0.1/$1") 2>/dev/null"#;
    let status = Command::new("bash")
        .args(["-c", probe, "probe", &port.to_string()])
        .status()
        .unwrap();
    matches!(status.code(), Some(0) | Some(99))
}

fn finish(home: &Path, mut pass: std::process::Child) -> String {
    put(home, "go");
    assert!(pass.wait().unwrap().success(), "{}", log_of(home));
    log_of(home)
}

#[test_id(tcs1dp1)]
#[test]
fn a_pass_with_a_home_longer_than_a_socket_path_starts_its_cache_server() {
    let dir = testkit::TempDir::new("cache-deep");
    let home = dir.path().join("h".repeat(220));
    let pass = cache_pass(&home, &sccache_on_path());
    assert_caching(&home);
    assert!(listening(port_of(&home)));
    let out = finish(&home, pass);
    assert!(out.contains("round-vm: sccache server started"), "{out}");
    assert!(!out.contains("WITHOUT sccache"), "{out}");
    assert!(stopped(port_of(&home)));
}

fn two_passes_on_one_host(tag: &str, home_name_len: usize) {
    let dir = testkit::TempDir::new(tag);
    let wrapper = sccache_on_path();
    let homes: Vec<PathBuf> = ["a", "b"]
        .iter()
        .map(|n| dir.path().join(format!("{n}{}", "h".repeat(home_name_len))))
        .collect();
    let mut passes: Vec<_> = homes.iter().map(|h| cache_pass(h, &wrapper)).collect();
    for h in &homes {
        assert_caching(h);
    }
    let (pa, pb) = (port_of(&homes[0]), port_of(&homes[1]));
    assert_ne!(pa, pb);
    assert!(listening(pa) && listening(pb));
    let second = passes.pop().unwrap();
    let first = passes.pop().unwrap();
    let out = finish(&homes[0], first);
    assert!(out.contains("round-vm: sccache server started"), "{out}");
    assert!(stopped(pa), "the first pass stops its own server");
    assert!(
        listening(pb),
        "the second pass's server outlives the first pass"
    );
    let out = finish(&homes[1], second);
    assert!(!out.contains("WITHOUT sccache"), "{out}");
    assert!(stopped(pb));
}

#[test_id(tcs2sh2)]
#[test]
fn two_passes_on_one_host_each_run_their_own_cache_server_and_stop_only_it() {
    two_passes_on_one_host("cache-two-short", 3);
}

#[test_id(tcs3dp3)]
#[test]
fn two_passes_with_deep_homes_each_run_their_own_cache_server_and_stop_only_it() {
    two_passes_on_one_host("cache-two-deep", 220);
}

#[test_id(tcs4fb4)]
#[test]
fn a_cache_server_that_cannot_start_is_tried_twice_then_the_pass_builds_without_it() {
    let dir = testkit::TempDir::new("cache-refused");
    let home = dir.path().join("pass");
    let wrapper = dir.path().join("sccache");
    testkit::write_exe(&wrapper, "#!/bin/sh\necho \"refused $1\" >&2\nexit 1\n");
    let pass = cache_pass(&home, &wrapper);
    wait_for(&home.join("up"));
    let out = finish(&home, pass);
    assert!(
        out.contains("sccache server start failed (attempt 1)"),
        "{out}"
    );
    assert!(
        out.contains("sccache server start failed (attempt 2)"),
        "{out}"
    );
    assert!(
        out.contains("building WITHOUT sccache (cold, slower)"),
        "{out}"
    );
    assert!(!out.contains("server started"), "{out}");
}

/// A commit that names the image in a file this binary holds another copy of, and the fake
/// `cargo` that "builds" its testenv: the built one names every image `retagged`.
fn renaming_commit(f: &Fixture) {
    let naming = f.tree().join("spira-config/src/recipe.rs");
    let text = std::fs::read_to_string(&naming).unwrap();
    std::fs::write(&naming, format!("{text}\n// renamed\n")).unwrap();
    testkit::git(&f.tree(), &["commit", "-qam", "rename"]);
    testkit::write_exe(
        f.controller().join("bin/cargo"),
        &format!(
            r#"#!/bin/sh
echo "$@" >> {calls:?}
[ ! -e {fails:?} ] || {{ echo "it does not compile" >&2; exit 101; }}
while [ $# -gt 0 ]; do [ "$1" != --target-dir ] || target=$2; shift; done
mkdir -p "$target/release"
printf '#!/bin/sh\necho retagged\n' > "$target/release/testenv"
chmod +x "$target/release/testenv"
"#,
            calls = f.controller().join("cargo-calls"),
            fails = f.controller().join("cargo-fails"),
        ),
    );
}

#[test_id(tc9leo4)]
#[test]
fn a_commit_that_names_its_image_differently_is_asked_of_its_own_testenv_built_once() {
    let f = Fixture::new("exec-renamed");
    renaming_commit(&f);
    let unbuilt = f.image_check(REPO);
    assert_eq!(unbuilt.status.code(), Some(2), "{}", said(&unbuilt));
    assert!(
        !f.controller().join("cargo-calls").exists(),
        "a check not asked to build compiled"
    );
    let absent = f.image_build_check(REPO);
    assert_eq!(
        String::from_utf8_lossy(&absent.stdout).trim(),
        format!("absent retagged executor={}", f.adapter().display()),
        "{}",
        said(&absent)
    );
    put(&f.executor().join("images"), "retagged");
    let present = f.image_check(REPO);
    assert_eq!(
        String::from_utf8_lossy(&present.stdout).trim(),
        "present",
        "{}",
        said(&present)
    );
    let builds = std::fs::read_to_string(f.controller().join("cargo-calls")).unwrap();
    assert_eq!(builds.lines().count(), 1, "{builds}");
}

#[test_id(t8d6uqp)]
#[test]
fn a_commit_whose_testenv_does_not_build_cannot_be_told_and_says_why() {
    let f = Fixture::new("exec-renamed-broken");
    renaming_commit(&f);
    put(&f.controller(), "cargo-fails");
    let out = f.image_build_check(REPO);
    assert_eq!(out.status.code(), Some(2), "{}", said(&out));
    let said = said(&out);
    assert!(
        said.contains("cannot tell") && said.contains("it does not compile"),
        "{said}"
    );
}

#[test_id(txtym6q)]
#[test]
fn a_tree_that_carries_no_harness_needs_no_testenv_image() {
    let f = Fixture::new("exec-foreign");
    testkit::git(
        &f.tree(),
        &["rm", "-q", spira_config::recipe::CONTAINERFILE],
    );
    testkit::git(&f.tree(), &["commit", "-qm", "foreign"]);
    let out = f.image_check(REPO);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "present",
        "{}",
        said(&out)
    );
}
