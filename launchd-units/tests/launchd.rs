//! Real units under this user's launchd, each test with a store of its own.
#![cfg(target_os = "macos")]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use launchd_units::{End, Fault, How, Record, Spec, Store, Watch};

struct Fixture {
    store: Store,
    tag: String,
}

impl Fixture {
    fn new(tag: &str) -> Fixture {
        let tag = format!("{tag}-{}", std::process::id());
        let root = std::env::temp_dir().join(format!("launchd-units-{tag}"));
        Fixture {
            store: Store::at(root),
            tag,
        }
    }

    fn name(&self, unit: &str) -> String {
        format!("spira-test-{}-{unit}.service", self.tag)
    }

    fn sh(&self, unit: &str, script: &str) -> Spec {
        Spec {
            name: self.name(unit),
            argv: ["/bin/sh", "-c", script].map(String::from).to_vec(),
            stop_ms: 2_000,
            ..Spec::default()
        }
    }

    fn live(&self, spec: &Spec) -> Record {
        self.start(spec.clone()).unwrap();
        self.store.live(&spec.name).unwrap().unwrap()
    }

    fn start(&self, spec: Spec) -> Result<String, Fault> {
        let supervisor = Path::new(env!("CARGO_BIN_EXE_unit-supervise"));
        self.store.start(spec, supervisor)
    }

    fn ended(&self, invocation: &str) -> End {
        let until = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(end) = self.store.end(invocation).unwrap() {
                return end;
            }
            assert!(Instant::now() < until, "{invocation} never ended");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.store.root().join(name)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for r in self.store.all().unwrap_or_default() {
            let _ = self.store.stop(&r.name);
            self.ended(&r.invocation);
        }
        let _ = std::fs::remove_dir_all(self.store.root());
    }
}

fn wait_for(f: &Path) -> String {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        match std::fs::read_to_string(f) {
            Ok(t) if t.ends_with('\n') => return t,
            _ => assert!(Instant::now() < until, "{} never came", f.display()),
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn runs(pid: u32) -> bool {
    spira_provider_sdk::process::info(pid).is_some_and(|i| !i.ended)
}

#[test]
fn a_run_is_read_by_any_program_while_it_lives_and_after() {
    let f = Fixture::new("run");
    let gate = f.file("gate");
    let script =
        "echo out $WORD; echo err >&2; while [ ! -e \"$GATE\" ]; do sleep 0.02; done; exit 7";
    let mut spec = f.sh("a", script);
    spec.env = vec![
        ("WORD".into(), "a <b> & c".into()),
        ("GATE".into(), gate.display().to_string()),
    ];
    spec.capture = true;
    let live = f.live(&spec);
    assert!(runs(live.main.unwrap().pid));
    let other = Store::at(f.store.root().to_path_buf());
    assert_eq!(other.all().unwrap(), std::slice::from_ref(&live));
    assert_eq!(
        other.unit_of(live.main.unwrap().pid),
        Some(spec.name.clone())
    );
    assert_eq!(other.unit_of(std::process::id()), None);
    assert!(matches!(f.start(spec.clone()), Err(Fault::Refused(_))));
    std::fs::write(&gate, "").unwrap();
    let end = f.ended(&live.invocation);
    assert_eq!(
        (end.name.as_str(), end.how),
        (spec.name.as_str(), How::Code(7))
    );
    let said = (b"out a <b> & c\n".to_vec(), b"err\n".to_vec());
    assert_eq!(end.output, Some(said));
    // The name is free again at once, and this run is another one.
    let again = f.start(spec.clone()).unwrap();
    f.ended(&again);
    assert_eq!(other.ended().unwrap(), [live.invocation, again]);
    assert_eq!(other.live(&spec.name).unwrap(), None);
    // Nothing it was started with is left lying about.
    assert!(!f.file("jobs").join(&spec.name).join("spec.json").exists());
}

#[test]
fn a_stop_ends_what_left_its_parent_and_what_will_not_listen() {
    let f = Fixture::new("stop");
    let pids = f.file("pids");
    // A grandchild in a session of its own, orphaned, that ignores the request to end.
    let script = format!(
        "perl -MPOSIX -e 'exit if fork; POSIX::setsid(); exit if fork; $SIG{{TERM}}=q(IGNORE); open F, q(>), $ARGV[0]; print F qq($$\\n); close F; sleep 60' '{}'; sleep 60",
        pids.display()
    );
    let mut spec = f.sh("a", &script);
    spec.stop_ms = 300;
    let live = f.live(&spec);
    let stray: u32 = wait_for(&pids).trim().parse().unwrap();
    let orphaned = Instant::now() + Duration::from_secs(5);
    while spira_provider_sdk::process::info(stray).unwrap().parent != 1 {
        assert!(Instant::now() < orphaned);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(live.members().contains(&stray));
    f.store.stop(&spec.name).unwrap();
    assert_eq!(f.ended(&live.invocation).how, How::Signal(libc::SIGTERM));
    assert!(!runs(stray) && !runs(live.main.unwrap().pid));
}

#[test]
fn a_run_past_its_bound_is_ended_and_what_follows_it_is_told() {
    let f = Fixture::new("bound");
    let told = f.file("told");
    let mut spec = f.sh("a", "sleep 60");
    spec.runtime_max_ms = Some(200);
    let say = format!(
        "echo $SERVICE_RESULT $EXIT_CODE $EXIT_STATUS > '{}'",
        told.display()
    );
    spec.stop_post = vec![vec!["/bin/sh".into(), "-c".into(), say]];
    let run = f.start(spec).unwrap();
    assert_eq!(f.ended(&run).how, How::TimedOut(libc::SIGTERM));
    // The end is said only once that has run.
    assert_eq!(
        std::fs::read_to_string(&told).unwrap(),
        "timeout killed TERM\n"
    );
}

#[test]
fn a_killed_supervisor_is_heard_of_and_leaves_nothing_running() {
    let f = Fixture::new("killed");
    let spec = f.sh("a", "sleep 60");
    let live = f.live(&spec);
    let watch = Watch::open(&f.store).unwrap();
    assert!(!watch.clear().unwrap());
    assert!(watch.follow(live.supervisor));
    // SAFETY: a process this test's unit started.
    unsafe { libc::kill(live.supervisor.pid as i32, libc::SIGKILL) };
    assert!(readable(&watch));
    assert!(watch.clear().unwrap());
    assert_eq!(f.store.live(&spec.name).unwrap(), None);
    assert_eq!(f.ended(&live.invocation).how, How::Unknown);
    // The end it was given is news of its own.
    assert!(readable(&watch));
    let gone = Instant::now() + Duration::from_secs(5);
    while runs(live.main.unwrap().pid) {
        assert!(Instant::now() < gone);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_ne!(f.live(&spec).invocation, live.invocation);
}

fn readable(w: &Watch) -> bool {
    let fd = w.fd().unwrap();
    let mut p = libc::pollfd {
        fd: std::os::fd::AsRawFd::as_raw_fd(&fd),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one pollfd for the length of the call.
    unsafe { libc::poll(&mut p, 1, 5_000) == 1 }
}

#[test]
fn a_record_of_another_boot_names_no_process_to_end() {
    let f = Fixture::new("boot");
    let mut live = f.live(&f.sh("a", "sleep 60"));
    assert!(!live.members().is_empty());
    live.boot = "another".into();
    assert!(live.members().is_empty());
}

#[test]
fn a_command_that_cannot_run_ends_as_systemd_numbers_it_and_a_long_name_works() {
    let f = Fixture::new("none");
    let mut spec = f.sh(&"n".repeat(200), "");
    spec.argv = vec!["/nonexistent/program".into()];
    let run = f.start(spec.clone()).unwrap();
    assert_eq!(f.ended(&run).how, How::Code(203));
    spec.argv.clear();
    assert!(matches!(f.start(spec), Err(Fault::Refused(_))));
}

#[test]
fn a_nicer_unit_runs_nicer_in_its_directory_and_appends_to_its_file() {
    let f = Fixture::new("limits");
    f.store.prepare().unwrap();
    let log = f.file("log");
    std::fs::write(&log, "before\n").unwrap();
    let mut spec = f.sh("a", "ps -o nice= -p $$ | tr -d ' '; pwd; ulimit -n");
    spec.nice = 5;
    spec.cwd = Some("/usr".into());
    spec.output_append = Some(log.clone());
    f.ended(&f.start(spec).unwrap());
    let said = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<&str> = said.lines().collect();
    assert_eq!(&lines[..3], ["before", "5", "/usr"]);
    assert!(lines[3] == "unlimited" || lines[3].parse::<u64>().unwrap() > 1024);
}

#[test]
fn a_scope_holds_its_command_and_what_that_started_and_goes_when_the_command_does() {
    use std::os::unix::process::CommandExt as _;
    let f = Fixture::new("scope");
    let name = format!("spira-test-{}.scope", f.tag);
    let pids = f.file("pids");
    let (store, scope) = (f.store.clone(), name.clone());
    let mut c = std::process::Command::new("/bin/sh");
    c.args(["-c", "sleep 600 & echo $! > \"$PIDS\"; wait"])
        .env("PIDS", &pids);
    // SAFETY: the child runs alone between fork and exec and holds none of the test's locks.
    unsafe {
        c.pre_exec(move || {
            store
                .enter_scope(&scope)
                .map_err(|e| std::io::Error::other(e.to_string()))
        });
    }
    let mut child = c.spawn().unwrap();
    let grandchild: u32 = wait_for(&pids).trim().parse().unwrap();
    let live = f.store.live(&name).unwrap().unwrap();
    assert_eq!(live.main.unwrap().pid, child.id());
    let mut members = live.members();
    members.sort_unstable();
    let mut want = vec![child.id(), grandchild];
    want.sort_unstable();
    assert_eq!(members, want);
    assert!(matches!(f.store.enter_scope(&name), Err(Fault::Refused(_))));
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(f.store.live(&name).unwrap(), None);
    // What outlived the command is not the scope's to end.
    assert!(runs(grandchild));
    let _ = std::process::Command::new("/bin/kill")
        .arg(grandchild.to_string())
        .status();
}
