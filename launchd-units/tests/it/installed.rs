//! Installed units under this user's launchd, each test with a home of its own.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use launchd_units::{How, Installed, Phase, Record, State, Store};

const READY: &str = "perl -MIO::Socket::UNIX -e 'IO::Socket::UNIX->new(Type => SOCK_DGRAM, Peer => $ENV{NOTIFY_SOCKET})->send(shift)'";

struct Home {
    dir: testkit::TempDir,
    units: Installed,
    tag: String,
}

impl Home {
    fn new(tag: &str) -> Home {
        let tag = format!("{tag}{}", std::process::id());
        let dir = testkit::TempDir::new("lu");
        let files = dir.join(".config/systemd/user");
        std::fs::create_dir_all(&files).unwrap();
        let store = Store::at(dir.join("Library/Application Support/spira/units"));
        let supervisor = testkit::bin_exe("unit-supervise");
        let units = Installed::at(store, files, Some(supervisor)).unwrap();
        Home { dir, units, tag }
    }

    fn name(&self, unit: &str) -> String {
        format!("spira-test-{}-{unit}", self.tag)
    }

    /// `@` in `text` is this home.
    fn unit(&self, unit: &str, text: &str) -> String {
        let name = self.name(unit);
        let text = text.replace('@', &self.dir.display().to_string());
        std::fs::write(self.dir.join(".config/systemd/user").join(&name), text).unwrap();
        name
    }

    fn sh(&self, script: &str) -> String {
        let f = self.file(&format!(
            "{:x}.sh",
            script.len() * 31 + script.as_bytes()[0] as usize
        ));
        std::fs::write(&f, script).unwrap();
        format!("{} {}", spira_provider_sdk::paths::BIN_SH, f.display())
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn live(&self, name: &str) -> Option<Record> {
        self.units.store.live(name).unwrap()
    }

    fn said(&self, name: &str) -> String {
        std::fs::read_to_string(self.file(name)).unwrap_or_default()
    }

    fn ctl(&self, args: &[&str]) -> (i32, String, String) {
        let out = Command::new(testkit::bin_exe("unitctl"))
            .env("HOME", &*self.dir)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_RUNTIME_DIR")
            .arg("--user")
            .args(args)
            .output()
            .unwrap();
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap().trim().to_string();
        (
            out.status.code().unwrap(),
            text(out.stdout),
            text(out.stderr),
        )
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        // A timer first, or it starts its unit again.
        let mut all = self.units.store.all().unwrap_or_default();
        all.sort_by_key(|r| !r.name.ends_with(".timer"));
        for r in all {
            let _ = self.units.store.stop(&r.name);
            let until = Instant::now() + Duration::from_secs(15);
            while self.live(&r.name).is_some() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

fn until<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(t) = look() {
            return t;
        }
        assert!(Instant::now() < end, "never: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn runs(pid: u32) -> bool {
    spira_provider_sdk::process::info(pid).is_some_and(|i| !i.ended)
}

fn signal(pid: u32, sig: i32) {
    // SAFETY: kill takes two integers.
    unsafe { libc::kill(pid as i32, sig) };
}

#[test_id(tnsjn4x)]
#[test]
fn a_service_is_up_when_it_says_so_and_is_kept_up() {
    let h = Home::new("up");
    let run = h.sh(&format!(
        "echo run >> $H/log; sleep 0.3; echo ready >> $H/log; {READY} READY=1; exec sleep 60"
    ));
    let text = format!(
        "[Service]\nType=notify\nEnvironment=H=@\nExecStartPre=/bin/sh -c 'echo pre >> @/log'\n\
         ExecStart={run}\nExecStartPost=/bin/sh -c 'echo post $$MAINPID >> @/log'\n\
         ExecStop=/bin/sh -c 'echo stop $$MAINPID >> @/log'\n\
         ExecStopPost=/bin/sh -c 'echo after $$SERVICE_RESULT >> @/log'\nRestart=always\nRestartSec=0\n"
    );
    let a = h.unit("a.service", &text);
    h.units.start(&a).unwrap();
    let first = h.live(&a).unwrap();
    assert_eq!(first.phase, Phase::Up);
    let main = first.main.unwrap().pid;
    let log = format!("pre\nrun\nready\npost {main}\n");
    until("the command after its start", || {
        (h.said("log") == log).then_some(())
    });

    signal(main, libc::SIGKILL);
    let second = until("another run", || {
        h.live(&a)
            .filter(|r| r.phase == Phase::Up && r.invocation != first.invocation)
    });
    assert_eq!((second.restarts, second.supervisor), (1, first.supervisor));
    let end = h.units.store.end(&first.invocation).unwrap().unwrap();
    assert_eq!(end.how, How::Signal(libc::SIGKILL));

    h.units.stop(&a).unwrap();
    assert_eq!(h.units.state(&a).unwrap(), State::Inactive);
    let main = second.main.unwrap().pid;
    assert!(!runs(main));
    let log = h.said("log");
    assert!(log.contains("after signal\n"), "{log}");
    assert!(
        log.ends_with(&format!("stop {main}\nafter success\n")),
        "{log}"
    );
}

#[test_id(t91m6kd)]
#[test]
fn a_service_that_goes_quiet_is_ended_and_run_again() {
    let h = Home::new("dog");
    let run = h.sh(&format!("{READY} READY=1; exec sleep 60"));
    let text = format!(
        "[Service]\nType=notify\nWatchdogSec=1\nExecStart={run}\nRestart=on-failure\nRestartSec=0\n"
    );
    let a = h.unit("a.service", &text);
    h.units.start(&a).unwrap();
    let first = h.live(&a).unwrap();
    let end = until("its end", || h.units.store.end(&first.invocation).unwrap());
    assert_eq!(end.how, How::TimedOut(libc::SIGTERM));
    until("another run", || h.live(&a).filter(|r| r.restarts == 1));
}

#[test_id(tufpoui)]
#[test]
fn a_service_that_keeps_failing_is_left_down() {
    let h = Home::new("lim");
    let text = "[Unit]\nStartLimitIntervalSec=60\nStartLimitBurst=3\n[Service]\n\
        ExecStart=/bin/sh -c 'echo x >> @/log; exit 4'\nRestart=always\nRestartSec=0\n";
    let a = h.unit("a.service", text);
    let _ = h.units.start(&a);
    until("its giving up", || {
        (h.units.state(&a).unwrap() == State::Failed).then_some(())
    });
    assert_eq!(h.said("log"), "x\nx\nx\n");
    let (_, out, _) = h.ctl(&["show", &a, "-p", "Result,ActiveState,ExecMainStatus"]);
    assert_eq!(
        out,
        "Result=start-limit-hit\nActiveState=failed\nExecMainStatus=4"
    );
    assert_eq!(h.ctl(&["reset-failed", &a]).0, 0);
    assert_eq!(h.units.state(&a).unwrap(), State::Inactive);
}

#[test_id(tlhs23i)]
#[test]
fn a_service_outlives_its_supervisor_only_as_a_new_run() {
    let h = Home::new("sup");
    let a = h.unit(
        "a.service",
        "[Service]\nExecStart=/bin/sleep 60\nRestart=always\nRestartSec=0\n",
    );
    h.units.start(&a).unwrap();
    let first = h.live(&a).unwrap();
    signal(first.supervisor.pid, libc::SIGKILL);
    let second = until("another supervisor", || {
        h.live(&a)
            .filter(|r| r.phase == Phase::Up && r.supervisor != first.supervisor)
    });
    assert!(!runs(first.main.unwrap().pid));
    assert_ne!(first.invocation, second.invocation);
    let end = h.units.store.end(&first.invocation).unwrap().unwrap();
    assert_eq!(end.how, How::Unknown);
    h.units.stop(&a).unwrap();
    assert!(!runs(second.main.unwrap().pid));
}

#[test_id(tcqel4p)]
#[test]
fn a_oneshot_is_waited_for_and_its_failure_is_told() {
    let h = Home::new("one");
    let good = h.unit(
        "good.service",
        "[Service]\nType=oneshot\nExecStart=/bin/sh -c 'sleep 0.3; echo one >> @/log'\n\
         ExecStart=/bin/sh -c 'echo two >> @/log'\n",
    );
    h.units.start(&good).unwrap();
    assert_eq!(h.said("log"), "one\ntwo\n");
    let bad = h.unit(
        "bad.service",
        "[Service]\nType=oneshot\nExecStart=/bin/sh -c 'exit 6'\n",
    );
    let (code, _, err) = h.ctl(&["start", &bad]);
    assert_eq!(code, 1);
    assert!(err.contains("Code(6)"), "{err}");
    assert_eq!(
        h.ctl(&["is-active", &bad]),
        (3, "failed".into(), String::new())
    );
    let skipped = h.unit(
        "skipped.service",
        "[Unit]\nConditionPathExists=@/absent\n[Service]\nRestart=always\nRestartSec=0\nExecStart=/usr/bin/false\n",
    );
    h.units.start(&skipped).unwrap();
    assert_eq!(h.units.state(&skipped).unwrap(), State::Inactive);
}

#[test_id(tf42qa4)]
#[test]
fn a_mixed_stop_asks_only_the_main_process() {
    let h = Home::new("mix");
    let run = h.sh("(trap 'echo child >> $H/log' TERM; echo up >> $H/log; sleep 60 & wait; sleep 60) & trap 'echo main >> $H/log; exit 0' TERM; sleep 60 & wait");
    let text = format!("[Service]\nEnvironment=H=@\nExecStart={run}\nKillMode=mixed\n");
    let a = h.unit("a.service", &text);
    h.units.start(&a).unwrap();
    until("the child", || h.said("log").contains("up").then_some(()));
    let members = h.live(&a).unwrap().members();
    assert!(members.len() >= 3, "{members:?}");
    h.units.stop(&a).unwrap();
    assert_eq!(h.said("log"), "up\nmain\n");
    assert!(!members.into_iter().any(runs));
}

#[test_id(tvekuuy)]
#[test]
fn a_timer_starts_its_unit_again_and_again() {
    let h = Home::new("tim");
    h.unit(
        "a.service",
        "[Service]\nType=oneshot\nExecStart=/bin/sh -c 'echo x >> @/log'\n",
    );
    let t = h.unit("a.timer", "[Timer]\nOnActiveSec=1\nOnUnitActiveSec=1\n");
    h.units.start(&t).unwrap();
    assert_eq!(h.units.state(&t).unwrap(), State::Active);
    assert_eq!(h.said("log"), "");
    until("a third elapse", || {
        (h.said("log").len() >= 6).then_some(())
    });
    let (_, out, _) = h.ctl(&["show", &t, "-p", "SubState,Unit"]);
    assert_eq!(
        out,
        format!("SubState=waiting\nUnit={}", h.name("a.service"))
    );
    h.units.stop(&t).unwrap();
    let last = h.units.last_elapse(&t).unwrap();
    std::thread::sleep(Duration::from_millis(1300));
    assert_eq!(h.units.last_elapse(&t), Some(last));
}

#[test_id(t5h4e9m)]
#[test]
fn a_persistent_timer_makes_up_for_an_elapse_it_was_down_for() {
    let h = Home::new("per");
    h.unit(
        "a.service",
        "[Service]\nType=oneshot\nExecStart=/bin/sh -c 'echo x >> @/log'\n",
    );
    let t = h.unit(
        "a.timer",
        "[Timer]\nOnCalendar=*-*-* 03:00:00\nPersistent=true\n",
    );
    h.units.start(&t).unwrap();
    h.units.stop(&t).unwrap();
    assert_eq!(h.said("log"), "");
    let stamps = h.units.store.root().join("stamps");
    std::fs::write(stamps.join(&t), "1000").unwrap();
    h.units.start(&t).unwrap();
    until("the one missed", || (h.said("log") == "x\n").then_some(()));
}

#[test_id(tpj5qrj)]
#[test]
fn unitctl_speaks_as_systemctl_does() {
    let h = Home::new("ctl");
    let whole = h.unit(
        "w.service",
        "[Unit]\nDescription=The whole\n[Service]\nExecStart=/bin/sleep 60\nTimeoutStopSec=90\nRestartSec=5\nCPUQuota=5%\n[Install]\nWantedBy=default.target\n",
    );
    let homed = h.unit(
        "h.service",
        "[Service]\nType=oneshot\nExecStart=/bin/sh -c 'echo $$HOME > @/home'\n",
    );
    assert_eq!(h.ctl(&["start", &homed]).0, 0);
    assert_eq!(h.said("home").trim(), h.dir.display().to_string());
    std::fs::remove_file(h.file(".config/systemd/user").join(&homed)).unwrap();
    let part = h.unit(
        "p.service",
        &format!(
            "[Unit]\nPartOf={whole}\nRefuseManualStop=yes\n[Service]\nExecStart=/bin/sleep 60\n"
        ),
    );
    let w = whole.as_str();
    assert_eq!(
        h.ctl(&["is-enabled", w]),
        (1, "disabled".into(), String::new())
    );
    let (code, out, err) = h.ctl(&["is-enabled", &h.name("absent")]);
    assert_eq!((code, out.as_str()), (4, ""), "{err}");
    assert_eq!(
        h.ctl(&["enable", "--now", w]),
        (0, String::new(), String::new())
    );
    assert_eq!(h.ctl(&["is-enabled", w]).1, "enabled");
    assert_eq!(h.ctl(&["is-active", w]).1, "active");
    let agent = h.said("Library/LaunchAgents/spira-units.plist");
    assert!(agent.contains("start-enabled"), "{agent}");
    let pid = h.live(w).unwrap().main.unwrap().pid.to_string();
    assert_eq!(h.ctl(&["show", w, "-p", "MainPID", "--value"]).1, pid);
    let shown = h
        .ctl(&["show", w, "-p", "RestartUSec", "-p", "TimeoutStopUSec"])
        .1;
    assert_eq!(shown, "RestartUSec=5s\nTimeoutStopUSec=1min 30s");
    let line = format!("{w} loaded active running The whole");
    let glob = format!("spira-test-{}*", h.tag);
    assert_eq!(
        h.ctl(&["list-units", "--state=active", "--no-legend", &glob])
            .1,
        line
    );
    assert_eq!(
        h.ctl(&["list-unit-files", "--no-legend", &glob])
            .1
            .lines()
            .count(),
        2
    );
    assert!(h.ctl(&["status", w]).1.contains("Not held: CPUQuota"));

    assert_eq!(h.ctl(&["start", &part]).0, 0);
    let (code, _, err) = h.ctl(&["stop", &part]);
    assert!(code == 1 && err.contains("Operation refused"), "{err}");
    let before = h.live(&part).unwrap();
    assert_eq!(h.ctl(&["restart", w]).0, 0);
    let after = until("its part", || h.live(&part));
    assert_ne!(before.invocation, after.invocation);

    assert_eq!(h.ctl(&["disable", "--now", w]).0, 0);
    assert_eq!(h.ctl(&["is-active", w]).1, "inactive");
    assert!(!Path::new(&h.file("Library/LaunchAgents/spira-units.plist")).exists());
    let (code, _, err) = h.ctl(&["start", &h.name("absent")]);
    assert!(code == 1 && err.contains("not found"), "{err}");
    assert_eq!(h.ctl(&["freeze", w]).0, 1);
    assert_eq!(h.ctl(&["show", "--sideways", w]).0, 1);
}

#[test_id(t38hyi4)]
#[test]
fn a_command_given_no_file_runs_as_told_and_what_it_leaves_stays_until_stopped() {
    let h = Home::new("run");
    let name = h.name("a.service");
    let settings = [
        "RemainAfterExit=yes".to_string(),
        "CPUWeight=20".into(),
        "MemoryMax=1".into(),
        format!("StandardOutput=append:{}", h.file("out").display()),
    ];
    let argv = [
        spira_provider_sdk::paths::BIN_SH,
        "-c",
        "echo \"$A\" $(ps -o nice= -p $$); sleep 600 &",
    ];
    let argv = argv.map(String::from).to_vec();
    let env = vec![("A".into(), "$A 'as is'".into())];
    let not_held = h.units.run(&name, &settings, env, argv).unwrap();
    assert_eq!(not_held, ["MemoryMax"]);
    until("its command to leave one process", || {
        let left = h.live(&name)?.members().len();
        (left == 1 && !h.said("out").is_empty() && h.units.state(&name).unwrap() == State::Active)
            .then_some(())
    });
    assert_eq!(h.said("out"), "$A 'as is' 7\n");
    h.units.stop(&name).unwrap();
    assert_eq!(h.units.state(&name).unwrap(), State::Inactive);
}

#[test_id(t8cgngz)]
#[test]
fn each_name_the_setup_makes_runs_unitctl_as_that_program() {
    let release = testkit::TempDir::new("lu-names");
    std::fs::create_dir_all(release.join("bin")).unwrap();
    std::os::unix::fs::symlink(testkit::bin_exe("unitctl"), release.join("bin/unitctl")).unwrap();
    launchd_units::make_systemd_links(&release).unwrap();
    for dir in ["bin", "spira"] {
        for (name, said) in [
            ("systemctl", "unrecognized option '--no-such'"),
            (
                "systemd-run",
                "systemd-run: unrecognized option '--no-such'",
            ),
            (
                "systemd-notify",
                "systemd-notify: unrecognized option '--no-such'",
            ),
        ] {
            let out = Command::new(release.join(dir).join(name))
                .env("HOME", &*release)
                .arg("--no-such")
                .output()
                .unwrap();
            let err = String::from_utf8(out.stderr).unwrap();
            assert_eq!(err.trim(), said, "{dir}/{name}");
        }
    }
}
