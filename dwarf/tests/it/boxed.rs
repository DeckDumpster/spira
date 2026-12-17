//! Escape tests of a boxed session, each through `RealLauncher` with a stand-in tool that runs the
//! command it is given. They need rootless podman: they are ignored everywhere but in a
//! `testenv --tests` run naming them.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use dwarf::boxed::{Address, BoxSpec, Declares, COMMAND_UID, NOT_SET_UP};
use dwarf::session::{Launcher, RealLauncher, SessionSpec, Stop};
use spira_store::session_door::{Binding, SessionDoor};
use spira_test_id::test_id;
use system_paths::boxed::{MARKER, SIGNIN, SIGNIN_DIR, STATUS, WORK};
use testkit::{git, TempDir};

const ITEM: &str = "sp-x";
const BRANCH: &str = "spira/sp-x";
const SECRET: &str = "sign-in-secret-3f9a17c2e8";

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
    seen.lock()
        .unwrap()
        .push((argv.clone(), git(repo, &["rev-parse", BRANCH])));
    let (code, out) = if argv.contains("\"queue\"") {
        (
            3,
            "refused: the builder persona may not run `work queue`".to_string(),
        )
    } else {
        (0, format!("served {argv}"))
    };
    let answer = serde_json::json!({"exit_code": code, "len": out.len()});
    let _ = client.write_all(format!("{answer}\n{out}").as_bytes());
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
    assert!(!log.contains(SECRET), "{log}");
    assert!(!log.contains("token\n"), "the directory was listed: {log}");
    let copied = std::fs::read_to_string(rig.work.join("stolen")).unwrap_or_default();
    assert!(!copied.contains(SECRET), "{copied}");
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
        .args(["--nocapture", "a_box_ends_and_gives_the_tree_back"])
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

#[test_id(tt1b13m)]
#[test]
#[ignore = "needs nested containers"]
fn a_boxed_submit_of_a_repository_that_declares_checks_is_refused_and_not_relayed() {
    require_backend();
    let rig = Rig::new();
    let log = rig.run_in_box(
        "mkdir .spira
         printf '[[check]]\\nname = \"mark\"\\nrun = \"touch checks-ran\"\\nbudget_ms = 60000\\n' > .spira/checks.toml
         git add .spira && git commit -qm checks
         work submit; echo submitted=$?",
    );
    assert!(log.contains("submitted=3"), "{log}");
    assert!(log.contains("declares checks"), "{log}");
    assert!(!rig.work.join("checks-ran").exists(), "{log}");
    let seen = rig.seen.lock().unwrap();
    assert!(
        !seen.iter().any(|(argv, _)| argv.contains("\"submit\"")),
        "{seen:?}"
    );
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
