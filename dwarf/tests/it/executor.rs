//! A persona's session through `local` and through a registered adapter whose session runs in
//! its own mount, pid and network namespace: same task, same store address, same exits.

use spira_test_id::test_id;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dwarf::executor::{
    request_path, AdapterLauncher, AttemptLink, Cuts, Invocation, Placement, Readiness,
    ReadyRequest, Registered,
};
use dwarf::ports::{Env, RealExec};
use dwarf::session::{Proc, RealLauncher, SessionClock, SessionSpec, Stop, WallClock};
use spira_store::session_door::{Binding, SessionDoor};

const ITEM: &str = "sp-x";
const BRANCH: &str = "spira/sp-x";
const TASK: &str = "do the thing\nexactly\n";
const SYSTEM: &str = "you are a builder\n";
/// Only stops a hung adapter: a verb a test asserts on ends with the adapter's own answer.
const HANG_CAP: &str = "60";
const CUTS: Cuts = Cuts {
    probe: HANG_CAP,
    step: HANG_CAP,
};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Where {
    Local,
    Registered,
}

/// What the store service saw: each request line, and the item branch's tip when a submit came.
#[derive(Default)]
struct Seen {
    lines: Vec<String>,
    tip_at_submit: Option<String>,
    /// The adapter verbs already run when the attempt's executor was recorded.
    verbs_at_record: Option<Vec<String>>,
    /// The store refuses to record an executor: the attempt is terminal.
    refuse_record: bool,
    /// The store refuses this verb with exit 3.
    refuse_verb: Option<&'static str>,
    /// The store refuses to record a placement.
    refuse_place: bool,
    /// The adapter verbs already run when the attempt's placement was recorded.
    verbs_at_place: Option<Vec<String>>,
    /// What the store answers a request line holding the text, instead of `ok`.
    scripted: Vec<(&'static str, String)>,
}

struct Rig {
    root: testkit::TempDir,
    repo: PathBuf,
    run: PathBuf,
    worktree: PathBuf,
    adapter: PathBuf,
    base: String,
    upstream: PathBuf,
    seen: Arc<Mutex<Seen>>,
    attempt: Option<&'static str>,
    /// The adapter's argv instead of the shell fixture's.
    adapter_argv: Option<Vec<String>>,
}

impl Rig {
    fn new() -> Rig {
        let root = testkit::TempDir::new("executor");
        let (repo, run) = (root.join("repo"), root.join("run"));
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        let worktree = run.join("worktree").join(ITEM);
        std::fs::create_dir_all(worktree.parent().unwrap()).unwrap();
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                BRANCH,
                worktree.to_str().unwrap(),
            ],
        );
        let adapter = root.join("adapter");
        std::fs::create_dir_all(adapter.join("worker")).unwrap();
        testkit::write_exe(
            adapter.join("adapter"),
            include_str!("../fixtures/executor-adapter.sh"),
        );
        std::fs::write(
            adapter.join("program"),
            testkit::bin_exe("saga-adapter").display().to_string(),
        )
        .unwrap();
        std::fs::create_dir_all(root.join("out")).unwrap();
        std::fs::create_dir_all(root.join("model-bin")).unwrap();
        testkit::write_exe(root.join("model-bin/work"), "#!/bin/sh\nexit 0\n");
        let upstream = root.join("upstream.sock");
        let seen = Arc::new(Mutex::new(Seen {
            scripted: vec![
                ("show-attempt", r#"{"ask_unapplied":false}"#.into()),
                ("ask-attempt", r#"{"ask":"ask-1"}"#.into()),
            ],
            ..Seen::default()
        }));
        let listener = UnixListener::bind(&upstream).unwrap();
        let (s, r) = (Arc::clone(&seen), repo.clone());
        let adapter_dir = adapter.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                answer(stream, &s, &r, &adapter_dir);
            }
        });
        Rig {
            root,
            repo,
            run,
            worktree,
            adapter,
            base,
            upstream,
            seen,
            attempt: None,
            adapter_argv: None,
        }
    }

    /// The registered executor is `argv`: a program built elsewhere, which keeps its own state.
    fn on_adapter(mut self, argv: Vec<String>) -> Rig {
        self.adapter_argv = Some(argv);
        self
    }

    fn under_attempt(mut self, id: &'static str) -> Rig {
        self.attempt = Some(id);
        self
    }

    fn flag(&self, name: &str) {
        std::fs::write(self.adapter.join(name), "").unwrap();
    }

    fn answer(&self, name: &str, text: &str) {
        std::fs::write(self.adapter.join(name), text).unwrap();
    }

    fn calls(&self) -> Vec<String> {
        self.seen.lock().unwrap().lines.clone()
    }

    fn verbs(&self) -> Vec<String> {
        std::fs::read_to_string(self.adapter.join("verbs"))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }

    fn out(&self) -> PathBuf {
        self.root.join("out")
    }

    fn spec(&self, mode: &str, timeout: Option<u64>) -> SessionSpec {
        let task = self.run.join(format!("{ITEM}.task.md"));
        std::fs::write(&task, TASK).unwrap();
        std::fs::write(self.run.join(format!("{ITEM}.system.md")), SYSTEM).unwrap();
        let door = self.run.join(format!("{ITEM}.door.sock"));
        let toolkit = self.root.join("model-bin");
        let env = BTreeMap::from([
            (
                "PATH".to_string(),
                format!("{}:{}", toolkit.display(), std::env::var("PATH").unwrap()),
            ),
            ("SPIRA_LC_SOCKET".to_string(), door.display().to_string()),
            ("AGENT_MODE".to_string(), mode.to_string()),
            ("AGENT_ITEM".to_string(), ITEM.to_string()),
            ("AGENT_OUT".to_string(), self.out().display().to_string()),
            (
                "AGENT_REPO_FILE".to_string(),
                self.repo.join(".git/HEAD").display().to_string(),
            ),
            (
                "AGENT_RUN_FILE".to_string(),
                self.run
                    .join(format!("{ITEM}.task.md"))
                    .display()
                    .to_string(),
            ),
        ]);
        let agent = self.root.join("agent.py");
        std::fs::write(&agent, include_str!("../fixtures/executor-agent.py")).unwrap();
        SessionSpec {
            prog: "python3".into(),
            args: vec!["-I".into(), agent.display().to_string()],
            stdin_file: task,
            log: self.run.join(format!("{ITEM}.log")),
            cwd: self.worktree.clone(),
            env,
            timeout,
            halted: None,
            boxed: None,
        }
    }

    fn registered(&self) -> Registered {
        Registered {
            name: "far".into(),
            argv: self
                .adapter_argv
                .clone()
                .unwrap_or_else(|| vec![self.adapter.join("adapter").display().to_string()]),
            cuts: CUTS,
        }
    }

    fn link(&self) -> Option<AttemptLink> {
        self.attempt.map(|id| AttemptLink {
            id: id.into(),
            lc: spira_store::lc_call::LcClient::socket(&self.upstream),
            ask_wait: std::time::Duration::from_millis(400),
        })
    }

    fn door(&self, at: Where) -> SessionDoor {
        let sync = (at == Where::Registered).then(|| {
            dwarf::executor::sync_before_submit(
                self.registered(),
                request_path(&self.run, ITEM),
                self.link(),
                ITEM.to_string(),
            )
        });
        SessionDoor::open_with(
            &self.run.join(format!("{ITEM}.door.sock")),
            &self.upstream,
            Binding {
                item: ITEM.into(),
                persona: "builder".into(),
                is_item_id: Box::new(|s| s.starts_with("sp-")),
            },
            sync,
            None,
        )
        .unwrap()
    }

    fn launcher(&self, at: Where, door: &SessionDoor) -> Box<dyn LaunchOn + '_> {
        match at {
            Where::Local => Box::new(RealLauncher),
            Where::Registered => Box::new(AdapterLauncher {
                exec: self.registered(),
                place: Placement {
                    adapter: dwarf::executor::claude_adapter(),
                    boxed: None,
                    bead: ITEM.into(),
                    persona: "builder".into(),
                    repo: self.repo.clone(),
                    branch: BRANCH.into(),
                    commit: self.base.clone(),
                    store_address: door.path().to_path_buf(),
                    run_dir: self.run.clone(),
                    system_prompt: SYSTEM.into(),
                    task: TASK.into(),
                    attempt: self.link(),
                },
            }),
        }
    }

    /// The session's exit code and trace, with the door shut again as dwarf shuts it.
    fn run(&self, at: Where, mode: &str, stop: &Stop) -> (i32, String) {
        let door = self.door(at);
        let rc = self
            .launcher(at, &door)
            .on(&self.spec(mode, None), stop, &WallClock::default());
        drop(door);
        (
            rc,
            std::fs::read_to_string(self.run.join(format!("{ITEM}.log"))).unwrap_or_default(),
        )
    }
}

trait LaunchOn: Sync {
    fn on(&self, spec: &SessionSpec, stop: &Stop, clock: &dyn SessionClock) -> i32;
}
impl LaunchOn for RealLauncher {
    fn on(&self, spec: &SessionSpec, stop: &Stop, clock: &dyn SessionClock) -> i32 {
        self.run_on(spec, stop, clock)
    }
}
impl LaunchOn for AdapterLauncher {
    fn on(&self, spec: &SessionSpec, stop: &Stop, clock: &dyn SessionClock) -> i32 {
        self.run_on(spec, stop, clock)
    }
}

fn answer(stream: UnixStream, seen: &Mutex<Seen>, repo: &Path, adapter: &Path) {
    let mut reader = BufReader::new(&stream);
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let mut s = seen.lock().unwrap();
    if line.contains("\"submit\"") {
        s.tip_at_submit = Some(git(repo, &["rev-parse", BRANCH]));
    }
    s.lines.push(line.trim().to_string());
    if line.contains("executor-attempt") {
        s.verbs_at_record = Some(
            std::fs::read_to_string(adapter.join("verbs"))
                .unwrap_or_default()
                .lines()
                .map(String::from)
                .collect(),
        );
        if s.refuse_record {
            let why = "refused: executor-attempt: attempt at-1: Terminal { state: \"FAILED\" }";
            let _ = (&stream)
                .write_all(format!("{{\"exit_code\":3,\"len\":{}}}\n{why}", why.len()).as_bytes());
            return;
        }
    }
    if line.contains("place-attempt") {
        s.verbs_at_place = Some(
            std::fs::read_to_string(adapter.join("verbs"))
                .unwrap_or_default()
                .lines()
                .map(String::from)
                .collect(),
        );
        if s.refuse_place {
            let why = "refused: place-attempt: attempt at-1: Terminal { state: \"SUPERSEDED\" }";
            let _ = (&stream)
                .write_all(format!("{{\"exit_code\":3,\"len\":{}}}\n{why}", why.len()).as_bytes());
            return;
        }
    }
    if s.refuse_verb.is_some_and(|v| line.contains(v)) {
        let why = "refused: the attempt cannot take the move";
        let _ = (&stream)
            .write_all(format!("{{\"exit_code\":3,\"len\":{}}}\n{why}", why.len()).as_bytes());
        return;
    }
    let body = s
        .scripted
        .iter()
        .find(|(needle, _)| line.contains(needle))
        .map_or("ok", |(_, body)| body.as_str());
    let _ = (&stream)
        .write_all(format!("{{\"exit_code\":0,\"len\":{}}}\n{body}", body.len()).as_bytes());
}

fn commit_on_item_branch(rig: &Rig) -> Option<String> {
    let tip = git(&rig.repo, &["rev-parse", BRANCH]);
    (tip != rig.base).then_some(tip)
}

fn both() -> [(Where, Rig); 2] {
    [(Where::Local, Rig::new()), (Where::Registered, Rig::new())]
}

#[test_id(tzn6e3k)]
#[test]
fn both_executors_give_the_agent_the_same_task_and_the_same_door_answers() {
    let mut traces = Vec::new();
    for (at, rig) in both() {
        let (rc, log) = rig.run(at, "work", &Stop::default());
        assert_eq!(rc, 7, "{at:?}: {log}");
        assert!(log.starts_with(&format!("task:{TASK}")), "{at:?}: {log}");
        let seen = rig.seen.lock().unwrap();
        let notes: Vec<_> = seen.lines.iter().filter(|l| l.contains("note")).collect();
        assert_eq!(
            notes.len(),
            1,
            "{at:?}: only the item's own note: {:?}",
            seen.lines
        );
        assert!(notes[0].contains(ITEM), "{at:?}");
        assert!(
            log.contains("foreign:") && log.contains("refused"),
            "{at:?}: {log}"
        );
        traces.push(log);
    }
    assert_eq!(traces[0], traces[1], "the same bytes on both executors");
}

#[test_id(t2x9q4m)]
#[test]
fn a_commit_made_in_the_session_is_on_the_item_branch_when_its_submit_is_relayed() {
    for (at, rig) in both() {
        let (rc, log) = rig.run(at, "work", &Stop::default());
        assert_eq!(rc, 7, "{at:?}: {log}");
        let tip = rig.seen.lock().unwrap().tip_at_submit.clone();
        let tip = tip.unwrap_or_else(|| panic!("{at:?}: no submit reached the service: {log}"));
        assert_ne!(tip, rig.base, "{at:?}");
        assert_eq!(
            git(&rig.repo, &["show", &format!("{tip}:made.txt")]),
            "made in the session",
            "{at:?}"
        );
        assert_eq!(commit_on_item_branch(&rig), Some(tip), "{at:?}");
        assert_eq!(
            git(
                &rig.worktree,
                &["status", "--porcelain", "--untracked-files=no"]
            ),
            "",
            "{at:?}: the item's worktree follows its branch"
        );
    }
}

#[test_id(tr3k8vp)]
#[test]
fn a_stop_ends_the_agent_and_its_child_and_reports_the_signal_on_both() {
    for (at, rig) in both() {
        let stop = Stop::default();
        let (rc, log) = std::thread::scope(|sc| {
            let run = sc.spawn(|| rig.run(at, "tree", &stop));
            let pidfile = rig.out().join("child.pid");
            let log = rig.run.join(format!("{ITEM}.log"));
            for _ in 0..600 {
                if std::fs::read_to_string(&log).is_ok_and(|t| t.contains("up\n"))
                    && pidfile.exists()
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50)); // clock-safe: caps a wait for the agent's own line in the trace
            }
            stop.record(15);
            run.join().unwrap()
        });
        assert_eq!(rc, 128 + 15, "{at:?}: {log}");
        assert!(log.contains("up\n"), "{at:?}: {log}");
        if at == Where::Local || !rig.verbs().contains(&"isolated".to_string()) {
            let pid: i32 = std::fs::read_to_string(rig.out().join("child.pid"))
                .unwrap()
                .parse()
                .unwrap();
            let gone = (0..200).any(|_| {
                // SAFETY: signal 0 only asks whether the process exists.
                let dead = unsafe { libc::kill(pid, 0) } != 0;
                if !dead {
                    std::thread::sleep(Duration::from_millis(25)); // clock-safe: caps a wait for the child's exit after its group was signalled
                }
                dead
            });
            assert!(gone, "the child outlived the stop");
        }
    }
}

/// Passes virtual time only as the launcher pauses; a compile runs from 3s to 8s.
struct Virtual {
    at: Cell<Duration>,
    flag: PathBuf,
}

impl Virtual {
    fn mark(&self) {
        let s = self.at.get().as_secs();
        if (3..8).contains(&s) {
            let _ = std::fs::write(&self.flag, "");
        } else {
            let _ = std::fs::remove_file(&self.flag);
        }
    }
}

impl SessionClock for Virtual {
    fn now(&self) -> Duration {
        self.at.get()
    }
    fn compiling(&self, _marks: &Path) -> bool {
        self.flag.exists()
    }
    fn pause(&self, d: Duration) {
        self.at.set(self.at.get() + d);
        self.mark();
        std::thread::yield_now();
    }
}

#[test_id(tc7w1dn)]
#[test]
fn the_session_cap_reports_124_and_leaves_compile_time_out_on_both() {
    for (at, rig) in both() {
        let flag = rig.adapter.join("compiling");
        let clock = Virtual {
            at: Cell::new(Duration::ZERO),
            flag,
        };
        let door = rig.door(at);
        let rc = rig
            .launcher(at, &door)
            .on(&rig.spec("hang", Some(10)), &Stop::default(), &clock);
        drop(door);
        let log = std::fs::read_to_string(rig.run.join(format!("{ITEM}.log"))).unwrap();
        assert_eq!(rc, 124, "{at:?}: {log}");
        let said = log
            .lines()
            .find(|l| l.contains("session cap of 10s reached"))
            .unwrap_or_else(|| panic!("{at:?}: {log}"));
        let counted = |tail: &str| -> u64 {
            said.split(tail)
                .next()
                .unwrap()
                .rsplit(' ')
                .next()
                .unwrap()
                .parse()
                .unwrap()
        };
        let compiling = counted("s of them compiling");
        assert!((4..=6).contains(&compiling), "{at:?}: {said}");
        assert!(counted("s elapsed") >= 10 + compiling - 1, "{at:?}: {said}");
    }
}

#[test_id(tp5h0uy)]
#[test]
fn an_executor_that_cannot_prepare_is_its_own_failure_and_no_session_starts() {
    let rig = Rig::new();
    rig.flag("fail-prepare");
    let stop = Stop::default();
    let (_, log) = rig.run(Where::Registered, "work", &stop);
    let why = stop.executor_failure().expect("a failure is recorded");
    assert!(why.contains("worker zone is full"), "{why}");
    assert!(why.contains("far"), "{why}");
    assert_eq!(log, "", "no session ran, here or on local");
    assert_eq!(rig.verbs(), ["prepare", "stop"]);
    assert!(rig.seen.lock().unwrap().lines.is_empty());
}

#[test_id(tq8d2jb)]
#[test]
fn a_session_lost_midway_is_the_executors_failure_is_stopped_and_cannot_change_anything_after() {
    let rig = Rig::new();
    rig.flag("lose-midway");
    let stop = Stop::default();
    let door = rig.door(Where::Registered);
    let socket = door.path().to_path_buf();
    let rc = rig.launcher(Where::Registered, &door).on(
        &rig.spec("hang", None),
        &stop,
        &WallClock::default(),
    );
    drop(door);
    assert_ne!(rc, 0);
    let why = stop.executor_failure().expect("a failure is recorded");
    assert!(why.contains("worker vanished"), "{why}");
    assert!(
        rig.verbs().contains(&"stop".to_string()),
        "{:?}",
        rig.verbs()
    );
    let mut late = UnixStream::connect(&socket);
    if let Ok(s) = late.as_mut() {
        let _ = s.write_all(b"[\"work\",\"sp-x\",\"note\",\"late\"]\n");
        let mut sink = String::new();
        let _ = s.read_to_string(&mut sink);
    }
    assert!(
        rig.seen
            .lock()
            .unwrap()
            .lines
            .iter()
            .all(|l| !l.contains("late")),
        "a request from the lost session changed something"
    );
}

#[test_id(t4h7ew2)]
#[test]
fn a_registered_session_cannot_open_the_controllers_repository_or_run_directory() {
    let local = Rig::new();
    let (_, log) = local.run(Where::Local, "probe", &Stop::default());
    assert!(
        log.contains("AGENT_REPO_FILE:readable") && log.contains("AGENT_RUN_FILE:readable"),
        "{log}"
    );
    let far = Rig::new();
    let (_, log) = far.run(Where::Registered, "probe", &Stop::default());
    if far.verbs().contains(&"isolated".to_string()) {
        assert!(
            log.contains("AGENT_REPO_FILE:refused") && log.contains("AGENT_RUN_FILE:refused"),
            "{log}"
        );
    } else {
        eprintln!(
            "no user namespaces here: the fixture ran the session unisolated, nothing proven"
        );
    }
}

/// The fixture adapter asked `ready` through dwarf's own verb runner, answering `answer`
/// (`None`: the verb absent), cut at `secs`.
fn ready_answer(answer: Option<&str>, secs: u64) -> (Readiness, Rig) {
    let rig = Rig::new();
    match answer {
        Some(a) => std::fs::write(rig.adapter.join("ready-answer"), a).unwrap(),
        None => rig.flag("without-ready"),
    }
    let exec = Registered {
        name: "far".into(),
        argv: vec![rig.adapter.join("adapter").display().to_string()],
        cuts: Cuts::default(),
    };
    let env = Env::new(Default::default(), Default::default());
    let request = rig.run.join("builder.far.ready.json");
    let got = exec.ask_ready(
        &RealExec {
            env: &env,
            timeout: None,
        },
        &request,
        &std::env::var("PATH").unwrap(),
        secs,
        &ReadyRequest {
            persona: "builder",
            profile: None,
            agent: "worker-only/agent",
            model: "m",
        },
    );
    (got, rig)
}

#[test_id(tr8d3kf)]
#[test]
fn a_filed_bead_asks_no_adapter_and_the_ready_verb_is_asked_only_by_a_claim() {
    let rig = Rig::new();
    assert!(rig.verbs().is_empty(), "{:?}", rig.verbs());
    let (got, rig) = ready_answer(Some("open"), 30);
    assert_eq!(got, Readiness::Open);
    assert_eq!(rig.verbs(), ["ready"]);
}

#[test_id(tu5n2cw)]
#[test]
fn an_adapter_that_reports_unavailable_gives_its_own_reason() {
    for why in ["capacity until 14:00", "workspace /srv/w is full"] {
        let (got, _) = ready_answer(Some(&format!("unavailable {why}")), 30);
        assert_eq!(got, Readiness::Unavailable(why.into()));
    }
}

#[test_id(tw4j9hs)]
#[test]
fn an_adapter_that_fails_overruns_is_silent_or_lacks_the_verb_is_unreadable_and_never_open() {
    let cases = [
        (Some("fail"), 30, "worker unreachable"),
        (Some("hang"), 1, "cut at its deadline"),
        (Some("silent"), 30, "0 stdout lines"),
        (None, 30, "unknown verb ready"),
    ];
    for (answer, secs, said) in cases {
        let (got, _) = ready_answer(answer, secs);
        let Readiness::Unreadable(text) = got else {
            panic!("{answer:?} read as {got:?}");
        };
        assert!(
            text.contains("executor far") && text.contains("`ready`") && text.contains(said),
            "{text}"
        );
    }
}

#[test_id(tp9m3zc)]
#[test]
fn the_processes_an_adapter_reports_are_the_sessions_and_a_failing_probe_reports_none() {
    let dir = testkit::TempDir::new("dwarf-procs");
    let adapter = dir.join("adapter");
    testkit::write_exe(
        &adapter,
        "#!/bin/sh\n[ \"$1\" = procs ] || exit 1\n[ -e \"$0.down\" ] && exit 3\necho '{\"pid\":7,\"start\":100,\"wchar\":12,\"argv\":\"cargo build\"}'\necho 'not json'\necho '{\"pid\":8,\"start\":101,\"wchar\":null,\"argv\":\"sleep 5\"}'\n",
    );
    let exec = Registered {
        name: "far".into(),
        argv: vec![adapter.display().to_string()],
        cuts: CUTS,
    };
    let got = exec.procs(&dir.join("request.json"));
    assert_eq!(
        got,
        vec![
            Proc {
                pid: 7,
                start: 100,
                wchar: Some(12),
                argv: "cargo build".into()
            },
            Proc {
                pid: 8,
                start: 101,
                wchar: None,
                argv: "sleep 5".into()
            },
        ]
    );
    std::fs::write(dir.join("adapter.down"), "").unwrap();
    assert!(exec.procs(&dir.join("request.json")).is_empty());
}

#[test_id(tx7b1qe)]
#[test]
fn the_fixture_exits_non_zero_saying_so_on_a_verb_it_does_not_know() {
    let rig = Rig::new();
    let request = rig.run.join("x.json");
    std::fs::write(&request, "{}").unwrap();
    let out = Command::new(rig.adapter.join("adapter"))
        .args(["no-such-verb"])
        .arg(&request)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("unknown verb"));
}

#[test_id(tz4n7ra)]
#[test]
fn a_session_records_its_executor_on_its_attempt_before_any_adapter_verb_and_tells_the_adapter_the_attempt(
) {
    let rig = Rig::new().under_attempt("at-00000007");
    let (_, log) = rig.run(Where::Registered, "work", &Stop::default());
    let seen = rig.seen.lock().unwrap();
    let recorded = seen
        .lines
        .iter()
        .find(|l| l.contains("executor-attempt"))
        .unwrap_or_else(|| panic!("no executor was recorded: {:?}: {log}", seen.lines));
    assert!(
        recorded.contains("at-00000007") && recorded.contains("\"far\""),
        "{recorded}"
    );
    assert_eq!(seen.verbs_at_record, Some(Vec::new()));
    assert!(!rig.verbs().is_empty());
    let request: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(request_path(&rig.run, ITEM)).unwrap())
            .unwrap();
    assert_eq!(request["attempt"], "at-00000007");
}

#[test_id(tb6k2wm)]
#[test]
fn a_session_whose_attempt_cannot_record_its_executor_runs_no_adapter_verb_and_fails_as_the_executors(
) {
    let rig = Rig::new().under_attempt("at-00000007");
    rig.seen.lock().unwrap().refuse_record = true;
    let stop = Stop::default();
    let (rc, log) = rig.run(Where::Registered, "work", &stop);
    assert_ne!(rc, 0, "{log}");
    assert_eq!(rig.verbs(), Vec::<String>::new());
    let why = stop.executor_failure().expect("a failure is recorded");
    assert!(
        why.contains("at-00000007") && why.contains("FAILED"),
        "{why}"
    );
    assert_eq!(log, "", "no session ran");
}

fn placement_line(seen: &Seen) -> Option<&String> {
    seen.lines.iter().find(|l| l.contains("place-attempt"))
}

#[test_id(tpy4sl9)]
#[test]
fn a_placement_the_adapter_writes_in_prepare_is_recorded_after_the_executor_and_before_run() {
    let rig = Rig::new().under_attempt("at-00000007");
    std::fs::write(
        rig.adapter.join("placement"),
        r#"{"allocation":"ws-a","engine":"claude","model":"m-1"}"#,
    )
    .unwrap();
    let stop = Stop::default();
    rig.run(Where::Registered, "work", &stop);
    assert_eq!(stop.executor_failure(), None);
    let seen = rig.seen.lock().unwrap();
    let at = |needle: &str| seen.lines.iter().position(|l| l.contains(needle));
    let placed = placement_line(&seen).expect("a placement was recorded");
    for want in ["at-00000007", "ws-a", "claude", "m-1"] {
        assert!(placed.contains(want), "{placed}");
    }
    assert!(at("executor-attempt") < at("place-attempt"));
    assert_eq!(seen.verbs_at_place, Some(vec!["prepare".to_string()]));
    assert!(rig.verbs().contains(&"run".to_string()));
}

#[test_id(t7o0lrv)]
#[test]
fn an_adapter_that_writes_no_placement_leaves_the_attempt_unplaced_and_the_session_runs() {
    let rig = Rig::new().under_attempt("at-00000007");
    let stop = Stop::default();
    rig.run(Where::Registered, "work", &stop);
    assert_eq!(stop.executor_failure(), None);
    assert!(placement_line(&rig.seen.lock().unwrap()).is_none());
    assert!(rig.verbs().contains(&"run".to_string()));
}

#[test_id(tw5thqe)]
#[test]
fn a_placement_with_an_empty_model_runs_no_session_and_the_failure_names_the_model() {
    let rig = Rig::new().under_attempt("at-00000007");
    std::fs::write(
        rig.adapter.join("placement"),
        r#"{"allocation":"ws-a","engine":"claude","model":""}"#,
    )
    .unwrap();
    let stop = Stop::default();
    let (rc, _) = rig.run(Where::Registered, "work", &stop);
    assert_ne!(rc, 0);
    assert!(!rig.verbs().contains(&"run".to_string()));
    assert!(placement_line(&rig.seen.lock().unwrap()).is_none());
    let why = stop.executor_failure().expect("a failure is recorded");
    assert!(why.contains("model"), "{why}");
}

#[test_id(ta3wwia)]
#[test]
fn an_empty_placement_file_is_the_executors_failure_not_an_unplaced_session() {
    let rig = Rig::new().under_attempt("at-00000007");
    std::fs::write(rig.adapter.join("placement"), "").unwrap();
    let stop = Stop::default();
    rig.run(Where::Registered, "work", &stop);
    assert!(!rig.verbs().contains(&"run".to_string()));
    assert!(stop.executor_failure().is_some());
}

#[test_id(tt3k6od)]
#[test]
fn a_store_that_refuses_the_placement_runs_no_session_and_fails_as_the_executors() {
    let rig = Rig::new().under_attempt("at-00000007");
    std::fs::write(
        rig.adapter.join("placement"),
        r#"{"allocation":"ws-a","engine":"claude","model":"m-1"}"#,
    )
    .unwrap();
    rig.seen.lock().unwrap().refuse_place = true;
    let stop = Stop::default();
    let (rc, _) = rig.run(Where::Registered, "work", &stop);
    assert_ne!(rc, 0);
    assert!(!rig.verbs().contains(&"run".to_string()));
    let why = stop.executor_failure().expect("a failure is recorded");
    assert!(why.contains("SUPERSEDED"), "{why}");
}

#[test_id(tm3p8vd)]
#[test]
fn a_stop_the_adapter_fails_is_named_unconfirmed_in_the_recorded_failure_with_its_own_words() {
    let rig = Rig::new();
    rig.flag("lose-midway");
    rig.flag("fail-stop");
    let stop = Stop::default();
    let (rc, _) = rig.run(Where::Registered, "hang", &stop);
    assert_ne!(rc, 0);
    let why = stop.executor_failure().expect("a failure is recorded");
    assert!(why.contains("worker vanished"), "{why}");
    assert!(why.contains("remote stop was not confirmed"), "{why}");
    assert!(why.contains("worker unreachable"), "{why}");
}

fn called(rig: &Rig, verb: &str) -> bool {
    rig.calls().iter().any(|l| l.contains(verb))
}

#[test_id(tp7e3hd)]
#[test]
fn a_final_sync_that_cannot_reach_home_holds_the_result_pending_instead_of_failing_the_session() {
    let rig = Rig::new().under_attempt("at-00000007");
    rig.answer("sync-answer", "unreachable");
    let stop = Stop::default();
    rig.run(Where::Registered, "work", &stop);
    assert_eq!(stop.executor_failure(), None);
    let why = stop.result_pending().expect("the result is held pending");
    assert!(why.contains("home unreachable"), "{why}");
    assert!(called(&rig, "owed-attempt") && called(&rig, "result-owed"));
    assert!(called(&rig, "pend-attempt"));
    assert!(
        !rig.verbs().contains(&"stop".to_string()),
        "{:?}",
        rig.verbs()
    );
}

#[test_id(tg2s9km)]
#[test]
fn a_final_sync_ended_by_a_signal_is_unknown_never_invalid_and_holds_the_result_pending() {
    let rig = Rig::new().under_attempt("at-00000007");
    rig.answer("sync-answer", "signal");
    let stop = Stop::default();
    rig.run(Where::Registered, "work", &stop);
    assert!(stop.result_pending().is_some());
    assert_eq!(stop.executor_failure(), None);
}

#[test_id(tk4v8nc)]
#[test]
fn a_final_sync_that_states_invalid_output_is_the_executors_failure_and_holds_nothing_pending() {
    let rig = Rig::new().under_attempt("at-00000007");
    rig.answer("sync-answer", "invalid");
    let stop = Stop::default();
    rig.run(Where::Registered, "work", &stop);
    let why = stop.executor_failure().expect("the executor failed");
    assert!(why.contains("invalid"), "{why}");
    assert_eq!(stop.result_pending(), None);
    assert!(called(&rig, "disown-attempt") && called(&rig, "unhold"));
    assert!(!called(&rig, "pend-attempt"));
    assert!(
        rig.verbs().contains(&"stop".to_string()),
        "{:?}",
        rig.verbs()
    );
}

#[test_id(ta6y1wr)]
#[test]
fn a_session_under_no_attempt_whose_final_sync_fails_is_lost_as_before() {
    let rig = Rig::new();
    rig.answer("sync-answer", "unreachable");
    let stop = Stop::default();
    rig.run(Where::Registered, "work", &stop);
    assert!(stop.executor_failure().is_some());
    assert_eq!(stop.result_pending(), None);
}

#[test_id(tf8c5ju)]
#[test]
fn a_synced_result_is_recorded_synced_with_the_tip_the_adapter_names_and_is_never_pending() {
    let rig = Rig::new().under_attempt("at-00000007");
    rig.answer("tip-answer", &format!("{}\n", "a".repeat(40)));
    let stop = Stop::default();
    rig.run(Where::Registered, "work", &stop);
    assert_eq!(stop.result_pending(), None);
    assert_eq!(stop.executor_failure(), None);
    assert!(called(&rig, "synced-attempt"));
    assert!(rig
        .calls()
        .iter()
        .any(|l| l.contains("tip-attempt") && l.contains(&"a".repeat(40))));
    assert!(!called(&rig, "pend-attempt"));
}

#[test_id(t0z8qpl)]
#[test]
fn a_result_that_cannot_be_recorded_pending_is_disowned_before_the_session_is_lost() {
    let rig = Rig::new().under_attempt("at-00000007");
    rig.answer("sync-answer", "unreachable");
    rig.seen.lock().unwrap().refuse_verb = Some("pend-attempt");
    let stop = Stop::default();
    rig.run(Where::Registered, "work", &stop);
    assert!(stop.executor_failure().is_some());
    assert_eq!(stop.result_pending(), None);
    assert!(called(&rig, "disown-attempt") && called(&rig, "unhold"));
}

fn script(rig: &Rig, needle: &'static str, body: &str) {
    let mut s = rig.seen.lock().unwrap();
    s.scripted.retain(|(n, _)| *n != needle);
    s.scripted.insert(0, (needle, body.to_string()));
}

fn unapplied_ask_sent(rig: &Rig, sent: &str) {
    script(rig, "show-attempt", r#"{"ask_unapplied":true}"#);
    script(rig, "send-ask", sent);
}

#[test_id(tz6f3px)]
#[test]
fn a_submit_whose_sync_cannot_reach_home_is_recorded_as_an_ask_and_reads_exit_3_unapplied() {
    let rig = Rig::new().under_attempt("at-00000007");
    rig.answer("sync-answer", "unreachable");
    let stop = Stop::default();
    let (_, log) = rig.run(Where::Registered, "work", &stop);
    assert!(called(&rig, "ask-attempt"), "{:?}", rig.calls());
    assert!(
        called(&rig, "hold"),
        "the ask holds the claim: {:?}",
        rig.calls()
    );
    let said = &log[log.find("submit:").expect("the session submitted")..];
    assert!(said.contains("\"exit_code\":3"), "{said}");
    assert!(
        said.contains("recorded on its attempt and is not yet applied"),
        "{said}"
    );
    assert!(
        rig.seen.lock().unwrap().tip_at_submit.is_none(),
        "no submit reached the service"
    );
}

#[test_id(tc80urm)]
#[test]
fn a_submit_whose_sync_states_invalid_output_disowns_the_attempt_and_relays_nothing() {
    let rig = Rig::new().under_attempt("at-00000007");
    rig.answer("sync-answer", "invalid");
    let stop = Stop::default();
    let (_, log) = rig.run(Where::Registered, "work", &stop);
    assert!(called(&rig, "ask-attempt"), "{:?}", rig.calls());
    assert!(
        called(&rig, "hold"),
        "the ask holds the claim: {:?}",
        rig.calls()
    );
    assert!(
        called(&rig, "disown-attempt") && called(&rig, "unhold"),
        "{:?}",
        rig.calls()
    );
    let said = &log[log.find("submit:").expect("the session submitted")..];
    assert!(said.contains("\"exit_code\":3"), "{said}");
    assert!(said.contains("`sync` failed"), "{said}");
    assert!(
        rig.seen.lock().unwrap().tip_at_submit.is_none(),
        "no submit reached the service"
    );
}

#[test_id(tm9b4wa)]
#[test]
fn a_final_sync_that_answers_synced_sends_the_recorded_ask_and_an_applied_answer_ends_it_submitted()
{
    let rig = Rig::new().under_attempt("at-00000007");
    unapplied_ask_sent(
        &rig,
        r#"{"ask":"ask-1","state":"applied","receipt":"wr-1","answer":"applied","text":""}"#,
    );
    let stop = Stop::default();
    rig.run(Where::Registered, "work", &stop);
    assert!(called(&rig, "send-ask"), "{:?}", rig.calls());
    assert_eq!(stop.result_pending(), None);
    assert_eq!(stop.executor_failure(), None);
    assert!(!called(&rig, "pend-attempt"));
}

#[test_id(tr2k8dc)]
#[test]
fn a_refused_ask_is_not_pending_it_ends_as_a_refused_submit_ends() {
    let rig = Rig::new().under_attempt("at-00000007");
    unapplied_ask_sent(
        &rig,
        r#"{"ask":"ask-1","state":"refused","receipt":"wr-1","answer":"refused","text":"refused: a check"}"#,
    );
    let stop = Stop::default();
    rig.run(Where::Registered, "work", &stop);
    assert_eq!(stop.result_pending(), None);
    assert!(!called(&rig, "pend-attempt"));
}

#[test_id(tw5n1qe)]
#[test]
fn an_undecided_ask_after_a_synced_result_ends_the_session_result_pending_with_the_ask_kept() {
    let rig = Rig::new().under_attempt("at-00000007");
    unapplied_ask_sent(
        &rig,
        r#"{"ask":"ask-1","state":"unapplied","receipt":null,"answer":"undecided","text":"the world is halted"}"#,
    );
    let stop = Stop::default();
    rig.run(Where::Registered, "work", &stop);
    let why = stop
        .result_pending()
        .expect("the session ends result pending");
    assert!(why.contains("halted"), "{why}");
    assert!(stop.result_synced(), "the result reached Home");
    assert_eq!(stop.executor_failure(), None);
    assert!(called(&rig, "pend-attempt"));
    assert!(!rig.verbs().contains(&"stop".to_string()));
}

#[test_id(ta8s0hz)]
#[test]
fn a_request_still_queued_when_the_wait_ends_leaves_the_session_pending() {
    let rig = Rig::new().under_attempt("at-00000007");
    unapplied_ask_sent(
        &rig,
        r#"{"ask":"ask-1","state":"unapplied","receipt":"wr-1","answer":null,"text":"queued wr-1"}"#,
    );
    script(&rig, "work-request", r#"{"state":"queued","answer":null}"#);
    let stop = Stop::default();
    rig.run(Where::Registered, "work", &stop);
    let why = stop.result_pending().expect("pending after the wait");
    assert!(why.contains("wr-1"), "{why}");
}

#[test_id(tb3y7uj)]
#[test]
fn a_service_that_cannot_record_pending_still_ends_the_session_result_pending() {
    let rig = Rig::new().under_attempt("at-00000007");
    unapplied_ask_sent(
        &rig,
        r#"{"ask":"ask-1","state":"unapplied","receipt":null,"answer":"undecided","text":"not answering"}"#,
    );
    rig.seen.lock().unwrap().refuse_verb = Some("pend-attempt");
    let stop = Stop::default();
    rig.run(Where::Registered, "work", &stop);
    assert!(stop.result_pending().is_some());
    assert_eq!(stop.executor_failure(), None);
}

fn names_absent_from<'a>(names: &[&'a str], env: &serde_json::Value) -> Vec<&'a str> {
    names
        .iter()
        .copied()
        .filter(|n| env.get(n).is_none())
        .collect()
}

/// The `env` of the request a registered executor is given for a session with `timeout`.
fn request_env(timeout: Option<u64>) -> serde_json::Value {
    use spira_provider_sdk::env_names;
    let rig = Rig::new();
    let mut spec = rig.spec("work", timeout);
    let door = rig.run.join(format!("{ITEM}.door.sock"));
    let mut dwarfs_own: BTreeMap<String, String> = env_names::ALL
        .iter()
        .map(|n| (n.to_string(), format!("{n}-value")))
        .collect();
    dwarfs_own.insert(env_names::LC_SOCKET.into(), door.display().to_string());
    dwarfs_own.insert("HOME".into(), "home".into());
    dwarfs_own.insert("DWARF_ATTEMPT".into(), "at-1".into());
    spec.env.extend(
        dwarf::restrict::restricted_env(ITEM, &dwarfs_own, "rel/model-bin")
            .into_iter()
            .filter(|(k, _)| k != "PATH"),
    );
    let door = rig.door(Where::Registered);
    let rc =
        rig.launcher(Where::Registered, &door)
            .on(&spec, &Stop::default(), &WallClock::default());
    drop(door);
    let log = std::fs::read_to_string(&spec.log).unwrap_or_default();
    assert_eq!(rc, 7, "{log}");
    let request: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(request_path(&rig.run, ITEM)).unwrap())
            .unwrap();
    request["env"].clone()
}

#[test_id(tr2h8vz)]
#[test]
fn every_environment_name_the_sdk_publishes_is_in_the_request_env_of_a_session_with_a_deadline() {
    use spira_provider_sdk::env_names;
    let env = request_env(Some(600));
    assert_eq!(names_absent_from(env_names::ALL, &env), Vec::<&str>::new());
    assert_eq!(
        names_absent_from(&["DWARF_ATTEMPT"], &env),
        vec!["DWARF_ATTEMPT"],
        "the check must be able to find a name that is not there"
    );
}

#[test_id(t4ia5pr)]
#[test]
fn the_compile_marks_name_is_in_the_request_env_only_when_the_session_has_a_deadline() {
    use spira_provider_sdk::env_names;
    let without = request_env(None);
    assert_eq!(
        names_absent_from(&[env_names::COMPILE_MARKS], &without),
        vec![env_names::COMPILE_MARKS]
    );
}

/// The independent executor, built the way a provider builds it: from the release's package
/// files in a directory that holds nothing else of this tree. Returns the argv that registers it.
fn built_executor(scratch: &testkit::TempDir) -> Vec<String> {
    let root = Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap())
        .parent()
        .unwrap()
        .to_path_buf();
    let script = root.join("spira/release-files.sh");
    let files = scratch.mkdir("files");
    let tarball = scratch.join("spira-0.0.0.tar.gz");
    std::fs::write(&tarball, "tarball").unwrap();
    let run = |args: &[&str]| {
        let out = Command::new("bash")
            .arg(&script)
            .args(args)
            .env("CARGO_NET_OFFLINE", "true")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    run(&[
        "make",
        "--workspace",
        root.to_str().unwrap(),
        "--tarball",
        tarball.to_str().unwrap(),
        "--version",
        "spira-0.0.0",
        "--commit",
        "none",
        "--out",
        files.to_str().unwrap(),
    ]);
    let built = run(&[
        "executor",
        "--from",
        root.join("examples/linux-executor").to_str().unwrap(),
        "--files",
        files.to_str().unwrap(),
        "--work",
        scratch.join("work").to_str().unwrap(),
        "--target-dir",
        scratch.join("target").to_str().unwrap(),
    ]);
    let exe = built
        .lines()
        .find_map(|l| l.strip_prefix("executor: "))
        .expect("the build names the executor")
        .to_string();
    vec![
        exe,
        "--state".into(),
        scratch.join("state").display().to_string(),
        "--adapter".into(),
        testkit::bin_exe("saga-adapter").display().to_string(),
    ]
}

#[test_id(tt1cwh6)]
#[test]
fn a_session_on_the_built_executor_runs_to_its_end_with_its_commit_on_the_item_branch() {
    let scratch = testkit::TempDir::new("built-executor");
    let rig = Rig::new()
        .under_attempt("at-1")
        .on_adapter(built_executor(&scratch));
    let (rc, log) = rig.run(Where::Registered, "work", &Stop::default());
    assert_eq!(rc, 7, "{log}");
    let saga = std::fs::read(rig.run.join(format!("{ITEM}.saga"))).unwrap();
    saga::check_output(&saga, "").expect("the built executor's run prints a saga");
    let tip = rig.seen.lock().unwrap().tip_at_submit.clone();
    let tip = tip.unwrap_or_else(|| panic!("no submit reached the service: {log}"));
    assert_ne!(tip, rig.base);
    assert_eq!(commit_on_item_branch(&rig), Some(tip.clone()));
    let request = rig
        .registered()
        .write_attempt_request(&rig.run, "at-1")
        .unwrap();
    assert_eq!(rig.registered().status(&request), Invocation::Ended);
    assert_eq!(rig.registered().tip(&request), Ok(tip));
}

#[test_id(t5nqljb)]
#[test]
fn a_stop_ends_the_built_executors_agent_and_its_child_and_its_attempt_is_ended() {
    let scratch = testkit::TempDir::new("built-executor-stop");
    let rig = Rig::new()
        .under_attempt("at-1")
        .on_adapter(built_executor(&scratch));
    let stop = Stop::default();
    let (rc, log) = std::thread::scope(|sc| {
        let run = sc.spawn(|| rig.run(Where::Registered, "tree", &stop));
        let pidfile = rig.out().join("child.pid");
        let log = rig.run.join(format!("{ITEM}.log"));
        for _ in 0..600 {
            if std::fs::read_to_string(&log).is_ok_and(|t| t.contains("up\n")) && pidfile.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50)); // clock-safe: caps a wait for the agent's own line in the trace
        }
        stop.record(15);
        run.join().unwrap()
    });
    assert_eq!(rc, 128 + 15, "{log}");
    let pid: i32 = std::fs::read_to_string(rig.out().join("child.pid"))
        .unwrap()
        .parse()
        .unwrap();
    let gone = (0..200).any(|_| {
        // SAFETY: signal 0 only asks whether the process exists.
        let dead = unsafe { libc::kill(pid, 0) } != 0;
        if !dead {
            std::thread::sleep(Duration::from_millis(25)); // clock-safe: caps a wait for the child's exit after its group was signalled
        }
        dead
    });
    assert!(gone, "the child outlived the stop");
    let request = rig
        .registered()
        .write_attempt_request(&rig.run, "at-1")
        .unwrap();
    assert_eq!(rig.registered().status(&request), Invocation::Ended);
}

/// The session is the recorded one, replayed by a stand-in for Claude Code.
fn replaying(rig: &Rig) -> SessionSpec {
    let recording =
        testkit::manifest_dir().join("../saga-claude/tests/fixtures/claude/done.stream");
    let mut spec = rig.spec("replay", None);
    spec.prog = "cat".into();
    let copy = rig.root.join("recording.stream");
    std::fs::copy(recording, &copy).unwrap();
    spec.args = vec![copy.display().to_string()];
    spec
}

/// What the readers answer of the attempt in `saga`.
fn judged(saga: &Path) -> (String, String, &'static str, Option<i64>) {
    let mark = dwarf::conf::DEFAULT_TRACE_MARK;
    let session = dwarf::ledger::session(Some(saga), mark).unwrap();
    (
        dwarf::trace::trace_tail(saga, mark, 20),
        dwarf::ledger::session_result_fields(Some(saga), mark)
            .unwrap()
            .render(),
        dwarf::decide::session_outcome(session.as_deref()),
        dwarf::capacity::reset_at(saga, mark).unwrap(),
    )
}

#[test_id(tok7u2d)]
#[test]
fn a_session_run_through_the_shipped_adapter_is_judged_as_a_local_one() {
    let [local, far] = [Where::Local, Where::Registered].map(|at| {
        // A rig per side: the local side is translated as dwarf translates it.
        let rig = Rig::new();
        let spec = replaying(&rig);
        let saga = saga::saga_path(&spec.log);
        let mut pump = saga_claude::Pump::new(spec.log.clone(), saga.clone());
        let door = rig.door(at);
        let stop = Stop::default();
        let rc = rig
            .launcher(at, &door)
            .on(&spec, &stop, &WallClock::default());
        drop(door);
        assert_eq!((rc, stop.executor_failure()), (0, None), "{at:?}");
        if at == Where::Local {
            pump.step(0, true).unwrap();
        }
        judged(&saga)
    });
    assert_eq!(far, local);
    assert_eq!(local.2, "unlanded");
}

#[test_id(thm8u96)]
#[test]
fn a_run_that_prints_the_tools_own_stream_is_the_executors_failure_not_an_attempt() {
    let rig = Rig::new();
    rig.flag("without-adapter");
    let spec = replaying(&rig);
    let door = rig.door(Where::Registered);
    let stop = Stop::default();
    let rc = rig
        .launcher(Where::Registered, &door)
        .on(&spec, &stop, &WallClock::default());
    drop(door);
    assert_ne!(rc, 0);
    let why = stop.executor_failure().expect("the executor failed");
    assert!(why.contains("printed no saga"), "{why}");
    assert!(rig.verbs().contains(&"stop".to_string()));
}

#[test_id(tblwljt)]
#[test]
fn a_session_whose_saga_is_cut_mid_line_is_an_attempt_and_the_cut_line_is_dropped() {
    let rig = Rig::new();
    rig.flag("without-adapter");
    let cut = rig.root.join("cut.saga");
    let whole = saga::make::opened() + &saga::make::said("working");
    std::fs::write(&cut, format!("{whole}{{\"at\":1,\"ent")).unwrap();
    let mut spec = rig.spec("replay", None);
    spec.prog = "cat".into();
    spec.args = vec![cut.display().to_string()];
    let door = rig.door(Where::Registered);
    let stop = Stop::default();
    let rc = rig
        .launcher(Where::Registered, &door)
        .on(&spec, &stop, &WallClock::default());
    drop(door);
    assert_eq!(rc, 0, "{:?}", stop.executor_failure());
    let kept = std::fs::read_to_string(saga::saga_path(&spec.log)).unwrap();
    assert!(kept.ends_with(&whole), "{kept}");
}

/// The saga with its times dropped.
fn story(rig: &Rig) -> Vec<serde_json::Value> {
    std::fs::read_to_string(rig.run.join(format!("{ITEM}.saga")))
        .unwrap()
        .lines()
        .map(|l| {
            let mut v: serde_json::Value = serde_json::from_str(l).unwrap();
            v["at"].take();
            v
        })
        .collect()
}

// covers: UC-safety-fences-39
#[test_id(tacpd04)]
#[test]
fn an_acp_agent_writes_the_same_saga_on_a_registered_executor_as_on_local() {
    let stand_in = testkit::manifest_dir().join("../saga-acp/tests/fixtures/stand-in-acp.py");
    let ran = |at: Where| {
        let rig = Rig::new();
        let mut spec = rig.spec("unused", None);
        // A release holding one shipped fence, which refuses a search of the run directory.
        let release = rig.root.join("release");
        std::fs::create_dir_all(release.join("spira")).unwrap();
        std::fs::create_dir_all(release.join("bin")).unwrap();
        std::os::unix::fs::symlink(testkit::bin_exe("dwarf"), release.join("bin/dwarf")).unwrap();
        let saga = rig.run.join(format!("{ITEM}.saga"));
        let tool = spira_config::ToolSection {
            command: vec![
                "python3".into(),
                "-I".into(),
                stand_in.display().to_string(),
                "asks".into(),
                format!("grep -r TASK {}", rig.run.display()),
            ],
            ask_mode: Some("ask".into()),
            ..Default::default()
        };
        let launch = dwarf::acp::Launch::new(dwarf::acp::Ask {
            name: "stand-in",
            signin: std::path::Path::new("s"),
            tool: &tool,
            bead: ITEM,
            id_prefix: "sp",
            run: &rig.run,
            home: &release.join("spira"),
            prod: None,
            work: &rig.worktree,
            rules: None,
            system_bytes: 0,
            silence_secs: 600,
            saga: matches!(at, Where::Local).then_some(saga.as_path()),
            adapter: testkit::bin_exe("saga-adapter").display().to_string(),
            init: "unused".into(),
        })
        .unwrap();
        let (prog, args) = launch.command();
        match at {
            Where::Local => {
                spec.prog = testkit::bin_exe("saga-adapter").display().to_string();
                spec.args = launch.adapter.clone();
                spec.args.push(prog);
                spec.args.extend(args);
            }
            Where::Registered => (spec.prog, spec.args) = (prog, args),
        }
        let door = rig.door(at);
        let launcher: Box<dyn LaunchOn> = match at {
            Where::Local => Box::new(RealLauncher),
            Where::Registered => Box::new(AdapterLauncher {
                exec: rig.registered(),
                place: Placement {
                    adapter: launch.adapter.clone(),
                    boxed: Some(launch.executor_box()),
                    bead: ITEM.into(),
                    persona: "builder".into(),
                    repo: rig.repo.clone(),
                    branch: BRANCH.into(),
                    commit: rig.base.clone(),
                    store_address: door.path().to_path_buf(),
                    run_dir: rig.run.clone(),
                    system_prompt: SYSTEM.into(),
                    task: TASK.into(),
                    attempt: None,
                },
            }),
        };
        let rc = launcher.on(&spec, &Stop::default(), &WallClock::default());
        drop(door);
        let log = std::fs::read_to_string(rig.run.join(format!("{ITEM}.log"))).unwrap_or_default();
        assert_eq!(rc, 0, "{at:?}: {log}");
        let root = rig.root.display().to_string();
        story(&rig)
            .iter()
            .map(|e| e.to_string().replace(&root, "ROOT"))
            .collect::<Vec<_>>()
    };
    let local = ran(Where::Local);
    assert!(
        local
            .iter()
            .any(|e| e.contains(r#""outcome":"refused""#) && e.contains("call_ended")),
        "{local:?}"
    );
    assert!(
        local.iter().any(|e| e.contains("dwarf search-fence")),
        "{local:?}"
    );
    assert_eq!(ran(Where::Registered), local);
}
