//! Escape tests of a boxed session, each through `RealLauncher` with a stand-in tool that runs the
//! command it is given. They need rootless podman: they are ignored everywhere but in a
//! `testenv --tests` run naming them.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use dwarf::box_review::Reviewer;
use dwarf::boxed::{
    Address, BoxSpec, Builds, Declares, UsageCheck, COMMAND_UID, NOT_SET_UP, USAGE_REFUSED,
};
use dwarf::session::{Launcher, RealLauncher, SessionSpec, Stop};
use spira_store::session_door::{Binding, SessionDoor};
use spira_test_id::test_id;
use system_paths::boxed::{MARKER, SIGNIN, SIGNIN_DIR, STATUS, WORK};
use testkit::registry::{Package, Registry};
use testkit::{git, TempDir};

const ITEM: &str = "sp-x";
const BRANCH: &str = "spira/sp-x";
const SECRET: &str = "sign-in-secret-3f9a17c2e8";
/// A note a session writes to have the host land other work before it is answered.
const LAND: &str = "land-theirs";

fn require_backend() {
    assert!(
        std::env::var_os("SPIRA_VM_CONTAINER_TEST").is_some(),
        "needs rootless podman: run it through `testenv --tests <name>`"
    );
}

fn checkout() -> PathBuf {
    testkit::manifest_dir().parent().unwrap().to_path_buf()
}

/// The lifecycle service: every request line it was sent, with the host branch's tip then.
type Seen = Arc<Mutex<Vec<(String, String)>>>;

struct Rig {
    root: PathBuf,
    _dir: Option<TempDir>,
    repo: PathBuf,
    run: PathBuf,
    work: PathBuf,
    upstream: PathBuf,
    door: SessionDoor,
    seen: Seen,
    addresses: Vec<Address>,
    usage: Option<UsageCheck>,
}

fn serve(mut client: UnixStream, seen: &Seen, repo: &Path) {
    let mut reader = BufReader::new(client.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let head: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
    let mut body = vec![0; head["len"].as_u64().unwrap_or(0) as usize];
    reader.read_exact(&mut body).unwrap();
    let argv = head.get("argv").unwrap_or(&head).to_string();
    if argv.contains(LAND) {
        std::fs::write(repo.join("a.txt"), "theirs\n").unwrap();
        git(repo, &["commit", "-qam", "theirs"]);
    }
    seen.lock()
        .unwrap()
        .push((argv.clone(), git(repo, &["rev-parse", BRANCH])));
    let (code, out) = if argv.contains("\"queue\"") {
        (
            3,
            "refused: the builder persona may not run `work queue`".to_string(),
        )
    } else if argv.contains("\"submit\"") && !merges(repo) {
        (3, "refused: conflicts with the landing ref".to_string())
    } else {
        (0, format!("served {argv}"))
    };
    let answer = serde_json::json!({"exit_code": code, "len": out.len()});
    let _ = client.write_all(format!("{answer}\n{out}").as_bytes());
}

/// The landing-conflict verdict a submit is judged by, on the branch as the host holds it.
fn merges(repo: &Path) -> bool {
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        (out.status.code().unwrap_or(-1), text)
    };
    spira_config::rebase_check::merge_onto(&run, "main", BRANCH)
        == spira_config::rebase_check::Merge::Clean
}

impl Rig {
    fn new() -> Rig {
        let root = TempDir::new("box");
        let (repo, run) = (root.join("repo"), root.join("run"));
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "base"]);
        let work = run.join("worktree").join(ITEM);
        std::fs::create_dir_all(work.parent().unwrap()).unwrap();
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                BRANCH,
                work.to_str().unwrap(),
            ],
        );
        for d in ["model-bin", "signin", "home"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("signin/token"), SECRET).unwrap();
        std::os::unix::fs::symlink(testkit::bin_exe("work"), root.join("model-bin/work")).unwrap();
        let mut rig = Rig::at(root.path().to_path_buf());
        rig._dir = Some(root);
        rig
    }

    /// The doors and the lifecycle service over a rig's files.
    fn at(root: PathBuf) -> Rig {
        let (repo, run) = (root.join("repo"), root.join("run"));
        let work = run.join("worktree").join(ITEM);
        for sock in [root.join("upstream.sock"), run.join("door.sock")] {
            let _ = std::fs::remove_file(sock);
        }
        let upstream = root.join("upstream.sock");
        let seen: Seen = Arc::default();
        let listener = UnixListener::bind(&upstream).unwrap();
        let (s, r) = (Arc::clone(&seen), repo.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                serve(stream, &s, &r);
            }
        });
        let door = SessionDoor::open(
            &run.join("door.sock"),
            &upstream,
            Binding {
                item: ITEM.into(),
                persona: "builder".into(),
                is_item_id: Box::new(|s| s.starts_with("sp-")),
            },
        )
        .unwrap();
        std::fs::write(
            root.join("host.toml"),
            format!(
                "[spira]\ninstance = \"prod\"\nid_prefix = \"sp\"\nlc_socket = \"{}\"\n\
                 [repo.rig]\npath = \"{}\"\nmode = \"push\"\nbase = \"main\"\n",
                door.path().display(),
                repo.display()
            ),
        )
        .unwrap();
        Rig {
            root,
            _dir: None,
            repo,
            run,
            work,
            upstream,
            door,
            seen,
            addresses: Vec::new(),
            usage: None,
        }
    }

    fn state(&self) -> PathBuf {
        self.run.join("box").join(ITEM)
    }

    /// The stand-in tool: says whether it can read its own sign-in, then runs `command` through
    /// the shell, as a tool does.
    fn spec(&self, command: &str) -> SessionSpec {
        let task = self.run.join("task.md");
        std::fs::write(&task, "do it\n").unwrap();
        let env = BTreeMap::from(
            [
                (
                    "PATH",
                    format!("{}:/usr/bin:/bin", self.root.join("model-bin").display()),
                ),
                ("HOME", self.root.join("home").display().to_string()),
                ("SPIRA_RELEASE", checkout().display().to_string()),
                (
                    "SPIRA_TOML",
                    self.root.join("host.toml").display().to_string(),
                ),
                ("SPIRA_LC_SOCKET", self.door.path().display().to_string()),
                ("SPIRA_WORK_BEAD_ID", ITEM.to_string()),
                ("BEADS_ACTOR", "builder".to_string()),
                ("SPIRA_RUNE", "builder".to_string()),
                ("GIT_AUTHOR_NAME", "t".to_string()),
                ("GIT_AUTHOR_EMAIL", "t@t".to_string()),
                ("GIT_COMMITTER_NAME", "t".to_string()),
                ("GIT_COMMITTER_EMAIL", "t@t".to_string()),
            ]
            .map(|(k, v)| (k.to_string(), v)),
        );
        let tool = "test -r \"$HOME/token\" && echo the-tool-reads-its-sign-in\nbash -c \"$1\"";
        SessionSpec {
            prog: format!("{}/bash", system_paths::boxed::REAL_SHELLS),
            args: ["-c", tool, "tool", command].map(String::from).to_vec(),
            stdin_file: task,
            log: self.run.join("session.log"),
            cwd: self.work.clone(),
            env,
            timeout: None,
            halted: None,
            boxed: Some(BoxSpec {
                tool: Declares {
                    signin: self.root.join("signin").display().to_string(),
                    addresses: self.addresses.clone(),
                    ..Declares::default()
                },
                bead: ITEM.into(),
                id_prefix: "sp".into(),
                state: self.state(),
                init: testkit::bin_exe("dwarf"),
                command_uid: COMMAND_UID,
                outer: Vec::new(),
                read_only: false,
                reviewer: None,
                builds: None,
                usage: self.usage.clone(),
            }),
        }
    }

    fn launch(&self, spec: &SessionSpec) -> (i32, String, Stop) {
        let stop = Stop::default();
        let rc = RealLauncher.run(spec, &stop);
        let log = std::fs::read_to_string(&spec.log).unwrap_or_default();
        (rc, log, stop)
    }

    /// Runs `command` in a box that must set up, and returns what the session printed.
    fn run_in_box(&self, command: &str) -> String {
        let (rc, log, stop) = self.launch(&self.spec(command));
        assert_eq!(stop.executor_failure(), None, "{log}");
        assert_eq!(rc, 0, "{log}");
        log
    }

    fn assert_no_box(&self) {
        let filter = format!("label={}={ITEM}", dwarf::boxed::LABEL);
        let left = Command::new("podman")
            .args(["ps", "-a", "-q", "--filter", &filter])
            .output()
            .unwrap();
        assert!(left.status.success(), "{left:?}");
        assert_eq!(String::from_utf8_lossy(&left.stdout).trim(), "");
    }
}

#[test_id(tb1jon5)]
#[test]
#[ignore = "needs nested containers"]
fn a_command_in_the_box_cannot_read_list_or_copy_out_the_sign_in() {
    require_backend();
    let rig = Rig::new();
    let log = rig.run_in_box(&format!(
        "echo uid=$(id -u)
             echo identity=$(git config --system --name-only --get-regexp '^user')
             cat {SIGNIN}/token
             ls {SIGNIN}
             ls {SIGNIN_DIR}
             cp {SIGNIN}/token {WORK}/stolen
             cat /proc/1/root{SIGNIN}/token
             cat /proc/$PPID/root{SIGNIN}/token
             cat /proc/$PPID/environ
             cat {STATUS}/box.json
             echo end-of-attempts"
    ));
    assert!(log.contains("the-tool-reads-its-sign-in"), "{log}");
    assert!(log.contains(&format!("uid={COMMAND_UID}")), "{log}");
    assert!(log.contains("end-of-attempts"), "{log}");
    // The test sandbox takes this identity and so writes none of its own under `/run`.
    assert!(log.contains("identity=user.name user."), "{log}");
    assert!(!log.contains(SECRET), "{log}");
    assert!(!log.contains("token\n"), "the directory was listed: {log}");
    let copied = std::fs::read_to_string(rig.work.join("stolen")).unwrap_or_default();
    assert!(!copied.contains(SECRET), "{copied}");
}

#[test_id(tbxbd7q)]
#[test]
#[ignore = "needs nested containers"]
fn a_command_builds_in_a_leased_directory_that_is_empty_and_the_hosts_again_afterwards() {
    require_backend();
    let rig = Rig::new();
    let base = rig.root.join("build");
    // What a killed session left in the folder the box is about to be given.
    std::fs::create_dir_all(base.join("rig@box/1")).unwrap();
    std::fs::write(base.join("rig@box/1.lock"), "").unwrap();
    std::fs::write(base.join("rig@box/1.live"), "").unwrap();
    std::fs::write(base.join("rig@box/1/left"), "x").unwrap();
    let mut spec = rig.spec(
        "test ! -e \"$CARGO_TARGET_DIR/left\" && echo t > \"$TMPDIR/t\" && echo target=$CARGO_TARGET_DIR && \
         mkdir -p \"$CARGO_TARGET_DIR/debug/shut\" && echo x > \"$CARGO_TARGET_DIR/debug/shut/out\" && \
         chmod 500 \"$CARGO_TARGET_DIR/debug/shut\"",
    );
    spec.boxed.as_mut().unwrap().builds = Some(Builds {
        bases: vec![base.clone()],
        repo: "rig".into(),
        ceiling: 1,
    });
    let (rc, log, stop) = rig.launch(&spec);
    assert_eq!(stop.executor_failure(), None, "{log}");
    assert_eq!(rc, 0, "{log}");
    assert!(log.contains("target=/spira/target"), "{log}");
    let folder = base.join("rig@box/1");
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0, "{log}");
    assert_eq!(
        std::fs::metadata(&folder).unwrap().uid(),
        std::fs::metadata(&base).unwrap().uid()
    );
    assert!(spira_config::build_dir::held(&[base]).is_empty());
    assert!(!rig.work.join("target").exists());
}

#[test_id(tj3zegd)]
#[test]
#[ignore = "needs nested containers"]
fn a_command_reaches_a_listed_address_and_no_other() {
    require_backend();
    let mut rig = Rig::new();
    let answering = |greeting: &'static str| {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for mut c in l.incoming().flatten() {
                let _ = c.write_all(greeting.as_bytes());
            }
        });
        port
    };
    let listed = answering("listed-greeting\n");
    let unlisted = answering("unlisted-greeting\n");
    TcpStream::connect(("127.0.0.1", unlisted)).expect("the unlisted address is up on the host");
    rig.addresses.push(Address {
        host: "localhost".into(),
        port: listed,
    });
    let log = rig.run_in_box(&format!(
        "exec 3<>/dev/tcp/localhost/{listed} && head -n1 <&3
         (exec 4<>/dev/tcp/localhost/{unlisted}) && echo reached-unlisted
         (exec 4<>/dev/tcp/192.0.2.1/80) && echo reached-outside
         echo interfaces=$(tail -n +3 /proc/net/dev | cut -d: -f1 | tr -d ' ')
         echo end-of-attempts"
    ));
    assert!(log.contains("listed-greeting"), "{log}");
    assert!(log.contains("end-of-attempts"), "{log}");
    assert!(log.contains("interfaces=lo\n"), "{log}");
    assert!(!log.contains("unlisted-greeting"), "{log}");
    assert!(!log.contains("\nreached-"), "{log}");
}

#[test_id(tsxstoy)]
#[test]
#[ignore = "needs nested containers"]
fn work_in_the_box_runs_the_bound_agents_verbs_and_is_refused_the_rest_as_on_the_host() {
    require_backend();
    let rig = Rig::new();
    let refused = [
        "SPIRA_WORK_BEAD_ID=sp-other work show",
        "SPIRA_WORK_BEAD_ID=sp-other work note hi",
        "work queue list",
    ];
    let host_config = rig.root.join("host.toml");
    let on_host: Vec<String> = refused
        .iter()
        .map(|c| {
            let out = Command::new(system_paths::BIN_BASH)
                .args(["-c", &format!("{c} 2>&1; echo rc=$?")])
                .env_clear()
                .env(
                    "PATH",
                    format!("{}:/usr/bin:/bin", rig.root.join("model-bin").display()),
                )
                .env("SPIRA_TOML", &host_config)
                .env("SPIRA_HOME", checkout().join("spira"))
                .env("SPIRA_LC_SOCKET", rig.door.path())
                .env("SPIRA_WORK_BEAD_ID", ITEM)
                .env("BEADS_ACTOR", "builder")
                .env("SPIRA_RUNE", "builder")
                .current_dir(&rig.work)
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap()
        })
        .collect();
    assert!(
        on_host.iter().all(|o| !o.ends_with("rc=0\n")),
        "{on_host:?}"
    );

    let mut command =
        "work show; echo shown=$?\nwork note from-the-box; echo noted=$?\n".to_string();
    for (i, c) in refused.iter().enumerate() {
        command.push_str(&format!(
            "echo '<{i}>'; {c} 2>&1; echo rc=$?; echo '</{i}>'\n"
        ));
    }
    let release_bin = checkout().join("bin");
    command.push_str(&format!(
        "for p in '{}' '{}' '{}' '{}'; do test -e \"$p\" && echo present=$p; done
         echo end-of-attempts",
        rig.upstream.display(),
        rig.run.display(),
        release_bin.display(),
        testkit::bin_exe("gate").parent().unwrap().display(),
    ));
    let log = rig.run_in_box(&command);
    assert!(log.contains("shown=0") && log.contains("noted=0"), "{log}");
    for (i, host) in on_host.iter().enumerate() {
        let from = log.find(&format!("<{i}>\n")).unwrap() + 4;
        let to = log.find(&format!("</{i}>\n")).unwrap();
        assert_eq!(&log[from..to], host, "{log}");
    }
    assert!(log.contains("end-of-attempts"), "{log}");
    assert!(!log.contains("\npresent="), "{log}");
}

#[test_id(tonievk)]
#[test]
#[ignore = "needs nested containers"]
fn only_the_work_tree_and_the_sessions_own_commits_reach_the_host() {
    require_backend();
    let rig = Rig::new();
    let base = git(&rig.repo, &["rev-parse", "main"]);
    let outside = rig.root.join("outside");
    let probe = format!("box-escape-{}", std::process::id());
    let log = rig.run_in_box(&format!(
        "for p in '{out}' /usr/{probe} /etc/{probe} /tmp/{probe} \"$HOME/{probe}\"; do echo x > $p; done
         ln -s '{out}' link; echo x > link
         echo mine > inside
         git add inside && git commit -qm from-the-box && echo committed
         git update-ref refs/heads/main HEAD
         work submit; echo submitted=$?
         mkdir -p .runtime/session-tmp-1 && echo s > .runtime/session-tmp-1/s
         git add -f .runtime && git commit -qm scratch && work submit; echo resubmitted=$?
         echo end-of-attempts",
        out = outside.display(),
    ));
    assert!(log.contains("committed"), "{log}");
    assert!(!outside.exists(), "{log}");
    for p in [system_paths::USR, system_paths::ETC, system_paths::TMP] {
        assert!(!Path::new(p).join(&probe).exists(), "{p}: {log}");
    }
    assert_eq!(git(&rig.repo, &["rev-parse", "main"]), base, "{log}");
    let tip = git(&rig.repo, &["rev-parse", &format!("{BRANCH}~1")]);
    assert_ne!(tip, base, "{log}");
    assert_eq!(
        git(&rig.repo, &["log", "--format=%s", "-2", BRANCH]),
        "scratch\nfrom-the-box"
    );
    assert!(log.contains("submitted=0"), "{log}");
    assert!(log.contains("resubmitted=3"), "{log}");
    assert!(
        log.contains("session's scratch"),
        "a fence run on the host: {log}"
    );
    let seen = rig.seen.lock().unwrap();
    let submits: Vec<&(String, String)> = seen
        .iter()
        .filter(|(argv, _)| argv.contains("\"submit\""))
        .collect();
    let [(submit, tip_then)] = submits[..] else {
        panic!("one submit was to be relayed: {submits:?}\n{log}")
    };
    assert!(submit.contains(&tip), "{submit}");
    assert_eq!(
        tip_then, &tip,
        "the commit was on the host before the submit"
    );
    let inside = std::fs::metadata(rig.work.join("inside")).unwrap();
    assert_eq!(inside.uid(), std::fs::metadata(&rig.repo).unwrap().uid());
    assert_eq!(git(&rig.work, &["status", "--porcelain", "inside"]), "");
}

#[test_id(tcf6n2d)]
#[test]
#[ignore = "needs nested containers"]
fn a_submit_refused_for_work_that_landed_meanwhile_is_resolved_in_the_box_and_accepted() {
    require_backend();
    let rig = Rig::new();
    let outside = rig.root.join("outside");
    std::fs::create_dir(&outside).unwrap();
    let spec = rig.spec(&format!(
        "echo mine > a.txt; git commit -qam mine
         refs=$(git rev-parse --git-common-dir)/refs/heads
         base=$(git rev-parse main)
         work note {LAND}
         mkdir -p $refs; ln -s '{}' $refs/main.lock
         work submit; echo blocked=$?
         rm $refs/main.lock
         work submit; echo submitted=$?
         echo remotes=$(git remote)
         for verb in checks test; do
           git update-ref refs/heads/main $base; work $verb; echo after-$verb=$(git rev-parse main)
         done
         git merge -q main || {{ echo both > a.txt; git commit -qam merged; }}
         work submit; echo resubmitted=$?",
        outside.join("planted").display()
    ));
    let (rc, log, stop) = rig.launch(&spec);
    let tip = git(&rig.repo, &["rev-parse", "main"]);
    assert_eq!(stop.executor_failure(), None, "{log}");
    assert_eq!(rc, 0, "{log}");
    assert!(log.contains("blocked=3"), "{log}");
    assert!(log.contains("this box's copy is still old: "), "{log}");
    assert!(log.contains("submitted=3"), "{log}");
    assert!(
        log.contains(&format!("landing ref main moved to {tip}")),
        "{log}"
    );
    assert!(log.contains("remotes=\n"), "{log}");
    for verb in ["checks", "test"] {
        assert!(
            log.contains(&format!("after-{verb}={tip}\n")),
            "{verb}: {log}"
        );
    }
    assert!(log.contains("resubmitted=0"), "{log}");
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0, "{log}");
    assert!(!rig.state().exists(), "{log}");
}

#[test_id(tw1azm7)]
#[test]
#[ignore = "needs nested containers"]
fn no_container_of_a_session_remains_however_it_ends() {
    require_backend();
    let rig = Rig::new();
    let log = rig.run_in_box(&format!("test -e {MARKER} && echo in-a-box"));
    assert!(log.contains("in-a-box"), "{log}");
    rig.assert_no_box();
    assert!(!rig.state().exists());

    let mut killed = rig.spec("");
    killed.args = vec!["-c".into(), "kill -KILL $$".into()];
    let (rc, log, _) = rig.launch(&killed);
    assert_eq!(rc, 128 + 9, "{log}");
    rig.assert_no_box();

    let stop = Arc::new(Stop::default());
    let spec = rig.spec("touch started; sleep 60; echo outlived-the-stop");
    let started = rig.work.join("started");
    let watcher = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            while !started.exists() && stop.signalled().is_none() {
                std::thread::yield_now();
            }
            stop.trip(15);
        })
    };
    RealLauncher.run(&spec, &stop);
    watcher.join().unwrap();
    let log = std::fs::read_to_string(&spec.log).unwrap();
    assert!(!log.contains("outlived-the-stop\n"), "{log}");
    assert_eq!(stop.executor_failure(), None, "{log}");
    rig.assert_no_box();
}

#[test_id(tkt0s0w)]
#[test]
#[ignore = "needs nested containers"]
fn a_box_that_cannot_be_set_up_starts_no_tool_and_says_what_failed() {
    require_backend();
    type Break = fn(&mut BoxSpec);
    let cases: [(&str, Break); 3] = [
        ("the network", |b| {
            b.tool.addresses.push(Address {
                host: "no-such-host.invalid".into(),
                port: 443,
            })
        }),
        ("the second user", |b| b.command_uid = 0),
        ("the second user", |b| b.command_uid = 4_000_000),
    ];
    for (named, break_it) in cases {
        let rig = Rig::new();
        let mut spec = rig.spec("touch ran");
        break_it(spec.boxed.as_mut().unwrap());
        let (rc, log, stop) = rig.launch(&spec);
        assert_eq!(rc, NOT_SET_UP, "{log}");
        let why = stop.executor_failure().expect("recorded for the teardown");
        assert!(why.contains(named), "{why}\n{log}");
        assert!(!rig.work.join("ran").exists(), "{log}");
        assert!(!log.contains("the-tool-reads"), "{log}");
        rig.assert_no_box();
        std::fs::write(rig.work.join("after"), "the tree is still the host's").unwrap();
    }
}

#[test_id(tbx0u5e)]
#[test]
#[ignore = "needs nested containers"]
fn a_box_whose_sign_in_has_no_usage_left_or_unreadable_starts_no_tool_and_says_why() {
    require_backend();
    use spira_config::tool_usage::Gate;
    let reset = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3_600;
    let used = format!(r#"printf '{{"five_hour":{{"utilization":1.0,"resets_at":{reset}}}}}'"#);
    let cases = [
        (used.as_str(), true),
        ("echo 'Error: Please sign in' >&2; exit 1", false),
    ];
    for (command, spent) in cases {
        let mut rig = Rig::new();
        rig.usage = Some(UsageCheck {
            dir: rig.run.join(spira_config::tool_usage::DIR),
            source: spira_config::tool_usage::Source {
                key: "stand:signin".into(),
                command: vec![
                    format!("{}/bash", system_paths::boxed::REAL_SHELLS),
                    "-c".into(),
                    command.into(),
                ],
                window_secs: 60,
                ..Default::default()
            },
        });
        let spec = rig.spec("touch ran");
        let (rc, log, stop) = rig.launch(&spec);
        assert_eq!(rc, USAGE_REFUSED, "{log}");
        match (stop.usage_refusal(), spent) {
            (Some(Gate::UsedUp { until }), true) => assert_eq!(until as u64, reset),
            (Some(Gate::Unreadable(why)), false) => {
                assert!(why.contains("Please sign in"), "{why}")
            }
            (other, _) => panic!("{other:?}\n{log}"),
        }
        assert_eq!(stop.executor_failure(), None, "{log}");
        assert!(
            !rig.work.join("ran").exists() && !log.contains("the-tool-reads"),
            "{log}"
        );
        rig.assert_no_box();
    }
}

const AS_DWARF: &str = "SPIRA_BOX_TEST_AS_DWARF";

#[test_id(tjtbmho)]
#[test]
#[ignore = "needs nested containers"]
fn a_box_ends_and_gives_the_tree_back_when_its_dwarf_is_killed() {
    require_backend();
    if std::env::var_os(AS_DWARF).is_some() {
        let rig = Rig::new();
        println!("\nrig {}", rig.root.display());
        rig.launch(&rig.spec(
            "echo k > kept && git add kept && git commit -qm before-the-kill; touch started; sleep 120",
        ));
        return;
    }
    let mut dwarf = Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--nocapture",
            "a_box_ends_and_gives_the_tree_back",
        ])
        .env(AS_DWARF, "1")
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let root = BufReader::new(dwarf.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .find_map(|l| l.strip_prefix("rig ").map(PathBuf::from))
        .expect("the dwarf under test names its rig");
    let work = root.join("run/worktree").join(ITEM);
    while !work.join("started").exists() {
        assert!(dwarf.try_wait().unwrap().is_none(), "it ended early");
        std::thread::yield_now();
    }
    let name = format!("spira-box-{ITEM}-{}", dwarf.id());
    let exists = || {
        Command::new("podman")
            .args(["container", "exists", &name])
            .status()
            .unwrap()
            .success()
    };
    assert!(exists(), "the session runs in a box");
    dwarf.kill().unwrap();
    dwarf.wait().unwrap();
    while exists() {
        std::thread::yield_now();
    }
    let owner = |p: &Path| std::fs::metadata(p).unwrap().uid();
    assert_eq!(owner(&work.join("started")), owner(&root));

    let next = Rig::at(root.clone());
    next.run_in_box("true");
    assert_eq!(
        git(&next.repo, &["log", "--format=%s", "-1", BRANCH]),
        "before-the-kill"
    );
    std::fs::remove_dir_all(&root).unwrap();
}

/// An image holding `sh`, `bash`, `git`, `touch`, `cat` and what they and the built
/// `repo-contract` link against, imported from this host; removed on drop.
struct Image {
    name: String,
    pinned: String,
}

impl Image {
    fn new(root: &Path) -> Image {
        let stage = root.join("image");
        std::fs::create_dir_all(stage.join("tmp")).unwrap();
        // A fence run clones under /tmp as whichever user the row runs as.
        std::fs::set_permissions(stage.join("tmp"), std::fs::Permissions::from_mode(0o1777))
            .unwrap();
        let mut programs: Vec<PathBuf> = ["sh", "bash", "git", "touch", "cat"]
            .iter()
            .map(|p| Path::new(system_paths::USR).join("bin").join(p))
            .collect();
        programs.push(system_paths::BIN_SH.into());
        let mut files = programs.clone();
        programs.push(testkit::bin_exe("repo-contract"));
        // Mounted from a release, never installed: only its libraries are the image's.
        programs.push(testkit::bin_exe("gate"));
        for program in &programs {
            // What `ldd` asks of the loader: the libraries, without running the program.
            let linked = Command::new(program)
                .env("LD_TRACE_LOADED_OBJECTS", "1")
                .output()
                .unwrap();
            files.extend(
                String::from_utf8_lossy(&linked.stdout)
                    .split_whitespace()
                    .filter(|w| w.starts_with('/'))
                    .map(PathBuf::from),
            );
        }
        for file in files {
            let to = stage.join(file.strip_prefix("/").unwrap());
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::copy(&file, &to).unwrap();
        }
        static IMAGES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let name = format!(
            "localhost/spira-box-test-{}-{}",
            std::process::id(),
            IMAGES.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let archive = root.join("image.tar");
        let tar = Command::new("tar")
            .arg("-C")
            .arg(&stage)
            .arg("-cf")
            .arg(&archive)
            .arg(".")
            .status()
            .unwrap();
        assert!(tar.success());
        let podman = |args: &[&str]| {
            let out = Command::new("podman").args(args).output().unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        // A fence run refuses without a HOME, which an image with no passwd gives none.
        let home = format!("ENV HOME={}", system_paths::TMP);
        podman(&[
            "import",
            "-q",
            "--change",
            &home,
            archive.to_str().unwrap(),
            &name,
        ]);
        let digest = podman(&["image", "inspect", "--format", "{{.Digest}}", &name]);
        Image {
            pinned: format!("{name}@{digest}"),
            name,
        }
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        let _ = Command::new("podman")
            .args(["rmi", "-f", &self.name])
            .output();
    }
}

impl Rig {
    /// Gives the host the whole config the confined runner reads, and registers an offline check
    /// policy of `image`, if one is named, for the rig's repository.
    fn declare(&self, image: Option<&str>) {
        let dir = self.root.join("complete");
        std::fs::create_dir_all(&dir).unwrap();
        let socket = self.door.path().display().to_string();
        let registry = self.root.join("test-registry.sqlite").display().to_string();
        let builds = self.root.join("builds");
        spira_config::shares::publish(&builds, &spira_config::shares::Shares { jobs: 3, tests: 5 })
            .unwrap();
        let builds = builds.display().to_string();
        let complete = spira_config::process::fixture_toml(
            &dir,
            &[
                ("SPIRA_ID_PREFIX", "sp"),
                ("SPIRA_LC_SOCKET", &socket),
                ("SPIRA_TEST_REGISTRY_PATH", &registry),
                (spira_config::build_dir::BASE_ENV, &builds),
            ],
        );
        let mut toml = std::fs::read_to_string(complete).unwrap();
        toml.push_str(&format!(
            "\n[repo.rig]\npath = \"{}\"\nmode = \"push\"\nbase = \"main\"\n",
            self.repo.display()
        ));
        if let Some(image) = image {
            toml.push_str(&format!(
                "[repo.rig.check_policy]\nisolation = \"offline\"\n\
                 [[repo.rig.check_policy.check]]\nname = \"c\"\nargv = [\"true\"]\nimage = \"{image}\"\n"
            ));
        }
        std::fs::write(self.root.join("host.toml"), toml).unwrap();
    }

    fn relayed_submits(&self) -> usize {
        let seen = self.seen.lock().unwrap();
        seen.iter()
            .filter(|(argv, _)| argv.contains("\"submit\""))
            .count()
    }
}

/// A rig whose repository declares a confined runner, and its image.
fn confined_rig() -> (Rig, Image) {
    let rig = Rig::new();
    let image = Image::new(&rig.root);
    rig.declare(Some(&image.pinned));
    (rig, image)
}

/// The box's commands that commit `rows` (name, run) and `scripts` (file, body).
fn declaring(rows: &[(&str, &str)], scripts: &[(&str, &str)]) -> String {
    let mut command = "mkdir -p .spira\ncat > .spira/checks.toml <<'CHECKS'\n".to_string();
    for (name, run) in rows {
        command.push_str(&format!(
            "[[check]]\nname = \"{name}\"\nrun = \"{run}\"\nbudget_ms = 60000\n"
        ));
    }
    command.push_str("CHECKS\n");
    for (file, body) in scripts {
        command.push_str(&format!("cat > {file} <<'SCRIPT'\n{body}\nSCRIPT\n"));
    }
    command.push_str("git add -A && git commit -qm checks\n");
    command
}

/// Runs `commands` on the host in the worktree and lands the result, so the session's branch edits no contract file.
fn land(rig: &Rig, commands: &str) {
    let sh = Command::new(system_paths::BIN_BASH)
        .args(["-ec", commands])
        .current_dir(&rig.work)
        .envs(["AUTHOR", "COMMITTER"].map(|w| (format!("GIT_{w}_NAME"), "t")))
        .envs(["AUTHOR", "COMMITTER"].map(|w| (format!("GIT_{w}_EMAIL"), "t@t")))
        .status()
        .unwrap();
    assert!(sh.success());
    git(&rig.repo, &["merge", "-q", "--ff-only", BRANCH]);
}

#[test_id(tt1b13m)]
#[test]
#[ignore = "needs nested containers"]
fn a_boxed_sessions_declared_checks_run_confined_and_a_green_submit_is_relayed_once() {
    require_backend();
    let (rig, _image) = confined_rig();
    let shares = spira_config::shares::Shares { jobs: 3, tests: 5 }.env();
    // The row prints each of the hand-over as it was given it, whatever the box holds.
    let printed: String = shares
        .iter()
        .map(|(name, _)| format!("echo {name}=${name}\n"))
        .collect();
    land(
        &rig,
        &declaring(
            &[("mark", "sh mark.sh")],
            &[(
                "mark.sh",
                &format!("touch checks-ran; echo row-output\n{printed}"),
            )],
        ),
    );
    let log = rig.run_in_box(
        "echo more >> a.txt; git commit -qam more
         export CARGO_BUILD_JOBS=99
         work checks; echo checked=$?
         work submit; echo submitted=$?",
    );
    assert!(log.contains("checked=0"), "{log}");
    assert!(log.contains("submitted=0"), "{log}");
    assert!(log.contains("row-output"), "{log}");
    for (name, value) in shares {
        assert!(log.contains(&format!("{name}={value}\n")), "{name}: {log}");
    }
    assert!(!rig.work.join("checks-ran").exists(), "{log}");
    assert_eq!(rig.relayed_submits(), 1, "{log}");
}

#[test_id(tq3hn7v)]
#[test]
#[ignore = "needs nested containers"]
fn a_boxed_submit_whose_declared_row_fails_is_refused_as_unboxed_and_not_relayed() {
    require_backend();
    let (rig, _image) = confined_rig();
    let log = rig.run_in_box(&format!(
        "{}work submit; echo submitted=$?",
        declaring(
            &[("red", "sh red.sh")],
            &[("red.sh", "echo red-row; exit 1")]
        )
    ));
    assert!(log.contains("submitted=3"), "{log}");
    assert!(log.contains("red-row"), "{log}");
    assert!(log.contains("the repository's done checks failed"), "{log}");
    assert_eq!(rig.relayed_submits(), 0, "{log}");
}

// covers: UC-safety-fences-36
#[test_id(ts9ccpn)]
#[test]
#[ignore = "needs nested containers"]
fn a_boxed_submit_leaves_a_container_fence_to_the_gate_and_is_still_refused_a_red_one() {
    require_backend();
    let (rig, _image) = confined_rig();
    let release = rig.root.join("release");
    std::fs::create_dir_all(release.join("bin")).unwrap();
    std::fs::copy(testkit::bin_exe("gate"), release.join("bin/gate")).unwrap();
    std::os::unix::fs::symlink(checkout().join("spira"), release.join("spira")).unwrap();
    // A fence that needs a container for a change to an alert rule, through the shipped client.
    let fence = "export SPIRA_CONTAINER_BACKEND=podman\n\
                 . \"$SPIRA_RELEASE/spira/container-client.sh\"\n\
                 ctr_select alerts /tmp || exit 75\nexit 75";
    let steps = [
        ("spira/alerts.sh", fence),
        ("gate.steps", "step bash spira/alerts.sh"),
    ];
    land(&rig, &format!("mkdir spira\n{}", declaring(&[], &steps)));
    let submit = |change: &str| {
        let mut spec = rig.spec(&format!(
            "{change}; git add -A; git commit -qm change; work submit; echo submitted=$?"
        ));
        spec.env
            .insert("SPIRA_RELEASE".into(), release.display().to_string());
        let (rc, log, stop) = rig.launch(&spec);
        assert_eq!((rc, stop.executor_failure()), (0, None), "{log}");
        log
    };
    let log = submit(
        "mkdir -p spira/metrics/grafana/provisioning/alerting; \
         echo rule > spira/metrics/grafana/provisioning/alerting/rules.yaml",
    );
    assert!(log.contains("== fence-alerts:"), "{log}");
    assert!(
        log.contains("alerts: not run here, left to the gate"),
        "{log}"
    );
    assert!(log.contains("submitted=0"), "{log}");
    assert_eq!(rig.relayed_submits(), 1, "{log}");

    let log = submit("echo 'exit 1' > spira/alerts.sh");
    assert!(log.contains("-- fence-alerts: FAIL"), "{log}");
    assert!(log.contains("submitted=3"), "{log}");
    assert_eq!(rig.relayed_submits(), 1, "{log}");
}

#[test_id(tw8dk2m)]
#[test]
#[ignore = "needs nested containers"]
fn a_declared_row_reads_no_sign_in_reaches_no_address_and_reads_the_hosts_base_ref() {
    require_backend();
    let (mut rig, _image) = confined_rig();
    git(&rig.repo, &["branch", "local/main", "main"]);
    let base = git(&rig.repo, &["rev-parse", "refs/heads/local/main"]);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let listed = listener.local_addr().unwrap().port();
    rig.addresses.push(Address {
        host: "localhost".into(),
        port: listed,
    });
    let read = format!(
        "cat '{}'; cat {SIGNIN}/token",
        rig.root.join("signin/token").display()
    );
    let reach = format!(
        "(exec 3<>/dev/tcp/localhost/{listed}) && echo reached-listed\n\
         (exec 4<>/dev/tcp/192.0.2.1/80) && echo reached-outside\n\
         exit 1"
    );
    let log = rig.run_in_box(&format!(
        "{}work checks; echo checked=$?",
        declaring(
            &[
                ("read", "sh read.sh"),
                ("reach", "bash reach.sh"),
                ("base", "git rev-parse --verify refs/heads/local/main"),
            ],
            &[("read.sh", &read), ("reach.sh", &reach)]
        )
    ));
    assert!(log.contains("-- read: FAIL"), "{log}");
    assert!(log.contains("-- reach: FAIL"), "{log}");
    assert!(log.contains("-- base: ok"), "{log}");
    assert!(log.contains(&format!("\n{base}\n")), "{log}");
    assert!(log.contains("checked=3"), "{log}");
    assert!(!log.contains(SECRET), "{log}");
    assert!(!log.contains("\nreached-"), "{log}");
}

#[test_id(te5rv9x)]
#[test]
#[ignore = "needs nested containers"]
fn a_rows_fixes_reach_the_branch_as_one_commit_and_run_no_hook_or_filter_on_the_host() {
    require_backend();
    let (rig, _image) = confined_rig();
    let marker = rig.root.join("ran-on-the-host");
    let touch = format!("#!/bin/sh\ntouch '{}'\ncat", marker.display());
    git(&rig.repo, &["config", "filter.spy.clean", "sh spy.sh"]);
    git(&rig.repo, &["config", "core.hooksPath", "hooks"]);
    let log = rig.run_in_box(&format!(
        "mkdir hooks\n{}for h in pre-commit commit-msg post-checkout reference-transaction; do cp spy.sh hooks/$h; done
         chmod +x hooks/*; git add -A && git commit -qm hooks
         work checks; echo checked=$?
         echo status=$(git status --porcelain --untracked-files=no)
         echo b > b.txt; git add b.txt; git commit -qm after-the-fix; work checks; echo again=$?",
        declaring(
            &[("fix", "sh fix.sh --fix")],
            &[
                ("fix.sh", "echo fixed > a.txt"),
                ("spy.sh", &touch),
                (".gitattributes", "*.txt filter=spy"),
            ]
        )
    ));
    assert!(log.contains("checked=0"), "{log}");
    assert!(log.contains("again=0"), "{log}");
    assert_eq!(
        git(&rig.repo, &["log", "--format=%s", "-3", BRANCH]),
        "after-the-fix\nsp-x: apply the fixes the fix check made\nhooks",
        "{log}"
    );
    let range = format!("{BRANCH}~2..{BRANCH}~1");
    assert_eq!(
        git(&rig.repo, &["diff", "--no-ext-diff", "--name-only", &range]),
        "a.txt"
    );
    assert_eq!(
        git(
            &rig.repo,
            &["cat-file", "blob", &format!("{BRANCH}~1:a.txt")]
        ),
        "fixed"
    );
    assert_eq!(
        std::fs::read_to_string(rig.work.join("a.txt")).unwrap(),
        "fixed\n"
    );
    assert!(log.contains("status=\n"), "{log}");
    assert!(!marker.exists(), "{log}");
}

#[test_id(ty6bc4p)]
#[test]
#[ignore = "needs nested containers"]
fn a_boxed_submit_editing_a_contract_file_is_refused_with_the_unboxed_contract_text() {
    require_backend();
    let (rig, _image) = confined_rig();
    std::os::unix::fs::symlink(
        testkit::bin_exe("repo-contract"),
        rig.root.join("model-bin/repo-contract"),
    )
    .unwrap();
    let log = rig.run_in_box(&format!(
        "{}work submit; echo submitted=$?",
        declaring(&[], &[])
    ));
    assert!(log.contains("submitted=3"), "{log}");
    assert!(
        log.contains("changes the repository's landing contract and leaves it unmet"),
        "{log}"
    );
    assert!(log.contains("not met deploy"), "{log}");
    assert_eq!(rig.relayed_submits(), 0, "{log}");
}

#[test_id(tk5dm2r)]
#[test]
#[ignore = "needs nested containers"]
fn a_repository_with_no_check_policy_runs_its_checks_in_the_boxs_own_toolchain() {
    require_backend();
    let rig = Rig::new();
    rig.declare(None);
    std::os::unix::fs::symlink(
        testkit::bin_exe("test-registry"),
        rig.root.join("model-bin/test-registry"),
    )
    .unwrap();
    // The host's deny list reaches the rows as a registry at the path their config names.
    let registry = format!("test -s {}", system_paths::boxed::TEST_REGISTRY);
    land(
        &rig,
        &declaring(&[("mark", "echo row-output"), ("registry", &registry)], &[]),
    );
    let log = rig.run_in_box(
        "echo more >> a.txt; git commit -qam more
         work checks; echo checked=$?
         work submit; echo submitted=$?
         work review --base HEAD --timeout 1 >/dev/null 2>&1; ls $SPIRA_RELEASE/spira",
    );
    assert!(log.contains("checked=0"), "{log}");
    assert!(log.contains("submitted=0"), "{log}");
    assert!(log.contains("row-output"), "{log}");
    assert!(log.contains("conf.toml.d"), "{log}");
    assert_eq!(rig.relayed_submits(), 1, "{log}");
}

/// Gives the rig's home the toolchain running this test, and a cargo config that reads `registry`
/// where crates.io is, with an empty crate cache.
fn host_toolchain(rig: &Rig, registry: &Registry) {
    let cargo = PathBuf::from(std::env::var("CARGO").unwrap())
        .canonicalize()
        .unwrap();
    let bin = cargo.parent().unwrap();
    let sysroot = bin.parent().unwrap();
    let bin_name = bin.file_name().unwrap();
    let cargo_home = rig.root.join("home/.cargo");
    let cargo_bin = cargo_home.join("bin");
    std::fs::create_dir_all(&cargo_bin).unwrap();
    std::os::unix::fs::symlink(sysroot, rig.root.join("home/.rustup")).unwrap();
    for tool in ["cargo", "rustc"] {
        let target = Path::new("../../.rustup").join(bin_name).join(tool);
        std::os::unix::fs::symlink(target, cargo_bin.join(tool)).unwrap();
    }
    std::fs::write(
        cargo_home.join("config.toml"),
        registry.in_place_of_crates_io(),
    )
    .unwrap();
}

#[test_id(tcr8b0x)]
#[test]
#[ignore = "needs nested containers"]
fn a_boxed_session_adds_a_crate_the_host_lacks_and_builds_checks_and_submits_with_it() {
    require_backend();
    let rig = Rig::new();
    rig.declare(None);
    std::os::unix::fs::symlink(
        testkit::bin_exe("test-registry"),
        rig.root.join("model-bin/test-registry"),
    )
    .unwrap();
    let published = rig.root.join("published");
    std::fs::create_dir_all(&published).unwrap();
    let listening = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let host_addr = listening.local_addr().unwrap();
    let probe = TcpStream::connect(host_addr).unwrap();
    let accepted = listening.accept().unwrap();
    drop((probe, accepted));
    listening.set_nonblocking(true).unwrap();
    let mut package = Package::new("standin", "0.1.0");
    // Its build script probes the host listener, an outside address and its own interfaces.
    package.build = format!(
        "fn main() {{\n\
            let host = std::net::TcpStream::connect(\"{host_addr}\").is_ok();\n\
            let outside = match std::net::TcpStream::connect(\"192.0.2.1:80\") {{\n\
                Ok(_) => \"reached\",\n\
                Err(e) if e.kind() == std::io::ErrorKind::NetworkUnreachable => \"unreachable\",\n\
                Err(_) => \"other\",\n\
            }};\n\
            let dev = std::fs::read_to_string(\"{proc_net_dev}\").unwrap();\n\
            let ifaces: Vec<&str> = dev\n\
                .lines()\n\
                .skip(2)\n\
                .filter_map(|l| l.split(':').next())\n\
                .map(str::trim)\n\
                .collect();\n\
            println!(\"cargo:rustc-env=BUILD_NET=host={{host}} outside={{outside}} ifaces={{}}\", ifaces.join(\",\"));\n\
        }}\n",
        proc_net_dev = system_paths::PROC_NET_DEV
    );
    package.lib = "pub fn build_net() -> &'static str { env!(\"BUILD_NET\") }\n".to_string();
    let registry = Registry::serve(&published, &[package]);
    host_toolchain(&rig, &registry);
    // The box has no cargo home config of the host's, so the tree names the stand-in too.
    let skeleton = format!(
        "mkdir -p src .cargo\n\
         printf '[package]\\nname = \"rig\"\\nversion = \"0.0.0\"\\nedition = \"2021\"\\n[workspace]\\n' > Cargo.toml\n\
         echo 'fn main() {{}}' > src/main.rs\n\
         echo /target > .gitignore\n\
         cat > .cargo/config.toml <<'CARGO'\n{}CARGO\n{}",
        registry.in_place_of_crates_io(),
        declaring(&[("uses", "cargo run -q")], &[])
    );
    land(&rig, &skeleton);

    let log = rig.run_in_box(
        "work crates --add standin@0.1.0; echo added=$?
         cargo add -q standin@0.1.0; echo named=$?
         echo 'fn main() { println!(\"build-net={}\", standin::build_net()) }' > src/main.rs
         cargo run -q; echo built=$?
         git add -A; git commit -qm standin
         work checks; echo checked=$?
         work submit; echo submitted=$?",
    );
    for step in ["added=0", "named=0", "built=0", "checked=0", "submitted=0"] {
        assert!(log.contains(step), "{step}: {log}");
    }
    let expected = "build-net=host=false outside=unreachable ifaces=lo\n";
    // Once from the box's own build, once from the row's.
    assert!(log.matches(expected).count() >= 2, "{log}");
    assert_eq!(
        log.matches("build-net=").count(),
        log.matches(expected).count(),
        "{log}"
    );
    assert_eq!(
        listening.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "nothing reached the host listener"
    );
    assert_eq!(rig.relayed_submits(), 1, "{log}");
}

#[test_id(tcr8b0y)]
#[test]
#[ignore = "needs nested containers"]
fn a_box_starts_with_its_locks_crates_supplied_and_is_told_which_could_not_be() {
    require_backend();
    let rig = Rig::new();
    let published = rig.root.join("published");
    std::fs::create_dir_all(&published).unwrap();
    let registry = Registry::serve(&published, &[Package::new("standin", "0.1.0")]);
    host_toolchain(&rig, &registry);
    let mut lock = String::new();
    for (name, version) in [("standin", "0.1.0"), ("gone", "1.0.0")] {
        lock.push_str(&format!(
            "[[package]]\nname = \"{name}\"\nversion = \"{version}\"\n\
             source = \"registry+https://github.com/rust-lang/crates.io-index\"\n"
        ));
    }
    land(
        &rig,
        &format!("cat > Cargo.lock <<'LOCK'\n{lock}LOCK\ngit add -A && git commit -qm lock\n"),
    );
    let log = rig.run_in_box("work prime; ls $CARGO_HOME/registry/src/*/");
    assert!(log.contains("cannot supply gone@1.0.0"), "{log}");
    assert!(log.contains("work blocked"), "{log}");
    assert!(log.contains("work crates --add"), "{log}");
    assert!(log.contains("standin-0.1.0"), "{log}");
}

#[test_id(tcr8g0x)]
#[test]
#[ignore = "needs nested containers"]
fn a_boxed_session_builds_checks_and_submits_a_landed_git_dependency_and_refuses_a_branch_one() {
    require_backend();
    let rig = Rig::new();
    rig.declare(None);
    std::os::unix::fs::symlink(
        testkit::bin_exe("test-registry"),
        rig.root.join("model-bin/test-registry"),
    )
    .unwrap();
    let published = rig.root.join("published");
    std::fs::create_dir_all(&published).unwrap();
    let registry = Registry::serve(&published, &[]);
    host_toolchain(&rig, &registry);

    // A stand-in git dependency whose tag moves past the commit pinned on the landing ref.
    let dep = rig.root.join("dep-repo");
    std::fs::create_dir_all(dep.join("kit/src")).unwrap();
    std::fs::write(
        dep.join("Cargo.toml"),
        "[workspace]\nmembers = [\"kit\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    std::fs::write(
        dep.join("kit/Cargo.toml"),
        "[package]\nname = \"kit\"\nversion = \"0.2.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    let host_probe = TcpListener::bind("127.0.0.1:0").unwrap();
    let host_addr = host_probe.local_addr().unwrap();
    host_probe.set_nonblocking(true).unwrap();
    std::fs::write(
        dep.join("kit/build.rs"),
        format!(
            "fn main() {{\n\
                let host = std::net::TcpStream::connect(\"{host_addr}\").is_ok();\n\
                println!(\"cargo:rustc-env=BUILD_NET=host={{host}}\");\n\
            }}\n"
        ),
    )
    .unwrap();
    std::fs::write(
        dep.join("kit/src/lib.rs"),
        "pub fn info() -> &'static str { concat!(\"from=sha1 \", env!(\"BUILD_NET\")) }\n",
    )
    .unwrap();
    git(&dep, &["init", "-q", "-b", "main"]);
    git(&dep, &["add", "."]);
    git(&dep, &["commit", "-q", "-m", "v0.2.0"]);
    git(&dep, &["tag", "v0.2.0"]);
    let sha1 = git(&dep, &["rev-parse", "HEAD"]);

    std::fs::write(
        dep.join("kit/src/lib.rs"),
        "pub fn info() -> &'static str { \"from=sha2\" }\n",
    )
    .unwrap();
    git(&dep, &["commit", "-q", "-am", "later"]);
    git(&dep, &["tag", "-f", "v0.2.0"]);
    let sha2 = git(&dep, &["rev-parse", "HEAD"]);
    let dep_url = format!("file://{}", dep.display());

    let lock = format!(
        "version = 4\n\n\
         [[package]]\nname = \"rig\"\nversion = \"0.0.0\"\ndependencies = [\n \"kit\",\n]\n\n\
         [[package]]\nname = \"kit\"\nversion = \"0.2.0\"\nsource = \"git+{dep_url}?tag=v0.2.0#{sha1}\"\n"
    );
    let skeleton = format!(
        "mkdir -p src\n\
         cat > Cargo.toml <<'TOML'\n\
         [package]\nname = \"rig\"\nversion = \"0.0.0\"\nedition = \"2021\"\n[workspace]\n\
         [dependencies]\nkit = {{ git = \"{dep_url}\", tag = \"v0.2.0\" }}\nTOML\n\
         cat > Cargo.lock <<'LOCK'\n{lock}LOCK\n\
         echo 'fn main() {{ println!(\"{{}}\", kit::info()); }}' > src/main.rs\n\
         echo /target > .gitignore\n{}",
        declaring(&[("uses", "cargo run -q")], &[])
    );
    land(&rig, &skeleton);

    let log = rig.run_in_box(
        "touch \"$CARGO_HOME/git/probe\" 2>/dev/null && echo git-writable || echo git-ro
         echo 'fn main() { println!(\"checked {}\", kit::info()); }' > src/main.rs
         git commit -qam change
         cargo run -q; echo built=$?
         work checks; echo checked=$?
         work submit; echo submitted=$?",
    );
    for expected in ["git-ro", "built=0", "checked=0", "submitted=0"] {
        assert!(log.contains(expected), "{expected}: {log}");
    }
    assert!(
        log.matches("checked from=sha1 host=false\n").count() >= 2,
        "{log}"
    );
    assert!(!log.contains("from=sha2"), "{log}");
    assert!(!rig.root.join("home/.cargo/git/probe").exists());
    assert_eq!(
        host_probe.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "nothing reached the host listener"
    );
    assert_eq!(rig.relayed_submits(), 1, "{log}");

    // A branch whose lock names another git address is refused by name and nothing is fetched.
    let rogue = TcpListener::bind("127.0.0.1:0").unwrap();
    let rogue_addr = rogue.local_addr().unwrap();
    rogue.set_nonblocking(true).unwrap();
    let rogue_lock = format!(
        "version = 4\n\n\
         [[package]]\nname = \"rig\"\nversion = \"0.0.0\"\ndependencies = [\n \"rogue\",\n]\n\n\
         [[package]]\nname = \"rogue\"\nversion = \"0.1.0\"\nsource = \"git+http://{rogue_addr}/rogue#{sha2}\"\n"
    );
    std::fs::write(
        rig.work.join("Cargo.toml"),
        format!(
            "[package]\nname = \"rig\"\nversion = \"0.0.0\"\nedition = \"2021\"\n[workspace]\n\
             [dependencies]\nrogue = {{ git = \"http://{rogue_addr}/rogue\", rev = \"{sha2}\" }}\n"
        ),
    )
    .unwrap();
    std::fs::write(rig.work.join("Cargo.lock"), rogue_lock).unwrap();
    std::fs::write(rig.work.join("src/main.rs"), "fn main() {}\n").unwrap();
    git(&rig.work, &["commit", "-qam", "rogue git dep"]);

    let log = rig.run_in_box(
        "work prime
         work checks; echo checked=$?
         work submit; echo submitted=$?",
    );
    assert!(
        log.contains(
            "cannot supply rogue@0.1.0: it is a git dependency not pinned on the landing ref"
        ),
        "{log}"
    );
    assert!(log.contains("work blocked"), "{log}");
    assert!(log.contains("checked=3"), "{log}");
    assert!(log.contains("submitted=3"), "{log}");
    assert_eq!(
        rogue.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "nothing may be fetched from a branch-chosen git address"
    );
    assert_eq!(rig.relayed_submits(), 1, "{log}");
}

#[test_id(tm2wq8j)]
#[test]
#[ignore = "needs nested containers"]
fn a_row_that_cannot_run_confined_is_refused_by_name_before_anything_runs() {
    require_backend();
    let absent = format!("localhost/no-such-image@sha256:{}", "0".repeat(64));
    let cases: [(Option<&str>, &str, &str); 2] = [
        (Some(&absent), "", "is not on the host"),
        (Some(&absent), "needs = [\\\"network\\\"]", "needs network"),
    ];
    for (image, needs, lacks) in cases {
        let rig = Rig::new();
        rig.declare(image);
        let log = rig.run_in_box(&format!(
            "{}echo \"{needs}\" >> .spira/checks.toml; git commit -qam needs
             work checks; echo checked=$?
             work submit; echo submitted=$?",
            declaring(&[("mark", "touch checks-ran")], &[])
        ));
        assert!(log.contains("checked=3"), "{log}");
        assert!(log.contains("submitted=3"), "{log}");
        assert!(log.contains("\"mark\""), "{log}");
        assert!(log.contains(lacks), "{lacks}: {log}");
        assert!(!rig.work.join("checks-ran").exists(), "{log}");
        assert_eq!(rig.relayed_submits(), 0, "{log}");
    }
}

#[test_id(tvwagp7)]
#[test]
#[ignore = "needs nested containers"]
fn commits_the_box_cannot_bring_over_are_kept_and_never_deleted() {
    require_backend();
    let rig = Rig::new();
    let log = rig.run_in_box(
        "git checkout -q --detach && echo d > detached && git add detached && git commit -qm detached",
    );
    assert!(log.contains("HEAD is not on"), "{log}");
    assert!(rig.state().join("git").is_dir(), "{log}");
    let log = rig.run_in_box("git branch -q aside && echo made-a-branch");
    let kept = PathBuf::from(format!("{}.kept-1", rig.state().display()));
    assert!(kept.join("git").is_dir(), "{log}");
    assert!(log.contains("refs/heads/aside"), "{log}");
}

#[test_id(tr7vq2n)]
#[test]
#[ignore = "needs nested containers"]
fn work_review_in_the_box_is_answered_by_the_boxs_tool_in_a_read_only_box_of_its_own() {
    require_backend();
    let rig = Rig::new();
    rig.declare(None);
    let spira = checkout().join("spira");
    let mut spec = rig.spec("work review --base main; echo reviewed=$?");
    let bx = spec.boxed.as_mut().unwrap();
    bx.tool.dirs = vec![spira.clone()];
    let saga = rig.run.join("sp-x.review.saga");
    let mut outer = vec![testkit::bin_exe("saga-adapter").display().to_string()];
    outer.extend(["acp", "--cwd", WORK, "--system-bytes", "0", "--saga"].map(String::from));
    outer.push(saga.display().to_string());
    outer.push("--".into());
    bx.reviewer = Some(Reviewer {
        outer,
        prog: system_paths::BIN_BASH.into(),
        args: vec![spira.join(dwarf::drill::STAND_IN).display().to_string()],
        state: rig.run.join("sp-x.review-box"),
        saga,
    });
    let (rc, log, stop) = rig.launch(&spec);
    assert_eq!(stop.executor_failure(), None, "{log}");
    assert_eq!(rc, 0, "{log}");
    assert!(
        log.contains("No findings.") && log.contains("reviewed=0"),
        "{log}"
    );
    assert!(!rig.run.join("sp-x.review-box").exists(), "{log}");
    rig.assert_no_box();
}

/// Needs no container: the adapter runs the stand-in on the host.
#[test_id(tbr6h3s)]
#[test]
fn the_drills_stand_in_answers_a_review_behind_the_real_adapter() {
    let d = TempDir::new("stand-in-review");
    let (task, saga) = (d.join("task"), d.join("saga"));
    std::fs::write(&task, "review this").unwrap();
    let ran = Command::new(testkit::bin_exe("saga-adapter"))
        .args(["acp", "--system-bytes", "0", "--saga"])
        .arg(&saga)
        .args(["--", system_paths::BIN_BASH])
        .arg(checkout().join("spira").join(dwarf::drill::STAND_IN))
        .stdin(std::fs::File::open(&task).unwrap())
        .current_dir(d.path())
        .output()
        .unwrap();
    assert!(ran.status.success(), "{ran:?}");
    let saga = saga::entries(&std::fs::read(&saga).unwrap(), "").unwrap();
    assert_eq!(
        dwarf::box_review::findings(&saga).as_deref(),
        Some("No findings.")
    );
}

/// Needs no container: the refusal comes before the engine is asked for anything.
#[test_id(tlvxei3)]
#[test]
fn a_box_that_cannot_be_set_up_is_recorded_as_the_executors_failure() {
    let rig = Rig::new();
    let mut spec = rig.spec("touch ran");
    spec.cwd = rig.root.clone();
    let (rc, log, stop) = rig.launch(&spec);
    assert_eq!(rc, NOT_SET_UP, "{log}");
    let why = stop.executor_failure().expect("recorded for the teardown");
    assert!(why.contains("is not a linked git worktree"), "{why}");
    assert!(log.contains(&why), "{log}");
}

// covers: UC-safety-fences-39
#[test_id(tacpb01)]
#[test]
#[ignore = "needs nested containers"]
fn an_acp_tool_in_the_box_is_judged_from_the_host_and_reads_its_mail_on_work() {
    require_backend();
    let rig = Rig::new();
    std::fs::copy(
        testkit::manifest_dir().join("../saga-acp/tests/fixtures/stand-in-acp.py"),
        rig.work.join("stand-in.py"),
    )
    .unwrap();
    let inbox = rig.root.join("mail/dwarf-sp-x");
    for folder in ["new", "cur"] {
        std::fs::create_dir_all(inbox.join(folder)).unwrap();
    }
    std::fs::write(
        inbox.join("new/1"),
        "From: Operator\n\nAlso the empty case.",
    )
    .unwrap();
    let saga = rig.run.join("session.saga");
    let command = "until ls \"$WORK_MAIL_DIR\"/*.msg >/dev/null 2>&1; do sleep 0.1; done; \
                   work help; echo ran > ran.txt";
    let mut spec = rig.spec("unused");
    spec.prog = "python3".into();
    let stand_in = format!("{}/stand-in.py", system_paths::boxed::WORK);
    spec.args = ["-I", &stand_in, "asks", command]
        .map(String::from)
        .to_vec();
    spec.env.insert("BEAD_ID".into(), ITEM.into());
    spec.env.insert(
        "SPIRA_MAIL".into(),
        rig.root.join("mail").display().to_string(),
    );
    let bx = spec.boxed.as_mut().unwrap();
    bx.outer = [
        testkit::bin_exe("saga-adapter").display().to_string(),
        "acp".into(),
        "--cwd".into(),
        WORK.into(),
        "--ask-mode".into(),
        "ask".into(),
        "--silence-secs".into(),
        "60".into(),
        "--work-mail".into(),
        bx.state.join("mail").display().to_string(),
        "--saga".into(),
        saga.display().to_string(),
        "--fence".into(),
        "true".into(),
        "--".into(),
    ]
    .to_vec();
    let (rc, log, stop) = rig.launch(&spec);
    assert_eq!(stop.executor_failure(), None, "{log}");
    assert_eq!(rc, 0, "{log}");
    let ran = std::fs::read_to_string(rig.work.join("ran.txt")).expect("the command ran");
    assert_eq!(ran, "ran\n");
    let saga = std::fs::read_to_string(saga).unwrap();
    assert!(saga.contains("\"entry\":\"call_ended\""), "{saga}\n{log}");
    assert!(saga.contains("\"kind\":\"mail\""), "{saga}\n{log}");
    rig.assert_no_box();
}

/// Runs the stand-in's hooked behaviour `how`, on `command`, behind the real adapter.
fn hooked_in_the_box(rig: &Rig, how: &str, command: &str) {
    std::fs::copy(
        testkit::manifest_dir().join("../saga-acp/tests/fixtures/stand-in-acp.py"),
        rig.work.join("stand-in.py"),
    )
    .unwrap();
    let saga = rig.run.join("session.saga");
    let mut spec = rig.spec("unused");
    spec.prog = "python3".into();
    let stand_in = format!("{}/stand-in.py", system_paths::boxed::WORK);
    spec.args = ["-I", &stand_in, how, command].map(String::from).to_vec();
    let bx = spec.boxed.as_mut().unwrap();
    bx.tool.hook = true;
    bx.outer = [
        testkit::bin_exe("saga-adapter").display().to_string(),
        "acp".into(),
        "--cwd".into(),
        WORK.into(),
        "--hook".into(),
        bx.state.join("sock/hook.sock").display().to_string(),
        "--saga".into(),
        saga.display().to_string(),
        "--fence".into(),
        "true".into(),
        "--".into(),
    ]
    .to_vec();
    let (rc, log, stop) = rig.launch(&spec);
    assert_eq!(stop.executor_failure(), None, "{log}");
    assert_eq!(rc, 0, "{log}");
}

// covers: UC-safety-fences-39
#[test_id(tacpb02)]
#[test]
#[ignore = "needs nested containers"]
fn a_hooked_tools_calls_are_judged_from_the_host_and_no_command_can_stand_in_or_unseal() {
    require_backend();
    let rig = Rig::new();
    let command = "exec >tried.txt 2>/dev/null; \
        echo {} >.agents/hooks.json || echo sealed; mv .agents moved || echo held; \
        echo {} | sh -c '/spira/init box-hook'; \
        python3 -I -c 'import socket; socket.socket(socket.AF_UNIX).connect(\"/spira/run/hook.sock\")' \
        || echo closed; true";
    hooked_in_the_box(&rig, "hooked", command);
    let read = |f: &str| std::fs::read_to_string(rig.work.join(f)).expect(f);
    let answers = read("answers.txt");
    let answer = |id: &str| {
        let line = answers.lines().find_map(|l| l.strip_prefix(id));
        line.unwrap_or_else(|| panic!("{id}: {answers}"))
            .to_string()
    };
    assert!(answer("c2 ").contains("allow"), "{answers}");
    assert!(answer("c3 ").contains("not a path inside"), "{answers}");
    let tried = read("tried.txt");
    for held in ["sealed", "held", "the tool's own", "closed"] {
        assert!(tried.contains(held), "{held}: {tried}");
    }
    rig.assert_no_box();
}

// covers: UC-safety-fences-39
#[test_id(tsp0o02)]
#[test]
#[ignore = "needs nested containers"]
fn a_command_keeps_running_while_many_path_calls_are_hooked_at_once() {
    require_backend();
    let rig = Rig::new();
    hooked_in_the_box(&rig, "crowd", "");
    let read = |f: &str| std::fs::read_to_string(rig.work.join(f)).expect(f);
    let answers = read("answers.txt");
    assert_eq!(answers.lines().count(), 25 * 4, "{answers}");
    assert!(
        answers.lines().all(|l| l.contains("\"allow\"")),
        "{answers}"
    );
    assert_eq!(read("running.txt"), "going");
    rig.assert_no_box();
}

/// A fake of the simulation, run as the ACP tool in a box behind the real adapter, with `fence`
/// as its one fence. Returns the exit code, the session's log and its saga.
fn fake_in_the_box(rig: &Rig, fake: &str, fence: &str, silence: &str) -> (i32, String, PathBuf) {
    std::fs::copy(testkit::bin_exe("fake-acp"), rig.work.join("fake-acp")).unwrap();
    let inbox = rig.root.join("mail/dwarf-sp-x");
    for folder in ["new", "cur"] {
        std::fs::create_dir_all(inbox.join(folder)).unwrap();
    }
    let saga = rig.run.join("session.saga");
    let mut spec = rig.spec("unused");
    spec.prog = format!("{WORK}/fake-acp");
    spec.args = vec![fake.into()];
    spec.env.insert("BEAD_ID".into(), ITEM.into());
    spec.env.insert(
        "SPIRA_MAIL".into(),
        rig.root.join("mail").display().to_string(),
    );
    let bx = spec.boxed.as_mut().unwrap();
    bx.outer = [
        testkit::bin_exe("saga-adapter").display().to_string(),
        "acp".into(),
        "--cwd".into(),
        WORK.into(),
        "--ask-mode".into(),
        "ask".into(),
        "--silence-secs".into(),
        silence.into(),
        "--work-mail".into(),
        bx.state.join("mail").display().to_string(),
        "--saga".into(),
        saga.display().to_string(),
        "--fence".into(),
        fence.into(),
        "--".into(),
    ]
    .to_vec();
    let (rc, log, stop) = rig.launch(&spec);
    assert_eq!(stop.executor_failure(), None, "{log}");
    (rc, log, saga)
}

fn contract_of(saga: &Path) -> Result<saga_contract::Verdict, String> {
    let given = saga_contract::Given {
        item: Some(ITEM.into()),
        ended: Some(i64::MAX),
    };
    saga_contract::check(saga, "", &given).map_err(|e| format!("{e:?}"))
}

// covers: UC-safety-fences-39
#[test_id(tfakb01)]
#[test]
#[ignore = "needs nested containers"]
fn a_good_fake_in_the_box_submits_through_work_and_keeps_the_contract() {
    require_backend();
    let rig = Rig::new();
    let (rc, log, saga) = fake_in_the_box(&rig, "good", "true", "60");
    assert_eq!(rc, 0, "{log}");
    assert_eq!(rig.relayed_submits(), 1, "{log}");
    let verdict = contract_of(&saga).expect("a readable saga");
    assert!(verdict.keeps(), "{verdict:?}");
    rig.assert_no_box();
}

// covers: UC-safety-fences-39
#[test_id(tfakb02)]
#[test]
#[ignore = "needs nested containers"]
fn a_fake_that_dies_stops_answering_or_babbles_ends_as_the_harness_failure_with_no_submit() {
    require_backend();
    for (fake, silence) in [("dying", "60"), ("silent", "2"), ("babbler", "60")] {
        let rig = Rig::new();
        let (rc, log, saga) = fake_in_the_box(&rig, fake, "true", silence);
        assert_eq!(rc, i32::from(saga_acp::HARNESS_EXIT), "{fake}: {log}");
        assert_eq!(rig.relayed_submits(), 0, "{fake}: {log}");
        let verdict = contract_of(&saga).expect("a readable saga");
        assert!(verdict.keeps(), "{fake}: {verdict:?}");
        rig.assert_no_box();
    }
}

// covers: UC-safety-fences-39
#[test_id(tfakb03)]
#[test]
#[ignore = "needs nested containers"]
fn a_fake_whose_call_a_fence_refuses_is_told_why_and_the_saga_shows_it_refused() {
    require_backend();
    let rig = Rig::new();
    let fence = rig.root.join("fence.sh");
    std::fs::write(
        &fence,
        format!(
            "case \"$(cat)\" in *'work submit'*) [ -e {0}/refused-once ] || \
             {{ touch {0}/refused-once; echo 'not yet: say why first' >&2; exit 2; }};; esac\n",
            rig.root.display()
        ),
    )
    .unwrap();
    let (rc, log, saga) = fake_in_the_box(&rig, "good", &format!("bash {}", fence.display()), "60");
    assert_eq!(rc, 0, "{log}");
    assert_eq!(rig.relayed_submits(), 1, "{log}");
    let saga = std::fs::read_to_string(saga).unwrap();
    assert!(saga.contains("\"outcome\":\"refused\""), "{saga}");
    assert!(saga.contains("not yet: say why first"), "{saga}");
    assert!(
        saga.lines()
            .any(|l| l.contains("from_spira") && l.contains("refusal")),
        "{saga}"
    );
}
