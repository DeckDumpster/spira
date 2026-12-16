//! `world drain` as a binary: help and refusals leave every observable untouched; a
//! well-formed drain changes all of them.

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use spira_otel::metrics::process::DEADLINE_ENV;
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

    /// A world already stopped, draining and holding a scoped stop on R.
    fn seeded(name: &str) -> (Rig, BTreeMap<String, Vec<u8>>) {
        let rig = Rig::new(name);
        std::fs::write(rig.run_dir().join("world.draining"), "seed").unwrap();
        std::fs::write(rig.run_dir().join("world.halted"), "seed").unwrap();
        spira_config::scoped_stop::pause_repo_typed(
            &rig.run_dir(),
            "R",
            &["claims".to_string()],
            "o",
            "x",
            "y",
            1,
            tsd::stop::Reason::Operator,
            None,
        )
        .unwrap();
        let before = rig.run_bytes();
        (rig, before)
    }

    fn run_bytes(&self) -> BTreeMap<String, Vec<u8>> {
        fn walk(
            dir: &std::path::Path,
            root: &std::path::Path,
            out: &mut BTreeMap<String, Vec<u8>>,
        ) {
            for e in std::fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    walk(&p, root, out);
                } else {
                    let key = p.strip_prefix(root).unwrap().display().to_string();
                    out.insert(key, std::fs::read(&p).unwrap());
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(&self.run_dir(), &self.run_dir(), &mut out);
        out
    }

    fn unchanged(&self, before: &BTreeMap<String, Vec<u8>>, what: &str) {
        assert_eq!(&self.run_bytes(), before, "{what}: run directory changed");
        assert_eq!(
            self.connections.load(Ordering::SeqCst),
            0,
            "{what}: socket contacted"
        );
        assert!(
            !self.pushed().contains(STATE_CHANGES),
            "{what}: state change counted"
        );
    }

    /// The push is waited for, so the program may not drop it for being slow on a loaded host.
    fn world(&self, args: &[&str]) -> Ran {
        self.world_pushing_within(args, FAILSAFE)
    }

    fn world_pushing_within(&self, args: &[&str], push: Duration) -> Ran {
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
            .env(DEADLINE_ENV, push.as_millis().to_string())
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

#[test_id(twbc40c)]
#[test]
fn a_run_pushes_nothing_when_it_is_given_no_time_to_push() {
    let rig = Rig::new("push-no-time");
    std::fs::write(
        rig.run_dir().join("world.draining"),
        "stamp\nsince-epoch 1700000000\n",
    )
    .unwrap();
    let ran = rig.world_pushing_within(&["drain-check"], Duration::ZERO);
    assert_eq!(ran.code, 0, "{}{}", ran.stdout, ran.stderr);
    assert_eq!(rig.sink.received(), "");

    let ran = rig.world(&["drain-check"]);
    assert_eq!(ran.code, 0, "{}{}", ran.stdout, ran.stderr);
    rig.pushed();
}

const VERBS: [&str; 17] = [
    "stop",
    "start",
    "resume",
    "drain-check",
    "pause",
    "unpause",
    "hold-incoming",
    "release-incoming",
    "cutover-mode",
    "status",
    "scheduler-status",
    "scheduler-firings",
    "scheduler-state",
    "cockpit-age",
    "thaw-store",
    "store-maintenance",
    "scheduler-look",
];

fn usage_of(verb: &str) -> &'static str {
    match verb {
        "thaw-store" => "usage: world.sh thaw-store",
        "store-maintenance" => "usage: world store-maintenance",
        "scheduler-look" => "usage: world scheduler-look",
        _ => "drain [--until WHAT]",
    }
}

fn refusal_code(verb: &str) -> i32 {
    if verb == "thaw-store" || verb == "store-maintenance" {
        2
    } else {
        64
    }
}

fn help_holds(args: &[&str]) {
    let (rig, before) = Rig::seeded("verbs-help");
    let ran = rig.world(args);
    let what = format!("{args:?}");
    assert_eq!(ran.code, 0, "{what}: {}{}", ran.stdout, ran.stderr);
    let verb = if args[0].starts_with('-') {
        "stop"
    } else {
        args[0]
    };
    assert!(
        ran.stdout.contains(usage_of(verb)),
        "{what}: {}",
        ran.stdout
    );
    rig.unchanged(&before, &what);
}

#[test_id(tvh6n2d)]
#[test]
fn every_verb_prints_its_usage_for_help_anywhere_and_acts_on_nothing() {
    for verb in VERBS {
        for tail in [&["--help"][..], &["-h"]] {
            help_holds(&[&[verb], tail].concat());
        }
    }
    for args in [
        &["stop", "--why", "--help"][..],
        &[
            "pause", "--repo", "R", "--reason", "x", "--until", "y", "--help",
        ],
        &["unpause", "--repo", "R", "--help"],
        &["hold-incoming", "--why", "--help"],
        &["cutover-mode", "--rev", "--help"],
        &["pause", "--repo", "--help"],
        &["hold-incoming", "--why", "-h"],
        &["cutover-mode", "--rev", "-h"],
        &["scheduler-look", "--reason", "--help", "--task", "T"],
        &["store-maintenance", "--owner", "--help"],
        &["--help"],
        &["-h"],
    ] {
        help_holds(args);
    }
}

#[test_id(tvr9k4m)]
#[test]
fn every_verb_refuses_an_argument_it_does_not_accept_before_it_acts() {
    let mut cases: Vec<(Vec<&str>, &str)> = VERBS
        .iter()
        .map(|v| (vec![*v, "--bogus"], "--bogus"))
        .collect();
    cases.extend([
        (vec!["resume", "x"], "\"x\""),
        (vec!["status", "x"], "\"x\""),
        (vec!["drain-check", "x"], "\"x\""),
        (vec!["cockpit-age", "x"], "\"x\""),
        (vec!["scheduler-state", "T", "extra"], "extra"),
        (vec!["stop", "--grace", "abc"], "abc"),
        (vec!["stop", "--round-drain-timeout", "abc"], "abc"),
        (vec!["stop", "--why", "--bogus"], "--why needs a value"),
        (
            vec!["hold-incoming", "--why", "--bogus"],
            "--why needs a value",
        ),
        (
            vec!["cutover-mode", "--rev", "--bogus"],
            "--rev needs a value",
        ),
        (
            vec![
                "pause", "--repo", "R", "--reason", "--bogus", "--until", "y",
            ],
            "--reason needs a value",
        ),
        (
            vec!["scheduler-look", "--task", "T", "--reason", "--bogus"],
            "--reason is missing its value",
        ),
        (vec!["--bogus"], "--bogus"),
    ]);
    for (args, names) in cases {
        let (rig, before) = Rig::seeded("verbs-refuse");
        let ran = rig.world(&args);
        let what = format!("{args:?}");
        let code = if args[0].starts_with('-') {
            64
        } else {
            refusal_code(args[0])
        };
        assert_eq!(ran.code, code, "{what}: {}{}", ran.stdout, ran.stderr);
        assert!(ran.stderr.contains(names), "{what}: {}", ran.stderr);
        rig.unchanged(&before, &what);
    }
}

#[test_id(tvb3x7q)]
#[test]
fn bare_world_still_runs_status() {
    let rig = Rig::new("verbs-bare");
    let ran = rig.world(&[]);
    assert!(
        !ran.stdout.contains("drain [--until WHAT]")
            && !ran.stderr.contains("drain [--until WHAT]"),
        "{}{}",
        ran.stdout,
        ran.stderr
    );
    assert!(!ran.stdout.is_empty(), "{}", ran.stderr);
}

const DRAINING_SINCE: &str = "spira_world_draining_since";

impl Rig {
    /// The value of each `spira_world_draining_since` sample pushed so far. Each must be on the
    /// one unlabelled series, or a resume's 0 never supersedes the drain's start.
    fn draining_since(&self) -> Vec<f64> {
        self.sink.expect(&["spira_component_invocations"], FAILSAFE);
        spira_otel::fixture::points_in(&self.sink.raw())
            .into_iter()
            .filter(|p| p.name == DRAINING_SINCE)
            .inspect(|p| {
                assert_eq!(p.service, "spira-world");
                assert_eq!(p.labels, []);
            })
            .map(|p| p.value)
            .collect()
    }
}

fn stamp_since(rig: &Rig) -> f64 {
    let text = std::fs::read_to_string(rig.run_dir().join("world.draining")).unwrap();
    text.lines()
        .find_map(|l| l.strip_prefix("since-epoch "))
        .expect("the stamp records its start")
        .parse()
        .unwrap()
}

#[test_id(tdsn7a1)]
#[test]
fn drain_pushes_the_stamps_start_time_and_drain_check_pushes_it_again() {
    let rig = Rig::new("drain-since");
    let ran = rig.world(&["drain", "--timeout", "30"]);
    assert_eq!(ran.code, 0, "{}{}", ran.stdout, ran.stderr);
    let since = stamp_since(&rig);
    assert!(since > 1.0e9, "{since}");
    assert_eq!(rig.draining_since(), vec![since]);

    let rig2 = Rig::new("drain-since-check");
    std::fs::write(
        rig2.run_dir().join("world.draining"),
        "stamp\nrefuses\nholds\nowner o\nuntil u\nsince-epoch 1700000000\n",
    )
    .unwrap();
    let ran = rig2.world(&["drain-check"]);
    assert_eq!(ran.code, 0, "{}{}", ran.stdout, ran.stderr);
    assert_eq!(rig2.draining_since(), vec![1_700_000_000.0]);
}

#[test_id(tdsr8b2)]
#[test]
fn resume_pushes_zero_and_drain_check_without_a_stamp_pushes_nothing() {
    let rig = Rig::new("drain-since-resume");
    std::fs::write(rig.run_dir().join("world.draining"), "seed").unwrap();
    std::fs::write(rig.run_dir().join("world.halted"), "seed").unwrap();
    let ran = rig.world(&["resume"]);
    assert_eq!(ran.code, 0, "{}{}", ran.stdout, ran.stderr);
    assert_eq!(rig.draining_since(), vec![0.0]);

    let rig = Rig::new("drain-since-none");
    let ran = rig.world(&["drain-check"]);
    assert_eq!(ran.code, 0, "{}{}", ran.stdout, ran.stderr);
    assert_eq!(rig.draining_since(), Vec::<f64>::new());
}

#[test_id(t3ip21n)]
#[test]
fn drain_check_fails_on_a_stamp_it_cannot_read_and_pushes_nothing() {
    let rig = Rig::new("drain-since-unreadable");
    std::fs::create_dir(rig.run_dir().join("world.draining")).unwrap();
    let ran = rig.world(&["drain-check"]);
    assert_eq!(ran.code, 1, "{}{}", ran.stdout, ran.stderr);
    assert!(
        ran.stderr.contains("could not read the drain stamp"),
        "{}",
        ran.stderr
    );
    assert_eq!(rig.draining_since(), Vec::<f64>::new());
}

#[test_id(t7yq8kw)]
#[test]
fn a_resume_that_lifts_the_drain_pushes_zero_even_when_the_scheduler_resume_fails() {
    let rig = Rig::new("drain-since-unjournaled");
    std::fs::write(rig.run_dir().join("world.draining"), "seed").unwrap();
    let ran = rig.world(&["resume"]);
    assert_eq!(ran.code, 1, "{}{}", ran.stdout, ran.stderr);
    assert!(!rig.run_dir().join("world.draining").exists());
    assert_eq!(rig.draining_since(), vec![0.0]);
}
