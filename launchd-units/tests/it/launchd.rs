//! Real units under this user's launchd, each test with a store of its own.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use launchd_units::{End, Fault, How, Record, Spec, Store, Watch};

struct Fixture {
    store: Store,
    tag: String,
    _dir: testkit::TempDir,
}

impl Fixture {
    fn new(tag: &str) -> Fixture {
        let tag = format!("{tag}-{}", std::process::id());
        let dir = testkit::TempDir::new("launchd-units");
        Fixture {
            store: Store::at(dir.join("units")),
            tag,
            _dir: dir,
        }
    }

    fn name(&self, unit: &str) -> String {
        format!("spira-test-{}-{unit}.service", self.tag)
    }

    fn sh(&self, unit: &str, script: &str) -> Spec {
        Spec {
            name: self.name(unit),
            argv: [spira_provider_sdk::paths::BIN_SH, "-c", script]
                .map(String::from)
                .to_vec(),
            stop_ms: 2_000,
            ..Spec::default()
        }
    }

    fn live(&self, spec: &Spec) -> Record {
        self.start(spec.clone()).unwrap();
        self.store.live(&spec.name).unwrap().unwrap()
    }

    fn start(&self, spec: Spec) -> Result<String, Fault> {
        self.store.start(spec, &testkit::bin_exe("unit-supervise"))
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

#[test_id(t7p3dej)]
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

#[test_id(tb3t1s7)]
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

#[test_id(tukzxy8)]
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
    spec.stop_post = vec![vec![
        spira_provider_sdk::paths::BIN_SH.into(),
        "-c".into(),
        say,
    ]];
    let run = f.start(spec).unwrap();
    assert_eq!(f.ended(&run).how, How::TimedOut(libc::SIGTERM));
    // The end is said only once that has run.
    assert_eq!(
        std::fs::read_to_string(&told).unwrap(),
        "timeout killed TERM\n"
    );
}

#[test_id(tb5wmdm)]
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

#[test_id(t08iepm)]
#[test]
fn a_unit_kept_up_runs_again_when_all_of_it_was_killed() {
    let f = Fixture::new("again");
    let mains = f.file("mains");
    let script = format!("echo $$ >> '{}'; exec sleep 60", mains.display());
    let spec = Spec {
        restart: launchd_units::Restart::Always,
        ..f.sh("again", &script)
    };
    let first = f.live(&spec);
    wait_for(&mains);
    for pid in [first.supervisor.pid, first.main.unwrap().pid] {
        // SAFETY: signals this unit's own processes.
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    }
    // Only the file is read: a look at the unit would clear the killed run's record, and the
    // new supervisor is to find it.
    let until = Instant::now() + Duration::from_secs(25);
    while std::fs::read_to_string(&mains).unwrap().lines().count() < 2 {
        assert!(Instant::now() < until, "it never ran again");
        std::thread::sleep(Duration::from_millis(50));
    }
    let again = f.store.live(&spec.name).unwrap().unwrap();
    assert!(again.supervisor != first.supervisor && runs(again.main.unwrap().pid));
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

#[test_id(tt7mmqw)]
#[test]
fn a_record_of_another_boot_names_no_process_to_end() {
    let f = Fixture::new("boot");
    let mut live = f.live(&f.sh("a", "sleep 60"));
    assert!(!live.members().is_empty());
    live.boot = "another".into();
    assert!(live.members().is_empty());
}

#[test_id(t4t5mpg)]
#[test]
fn a_command_that_cannot_run_ends_as_systemd_numbers_it_and_a_long_name_works() {
    let f = Fixture::new("none");
    let mut spec = f.sh(&"n".repeat(200), "");
    spec.argv = vec![format!(
        "{}/program",
        spira_provider_sdk::paths::NONEXISTENT
    )];
    let run = f.start(spec.clone()).unwrap();
    assert_eq!(f.ended(&run).how, How::Code(203));
    spec.argv.clear();
    assert!(matches!(f.start(spec), Err(Fault::Refused(_))));
}

#[test_id(t3g2u5d)]
#[test]
fn a_nicer_unit_runs_nicer_in_its_directory_and_appends_to_its_file() {
    let f = Fixture::new("limits");
    f.store.prepare().unwrap();
    let log = f.file("log");
    std::fs::write(&log, "before\n").unwrap();
    let mut spec = f.sh("a", "ps -o nice= -p $$ | tr -d ' '; pwd; ulimit -n");
    spec.nice = 5;
    spec.cwd = Some(spira_provider_sdk::paths::USR_BIN.into());
    spec.output_append = Some(log.clone());
    f.ended(&f.start(spec).unwrap());
    let said = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<&str> = said.lines().collect();
    assert_eq!(
        &lines[..3],
        ["before", "5", spira_provider_sdk::paths::USR_BIN]
    );
    assert!(lines[3] == "unlimited" || lines[3].parse::<u64>().unwrap() > 1024);
}

#[test_id(t6dzxrp)]
#[test]
fn a_scope_holds_its_command_and_what_that_started_and_goes_when_the_command_does() {
    use std::os::unix::process::CommandExt as _;
    let f = Fixture::new("scope");
    let name = format!("spira-test-{}.scope", f.tag);
    let pids = f.file("pids");
    let (store, scope) = (f.store.clone(), name.clone());
    let mut c = std::process::Command::new(spira_provider_sdk::paths::BIN_SH);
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
    let _ = std::process::Command::new("kill")
        .arg(grandchild.to_string())
        .status();
}
