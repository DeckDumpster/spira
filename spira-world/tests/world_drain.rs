//! `world drain` as a binary: help and refusals leave every observable untouched; a
//! well-formed drain changes all of them.

#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeSet;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use testkit::otlp::Sink;
use testkit::TempDir;

const FAILSAFE: Duration = Duration::from_secs(30);
const STATE_CHANGES: &str = "spira_world_state_changes";

struct Rig {
    d: TempDir,
    toml: PathBuf,
    sink: Sink,
    connections: Arc<AtomicUsize>,
}

struct Ran {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Rig {
    fn new(name: &str) -> Rig {
        let d = TempDir::new(name);
        for dir in ["run", "release/bin", "home"] {
            std::fs::create_dir_all(d.path().join(dir)).unwrap();
        }
        testkit::write_exe(d.path().join("systemctl"), "#!/bin/sh\nexit 0\n");
        let listener = UnixListener::bind(d.path().join("scheduler.sock")).unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&connections);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                seen.fetch_add(1, Ordering::SeqCst);
                drop(stream);
            }
        });
        let sink = Sink::start();
        let at = |p: &str| d.path().join(p).display().to_string();
        let toml = spira_config::process::fixture_toml(
            d.path(),
            &[
                ("SPIRA_WORKSPACES", &d.path().display().to_string()),
                ("SPIRA_RUN", &at("run")),
                ("SPIRA_MAIL", &at("mail")),
                ("SPIRA_LC_STORE_PATH", &at("control.db")),
                ("SPIRA_LC_SOCKET", &at("lc.sock")),
                ("SPIRA_RUNTIME_SOCKET", &at("scheduler.sock")),
                ("SPIRA_VICTORIALOGS_URL", "http://127.0.0.1:9"),
                ("SPIRA_METRICS_ENDPOINT", &sink.addr),
            ],
        );
        Rig {
            d,
            toml,
            sink,
            connections,
        }
    }

    fn run_dir(&self) -> PathBuf {
        self.d.path().join("run")
    }

    fn run_listing(&self) -> BTreeSet<String> {
        std::fs::read_dir(self.run_dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    fn world(&self, args: &[&str]) -> Ran {
        let d = self.d.path();
        let out = Command::new(testkit::bin_exe("world"))
            .args(args)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("SPIRA_TOML", &self.toml)
            .env("SPIRA_RELEASE", d.join("release"))
            .env(
                "SPIRA_HOME",
                spira_config::resolve::locate_home_for_process().unwrap(),
            )
            .env("SPIRA_SYSTEMCTL", d.join("systemctl"))
            .env("HOME", d.join("home"))
            .output()
            .unwrap();
        Ran {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    /// The program has pushed its run metrics, which it does as it exits.
    fn pushed(&self) -> String {
        self.sink.expect(&["spira_component_invocations"], FAILSAFE);
        self.sink.received()
    }

    fn untouched(&self, before: &BTreeSet<String>, ran: &Ran, what: &str) {
        assert!(
            !self.run_dir().join("world.draining").exists(),
            "{what}: stamp written"
        );
        assert_eq!(&self.run_listing(), before, "{what}: run directory changed");
        assert_eq!(
            self.connections.load(Ordering::SeqCst),
            0,
            "{what}: socket contacted"
        );
        assert!(
            !self.pushed().contains(STATE_CHANGES),
            "{what}: state change counted ({ran_out})",
            ran_out = ran.stdout
        );
    }
}

#[test_id(tdrh1p4)]
#[test]
fn drain_help_prints_the_usage_and_drains_nothing() {
    let cases: [&[&str]; 7] = [
        &["drain", "--help"],
        &["drain", "-h"],
        &["drain", "--owner", "o", "--help"],
        &["drain", "--until", "--help"],
        &["drain", "--owner", "-h"],
        &["drain", "--bogus", "--help"],
        &["drain", "--timeout", "--help"],
    ];
    for args in cases {
        let rig = Rig::new("drain-help");
        let before = rig.run_listing();
        let ran = rig.world(args);
        let what = format!("{args:?}");
        assert_eq!(ran.code, 0, "{what}: {}{}", ran.stdout, ran.stderr);
        assert!(
            ran.stdout.contains("drain [--until WHAT]"),
            "{what}: {}",
            ran.stdout
        );
        assert!(!ran.stdout.contains("DRAINED"), "{what}: {}", ran.stdout);
        rig.untouched(&before, &ran, &what);
    }
}

#[test_id(tdrr2k8)]
#[test]
fn drain_refuses_a_bad_argument_before_it_drains() {
    let cases: [(&[&str], &str); 8] = [
        (&["drain", "--bogus"], "--bogus"),
        (&["drain", "--timeout"], "--timeout"),
        (&["drain", "--timeout", "abc"], "abc"),
        (&["drain", "--for", "abc"], "abc"),
        (&["drain", "--deadline", "abc"], "abc"),
        (&["drain", "--owner-pid", "abc"], "abc"),
        (&["drain", "--owner", "--reboot"], "--owner needs a value"),
        (&["drain", "--until", "--bogus"], "--until needs a value"),
    ];
    for (args, names) in cases {
        let rig = Rig::new("drain-refuse");
        let before = rig.run_listing();
        let ran = rig.world(args);
        let what = format!("{args:?}");
        assert_eq!(ran.code, 64, "{what}: {}{}", ran.stdout, ran.stderr);
        assert!(ran.stderr.contains(names), "{what}: {}", ran.stderr);
        assert!(
            ran.stderr.contains("nothing was drained"),
            "{what}: {}",
            ran.stderr
        );
        assert!(
            ran.stderr.contains("drain [--until WHAT]"),
            "{what}: {}",
            ran.stderr
        );
        rig.untouched(&before, &ran, &what);
    }
}

#[test_id(tdrp3c6)]
#[test]
fn a_well_formed_drain_stamps_contacts_the_socket_and_counts_the_change() {
    let rig = Rig::new("drain-control");
    let ran = rig.world(&["drain", "--timeout", "30"]);
    assert_eq!(ran.code, 0, "{}{}", ran.stdout, ran.stderr);
    assert!(rig.run_dir().join("world.draining").exists());
    assert!(rig.connections.load(Ordering::SeqCst) > 0);
    rig.sink.expect(&[STATE_CHANGES], FAILSAFE);
}
