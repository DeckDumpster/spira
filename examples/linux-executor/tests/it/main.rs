//! The executor binary, driven the way dwarf drives it: one request file and one verb at a time,
//! against a real git repository and real processes.

use spira_provider_sdk::{compile_clock, env_names, paths, test_id};
use spira_test_id::test_id;
use spira_test_support::{alive, await_file, git, gone_in, manifest_dir, write_exe, TempDir};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

const WITHIN: Duration = Duration::from_secs(20);

fn executor() -> String {
    std::env::var("CARGO_BIN_EXE_linux-executor").expect("cargo names the built executor")
}

struct Rig {
    root: TempDir,
    repo: PathBuf,
    worktree: PathBuf,
    toolkit: PathBuf,
    base: String,
    /// What the session's PATH is: the toolkit's directory and this one's tail, or the tail alone.
    on_path: bool,
}

impl Rig {
    fn new() -> Rig {
        let root = TempDir::new("linux-executor");
        let repo = root.mkdir("repo");
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        let worktree = root.path().join("wt");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "spira/sp-x",
                worktree.to_str().unwrap(),
            ],
        );
        // Stands for the adapter program: runs what follows the tool's name as a child.
        write_exe(root.path().join("adapter"), "#!/bin/sh\nshift\n\"$@\"\n");
        let toolkit = root.mkdir("model-bin");
        write_exe(toolkit.join("work"), "#!/bin/sh\nexit 0\n");
        root.mkdir("run");
        root.mkdir("state");
        Rig {
            root,
            repo,
            worktree,
            toolkit,
            base,
            on_path: true,
        }
    }

    fn state(&self) -> PathBuf {
        self.root.path().join("state")
    }

    fn marks(&self) -> PathBuf {
        self.root.mkdir("marks")
    }

    fn request(&self, name: &str, session: &[&str]) -> PathBuf {
        let tail = paths::SYSTEM_PATH_MIN;
        let path_env = if self.on_path {
            format!("{}:{tail}", self.toolkit.display())
        } else {
            tail.to_string()
        };
        let body = serde_json::json!({
            "executor": "here",
            "bead": "sp-x",
            "attempt": "at-1",
            "repo": self.repo,
            "branch": "spira/sp-x",
            "commit": self.base,
            "worktree": self.worktree,
            "run_dir": self.root.path().join("run"),
            "failure_file": self.root.path().join("run/failure"),
            "placement_file": self.root.path().join("run/placement"),
            "compile_marks": self.marks(),
            "prog": "sh",
            "args": ["-c", session.first().copied().unwrap_or("true")],
            "env": {
                "PATH": path_env,
                "HOME": self.root.path(),
                "GIT_CONFIG_GLOBAL": self.root.path().join("gitconfig"),
                env_names::LC_SOCKET: self.root.path().join("door.sock"),
            },
        });
        let file = self.root.path().join(format!("run/{name}.json"));
        std::fs::write(&file, body.to_string()).unwrap();
        file
    }

    fn command(&self) -> Command {
        let mut c = Command::new(executor());
        c.arg("--state")
            .arg(self.state())
            .arg("--adapter")
            .arg(self.root.path().join("adapter"));
        c
    }

    fn verb(&self, verb: &str, request: &Path) -> Output {
        self.command()
            .arg(verb)
            .arg(request)
            .output()
            .unwrap()
    }

    fn says(&self, verb: &str, request: &Path) -> String {
        let out = self.verb(verb, request);
        assert!(out.status.success(), "{verb}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }
}

const COMMIT: &str =
    "git -c user.name=t -c user.email=t@t commit -q --allow-empty -m 'sp-x: the session'";

/// The pid in a session file, once the whole record is in it.
fn session_pid(file: &std::path::Path) -> u32 {
    await_file(file, WITHIN, |p| {
        let text = std::fs::read_to_string(p).ok()?;
        let (pid, start) = text.trim().split_once(' ')?;
        start.parse::<u64>().ok()?;
        pid.parse().ok()
    })
}

#[test_id(t521h11)]
#[test]
fn a_verb_the_adapter_does_not_know_exits_non_zero() {
    let rig = Rig::new();
    let out = rig.verb("frobnicate", &rig.request("r", &[]));
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("frobnicate"));
}

#[test_id(txkahhi)]
#[test]
fn ready_answers_open_on_a_host_that_can_run_git() {
    let rig = Rig::new();
    assert_eq!(rig.says("ready", &rig.request("r", &[])), "open");
}

#[test_id(tsh5onm)]
#[test]
fn a_session_runs_in_the_item_worktree_and_its_commit_is_the_tip_the_adapter_reports() {
    let rig = Rig::new();
    let req = rig.request("r", &[COMMIT]);
    assert!(rig.verb("prepare", &req).status.success());
    assert!(Path::new(&rig.root.path().join("run/placement")).is_file());
    assert!(rig.verb("run", &req).status.success());
    let tip = git(&rig.repo, &["rev-parse", "spira/sp-x"]);
    assert_ne!(tip, rig.base, "the session's commit is on the item branch");
    assert_eq!(rig.says("tip", &req), tip);
    assert_eq!(rig.says("sync", &req), tip);
    assert_eq!(rig.says("status", &req), "ended");
}

#[test_id(tkewznl)]
#[test]
fn a_session_exit_code_is_the_run_verbs_exit_code() {
    let rig = Rig::new();
    let req = rig.request("r", &["exit 7"]);
    assert_eq!(rig.verb("run", &req).status.code(), Some(7));
}

#[test_id(txtnwdt)]
#[test]
fn an_attempt_that_has_not_ended_is_running_and_one_never_started_here_is_ended() {
    let rig = Rig::new();
    let req = rig.request("r", &["sleep 300"]);
    assert_eq!(rig.says("status", &req), "ended");
    let mut run = rig
        .command()
        .arg("run")
        .arg(&req)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let session = rig.state().join("attempts/attempt-at-1/session");
    std::fs::create_dir_all(session.parent().unwrap()).unwrap();
    session_pid(&session);
    assert_eq!(rig.says("status", &req), "running");
    assert_eq!(
        rig.verb("tip", &req).status.code(),
        Some(3),
        "no tip until the invocation ends"
    );
    assert!(rig.verb("stop", &req).status.success());
    run.wait().unwrap();
}

#[test_id(tauqkgc)]
#[test]
fn stop_ends_the_agent_and_the_process_it_started() {
    let rig = Rig::new();
    let child_file = rig.root.path().join("run/child");
    let script = format!(
        "sleep 300 & echo $! > {0}.tmp && mv {0}.tmp {0}; wait",
        child_file.display()
    );
    let req = rig.request("r", &[&script]);
    let mut run = rig
        .command()
        .arg("run")
        .arg(&req)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let session_file = rig.state().join("attempts/attempt-at-1/session");
    std::fs::create_dir_all(session_file.parent().unwrap()).unwrap();
    let session = session_pid(&session_file);
    let child_pid: u32 = await_file(&child_file, WITHIN, |p| {
        std::fs::read_to_string(p).ok()?.trim().parse().ok()
    });
    let child = rig
        .says("procs", &req)
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .find(|p| p["pid"] == child_pid)
        .expect("the session's child is listed");
    assert!(child["start"].as_u64().unwrap() > 0);
    assert!(alive(session) && alive(child_pid));
    assert!(rig.verb("stop", &req).status.success());
    assert!(gone_in(session, WITHIN), "the agent is gone");
    assert!(gone_in(child_pid, WITHIN), "its child is gone");
    run.wait().unwrap();
    assert_eq!(rig.says("status", &req), "ended");
}

#[test_id(tvfgtif)]
#[test]
fn compiling_answers_whether_a_marked_compile_runs() {
    let rig = Rig::new();
    let req = rig.request("r", &[]);
    assert_eq!(rig.verb("compiling", &req).status.code(), Some(1));
    let mark = compile_clock::begin(&rig.marks()).unwrap();
    assert_eq!(rig.verb("compiling", &req).status.code(), Some(0));
    drop(mark);
    assert_eq!(rig.verb("compiling", &req).status.code(), Some(1));
}

#[test_id(ttv3iws)]
#[test]
fn a_session_with_no_work_toolkit_on_its_path_is_the_executors_failure() {
    let mut rig = Rig::new();
    rig.on_path = false;
    let req = rig.request("r", &[]);
    assert_eq!(rig.verb("prepare", &req).status.code(), Some(3));
    let why = std::fs::read_to_string(rig.root.path().join("run/failure")).unwrap();
    assert!(why.contains("Work toolkit"), "{why}");
    assert_eq!(
        rig.says("status", &req),
        "ended",
        "a failed prepare holds no slot"
    );
}

#[test_id(tacpe01)]
#[test]
fn a_session_that_needs_a_box_is_the_executors_failure() {
    let rig = Rig::new();
    let req = rig.request("r", &[]);
    let mut body: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&req).unwrap()).unwrap();
    body["box"] = serde_json::json!({"signin": "s", "addresses": []});
    std::fs::write(&req, body.to_string()).unwrap();
    assert_eq!(rig.verb("prepare", &req).status.code(), Some(3));
    let why = std::fs::read_to_string(rig.root.path().join("run/failure")).unwrap();
    assert!(why.contains("box"), "{why}");
}

#[test_id(tz3wq88)]
#[test]
fn a_sync_of_a_worktree_on_another_branch_answers_invalid() {
    let rig = Rig::new();
    git(&rig.worktree, &["checkout", "-q", "-b", "other"]);
    let out = rig.verb("sync", &rig.request("r", &[]));
    assert_eq!(out.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("invalid"));
}

#[test_id(tgbpwyi)]
#[test]
fn every_test_id_in_this_file_is_a_valid_id() {
    let source = std::fs::read_to_string(manifest_dir().join("tests/it/main.rs")).unwrap();
    let ids: Vec<&str> = source
        .lines()
        .filter_map(|l| l.strip_prefix("#[test_id(")?.strip_suffix(")]"))
        .collect();
    assert!(ids.len() >= 10);
    for id in ids {
        assert!(test_id::check_id(id).is_ok(), "{id}");
    }
}
