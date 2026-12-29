//! The entry of a profiled pass run by bash against a synthetic runtime client: what it refuses
//! before any check, and what a check can reach when it runs.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::Instant;
use testkit::ClearedEnv as _;

use round_vm::host::{LocalRemote, SignalBounds};
use round_vm::policy_run::{entry, executor_entry};
use round_vm::run::{BatchJob, Remote};
use spira_config::check_policy::{digest_path, CheckPolicy, RoundRun};
use spira_config::container_backend::Backend;

/// The deadline on a marker the system under test leaves; it only bounds a hang.
const CAP: std::time::Duration = std::time::Duration::from_secs(60);

pub const IMAGE: &str =
    "img@sha256:1111111111111111111111111111111111111111111111111111111111111111";

/// Answers `pull`, `info` and `image inspect` from marker files and runs a `run`'s argv natively in the
/// directory mounted at `/work`, with mount targets rewritten to their sources. The user
/// namespace is modelled: the bind sources belong to guest UID `guest-owner` (else 0), the
/// image's default user is 0, and any other identity reads only what others may read. The
/// marker `no-access` denies every identity.
const FAKE_CLIENT: &str = r#"#!/bin/sh
[ "$1" = -H ] && shift 2
case $1 in
  pull|kill) exit 0 ;;
  container) for id; do :; done; [ -e "$HOME/container-$id" ] && { echo "$id"; exit 0; }
      echo "Error: no such container $id" >&2; exit 1 ;;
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
all="$*"
shift
owner=$(cat "$HOME/guest-owner" 2>/dev/null || echo 0)
user=0; entry=; cidfile=; mounts=; vars=
while [ $# -gt 0 ]; do
  case $1 in
    --cidfile) cidfile=$2; shift 2 ;;
    --user) user=${2%:*}; shift 2 ;;
    --entrypoint) entry=$2; shift 2 ;;
    --rm|--pull=*|--http-proxy=*) shift ;;
    -v) src=${2%%:*}; dst=${2#*:}; dst=${dst%%:*}; mounts="$mounts $dst=$src"
        [ "$dst" = /work ] && tree=$src; shift 2 ;;
    -e) vars="$vars $2"; shift 2 ;;
    --*|-w) shift 2 ;;
    *) break ;;
  esac
done
image=$1; shift
if [ "$entry" = stat ]; then
  case $image in bare@*) echo "stat: executable file not found" >&2; exit 127 ;; esac
  [ -e "$HOME/stat-fails" ] && { echo "stat: cannot start the container" >&2; exit 125; }
  [ -e "$HOME/stat-garbled" ] && { echo "nobody"; exit 0; }
  echo "$owner:$owner"; exit 0
fi
[ -n "$entry" ] || echo "$all" >> "$HOME/runs"
host() { for m in $mounts; do [ "${m%%=*}" = "$1" ] && { echo "${m#*=}"; return; }; done; printf '%s\n' "$1"; }
for m in $mounts; do
  if [ -e "$HOME/no-access" ] || { [ "$user" != "$owner" ] && [ -n "$(find "${m#*=}" ! -type l ! -perm -o=r -print -quit)" ]; }; then
    echo "open ${m%%=*}: Permission denied" >&2; exit 1
  fi
done
for v in $vars; do export "${v%%=*}=$(host "${v#*=}")"; done
n=$#
while [ "$n" -gt 0 ]; do a=$(host "$1"; echo .); a=${a%??}; shift; set -- "$@" "$a"; n=$((n-1)); done
cd "$tree" || exit 125
[ -n "$entry" ] && exec "$entry" "$@"
: > "$HOME/container-c$$"
[ -z "$cidfile" ] || echo "c$$" > "$cidfile"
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
    pub fn tree(&self) -> PathBuf {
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
            .env_cleared()
            .env("HOME", self.home.path())
            .env(
                "PATH",
                format!("{}:{}", self.path("bin").display(), testkit::script_path()),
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

/// The pass home's mirror of its own tree, which `git://` reaches without a daemon.
fn mirror(p: &Pass) -> String {
    let tree = p.tree();
    let commit = testkit::git(&tree, &["rev-parse", "HEAD"]);
    testkit::git(&tree, &["update-ref", "refs/rounds/cancelled", &commit]);
    std::fs::rename(&tree, p.path("origin")).unwrap();
    std::fs::write(
        p.path(".gitconfig"),
        format!(
            "[url \"file://{}\"]\n\tinsteadOf = git://mirror:1/mirror.git\n",
            p.path("origin").display()
        ),
    )
    .unwrap();
    commit
}

fn host_job(p: &Pass, backend: &str, entry: &str, commit: String) -> BatchJob {
    BatchJob {
        host_addr: "mirror".into(),
        mirror_port: 1,
        suites: None,
        maxpar: 1,
        toolchain: None,
        components: vec![],
        cache_home: None,
        testenv_registry: None,
        resume_url: None,
        resume_pass: None,
        setup_alarm_secs: 0,
        cap_secs: 600,
        testenv_limits: String::new(),
        pids_limit: 100,
        testenv_network: spira_config::testenv_network::Network::Default,
        testenv_security: spira_config::testenv_security::FixtureSecurity::Builtin,
        tailscale: true,
        post_guard_secs: 0,
        ctr_fit_secs: 5,
        lint: false,
        image_tag: None,
        ssh_log: p.path("ssh.log"),
        round_ref: "refs/rounds/cancelled".into(),
        round_sha: commit,
        ci_entry: Some(format!(
            "export PATH={}:$PATH\n{entry}",
            p.path("bin").display()
        )),
        ci_image: Some(round_vm::run::ON_HOST.into()),
        ci_workdir: None,
        fences: String::new(),
        deny_list: String::new(),
        only: String::new(),
        round_batch: String::new(),
        members: vec![],
        upgrade_members: Vec::new(),
        sccache_endpoint: String::new(),
        check_sccache_endpoint: String::new(),
        container: Backend::parse(backend, "unix:///synthetic").unwrap(),
        cancel: Default::default(),
    }
}

fn containers(p: &Pass) -> Vec<String> {
    let mut held: Vec<String> = std::fs::read_dir(p.path(""))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("container-"))
        .collect();
    held.sort();
    held
}

/// A check with no `timeout`, still running when the host pass is cancelled.
fn cancelled_host_pass(build: fn(&RoundRun) -> String, backend: &str, isolation: &str) {
    let p = Pass::new("isolation-cancel");
    let commit = mirror(&p);
    let check = serde_json::to_string("touch \"$HOME/check-running\"; exec sleep 300").unwrap();
    let policy = CheckPolicy::parse(
        "r",
        &format!(
            "{isolation}[[check]]\nname = \"fast\"\nargv = [\"true\"]\nimage = \"{IMAGE}\"\n[[round_check]]\nname = \"slow\"\nargv = [\"sh\", \"-c\", {check}]\nimage = \"{IMAGE}\"\n"
        ),
    )
    .unwrap();
    std::fs::write(p.path("container-unrelated"), "").unwrap();
    let job = host_job(&p, backend, &build(&policy.round_run()), commit);
    let remote = LocalRemote { home: p.path("") };
    let (running, rc) = std::thread::scope(|sc| {
        let pass = sc.spawn(|| remote.run_batch("", &job));
        let running = testkit::await_file(&p.path("check-running"), CAP, |_| {
            (p.path("check-running").exists() || pass.is_finished()).then(|| containers(&p))
        });
        job.cancel.raise();
        (running, pass.join().unwrap())
    });
    let said = p.read("round-batch.err");
    assert_eq!(running.len(), 2, "the check never ran: {rc:?} {said}");
    assert_eq!(
        containers(&p),
        ["container-unrelated"],
        "{backend} {isolation}: {said}"
    );
}

#[test_id(t1m1cpe)]
#[test]
fn a_cancelled_host_pass_leaves_no_container_of_an_untimed_check_and_keeps_any_other() {
    for build in [entry, executor_entry] {
        for backend in ["podman", "docker"] {
            for isolation in ["isolation = \"offline\"\n", ""] {
                cancelled_host_pass(build, backend, isolation);
            }
        }
    }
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

const FIXTURE_CHECK: &str =
    "cat committed && cat \"$SPIRA_FIXTURE_DATA\" && echo mine > own && cat own";

/// A pass whose bind sources a guest UID other than the image's default user owns, with its
/// delivered fixture, and the run it makes.
fn mapped_pass() -> (Pass, RoundRun) {
    let p = Pass::new("isolation-mapped");
    std::fs::write(p.path("guest-owner"), "1000").unwrap();
    std::fs::create_dir(p.path("round-fixtures")).unwrap();
    let fixture = p.path("round-fixtures/data");
    std::fs::write(&fixture, "fixed").unwrap();
    std::fs::set_permissions(&fixture, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::os::unix::fs::symlink(testkit::bin_exe("round-vm"), p.path("bin/round-vm")).unwrap();
    let check = serde_json::to_string(FIXTURE_CHECK).unwrap();
    let digest = digest_path(&fixture).unwrap();
    let policy = CheckPolicy::parse(
        "r",
        &format!(
            "isolation = \"offline\"\n[[check]]\nname = \"fast\"\nargv = [\"true\"]\nimage = \"{IMAGE}\"\n[[round_check]]\nname = \"slow\"\nargv = [\"sh\", \"-c\", {check}]\nimage = \"{IMAGE}\"\nfixtures = [\"data\"]\ntimeout = 60\n[[fixture]]\nname = \"data\"\npath = \"{}\"\nsha256 = \"{digest}\"\n",
            fixture.display()
        ),
    )
    .unwrap();
    (p, policy.round_run())
}

#[test_id(tbkfw4q)]
#[test]
fn under_umask_077_a_check_reads_and_writes_its_copy_when_another_guest_uid_owns_it() {
    for build in [entry, executor_entry] {
        for backend in ["podman", "docker"] {
            let (p, run) = mapped_pass();
            let o = p.bash(backend, &format!("umask 077\n{}", build(&run)));
            let out = p.result("check.slow.out").unwrap_or_default();
            assert!(o.status.success(), "{out} / {}", said(&o));
            assert_eq!(out, "yesfixedmine\n", "{}", said(&o));
            assert!(
                p.read("runs").contains("--user 1000:1000"),
                "{}",
                p.read("runs")
            );
            assert!(!p.path("round-isolated").exists(), "the copy is removed");
        }
    }
}

#[test_id(tw0fu36)]
#[test]
fn a_copy_no_identity_can_be_given_access_to_runs_no_check_and_names_the_cause() {
    for build in [entry, executor_entry] {
        for backend in ["podman", "docker"] {
            let (p, run) = mapped_pass();
            std::fs::write(p.path("no-access"), "").unwrap();
            let o = p.bash(backend, &format!("umask 077\n{}", build(&run)));
            assert_refused(&p, &o, "Permission denied");
            let why = p.result("isolation.refused").unwrap_or_default();
            assert!(why.contains("1000:1000"), "{why}");
        }
    }
}

/// Runs the VM entry on a mapped pass that `broken` has spoiled and requires a refusal.
fn refused(broken: impl Fn(&Pass), cause: &str) {
    for backend in ["podman", "docker"] {
        let (p, run) = mapped_pass();
        broken(&p);
        let o = p.bash(backend, &entry(&run));
        assert_refused(&p, &o, cause);
    }
}

#[test_id(ts2mdq0)]
#[test]
fn an_identity_that_cannot_read_a_fixture_or_write_the_copy_runs_no_check() {
    refused(
        |p| std::fs::remove_file(p.path("round-fixtures/data")).unwrap(),
        "cannot read and write",
    );
    refused(
        |p| {
            std::fs::create_dir(p.tree().join(".round-vm-probe")).unwrap();
            std::fs::write(p.tree().join(".round-vm-probe/keep"), "").unwrap();
            testkit::git(&p.tree(), &["add", ".round-vm-probe"]);
            testkit::git(&p.tree(), &["commit", "-qm", "unwritable"]);
        },
        "cannot read and write",
    );
}

#[test_id(t14sqi9)]
#[test]
fn a_copy_that_cannot_be_made_or_asked_about_runs_no_check_and_names_the_cause() {
    refused(
        |p| std::fs::remove_dir_all(p.tree().join(".git")).unwrap(),
        "cannot make a private copy",
    );
    let marker = |name: &'static str| move |p: &Pass| std::fs::write(p.path(name), "").unwrap();
    refused(marker("stat-fails"), "cannot start the container");
    refused(marker("stat-garbled"), "it answered nobody");
}

#[test_id(tv1m566)]
#[test]
fn an_image_that_cannot_run_stat_leaves_the_probe_to_another_checks_image() {
    let bare = "bare@sha256:2222222222222222222222222222222222222222222222222222222222222222";
    let p = Pass::new("isolation-bare");
    std::fs::write(p.path("guest-owner"), "1000").unwrap();
    let policy = CheckPolicy::parse(
        "r",
        &format!(
            "isolation = \"offline\"\n[[check]]\nname = \"fast\"\nargv = [\"true\"]\nimage = \"{IMAGE}\"\n[[round_check]]\nname = \"bare\"\nargv = [\"true\"]\nimage = \"{bare}\"\n[[round_check]]\nname = \"slow\"\nargv = [\"cat\", \"committed\"]\nimage = \"{IMAGE}\"\n"
        ),
    )
    .unwrap();
    let o = p.bash(
        "podman",
        &format!("umask 077\n{}", entry(&policy.round_run())),
    );
    assert!(o.status.success(), "{}", said(&o));
    assert_eq!(p.result("check.slow.out").unwrap_or_default(), "yes");
}

#[test_id(tpm285i)]
#[test]
fn a_signalled_pass_does_not_wait_on_a_daemon_that_hangs_and_says_the_container_is_left() {
    let p = Pass::new("isolation-hung");
    let records = p.path("round-containers");
    std::fs::create_dir_all(&records).unwrap();
    std::fs::create_dir_all(p.path("hung")).unwrap();
    let (asked, hold) = (p.path("asked"), p.path("hold"));
    std::fs::write(&hold, "").unwrap();
    // Names its process, then answers only once `hold` goes with the fixture, or after `CAP`.
    testkit::write_exe(
        p.path("hung/podman"),
        &format!(
            "#!/bin/sh\necho $$ > '{asked}.new' && mv '{asked}.new' '{asked}'\nn=0\nwhile [ -e '{}' ] && [ $n -lt {} ]; do sleep 0.1; n=$((n+1)); done\n",
            hold.display(),
            CAP.as_secs() * 10,
            asked = asked.display(),
        ),
    );
    std::fs::write(
        records.join("slow.abc123"),
        format!(
            "export SPIRA_CONTAINER_BACKEND=podman PATH={}:{}\n",
            p.path("hung").display(),
            testkit::script_path()
        ),
    )
    .unwrap();
    std::fs::write(records.join("slow.abc123.cid"), "c9\n").unwrap();
    std::fs::write(p.path("round-pass.group"), "999999999 1 7\n").unwrap();
    let remote = LocalRemote { home: p.path("") };
    let (results, scratch) = (p.path("salvaged"), p.path("scratch"));
    // The daemon never answers, so any reap bound gives the same verdict.
    let bounds = SignalBounds {
        reap: std::time::Duration::from_millis(100),
        copy_by: Instant::now() + CAP,
    };
    remote.end_signalled_pass_within(7, &results, &scratch, bounds);
    let daemon = testkit::await_file(&asked, CAP, |f| {
        std::fs::read_to_string(f).ok()?.trim().parse::<u32>().ok()
    });
    assert!(testkit::alive(daemon), "the pass waited on the hung daemon");
    let left = std::fs::read_to_string(results.join("check.slow.unremoved")).unwrap_or_default();
    assert!(
        left.starts_with("c9\n") && left.contains("not confirmed"),
        "{left:?}"
    );
    assert!(
        records.join("slow.abc123").exists(),
        "the record is dropped"
    );
}
