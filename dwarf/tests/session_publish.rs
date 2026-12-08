// covers: dwarf/src/session_feed.rs dwarf/src/run.rs
//! A whole run, claim to teardown, publishing its session to a real broker. The model session is
//! a fake launcher; git is real.
#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeMap;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use dwarf::conf::{Conf, Rune};
use dwarf::ledger::Ledger;
use dwarf::ports::{Bd, Env, Exec, RealGit, Seam};
use dwarf::run::{Deps, Mode, Run, State};
use dwarf::seam::Snapshot;
use dwarf::session::{Launcher, SessionSpec, Stop};
use dwarf::util::{Out, Sink};
use serde_json::{json, Value};
use testkit::broker::{Broker, Subscriber};

/// Bounds each wait on the broker or the heartbeat so a broken one fails instead of hanging.
const FAILSAFE: Duration = Duration::from_secs(30);
const NOW: i64 = 1_800_000_000;
const SESSION_RC: i32 = 7;
const STATE: &str = "session/sp-x/state";

fn next(s: &mut Subscriber) -> Value {
    serde_json::from_slice(&s.recv().payload).unwrap()
}

/// The retained state a subscriber arriving now is handed.
fn retained_state(socket: &Path) -> Value {
    next(&mut Subscriber::to(socket, &[STATE]))
}

/// The lifecycle store, the claim, and the seam of one directed claim of sp-x.
#[derive(Default)]
struct Store {
    holder: Mutex<String>,
    calls: Mutex<Vec<String>>,
    renewed: Condvar,
    /// What `spira-lc renew` exits with.
    renew_rc: AtomicI32,
    /// Holds the run inside `phase building` until the heartbeat has renewed.
    hold_building: bool,
}

impl Store {
    /// Waits for `n` renewals after this call. A beat reads the clock before it renews, so
    /// after two a whole beat has run on what the test last set.
    fn await_renewals(&self, n: usize) {
        assert!(self.renewed_within(n), "the heartbeat stopped renewing");
    }

    fn renewed_within(&self, n: usize) -> bool {
        let count = |c: &[String]| c.iter().filter(|v| *v == "renew").count();
        let calls = self.calls.lock().unwrap();
        let want = count(&calls) + n;
        let (_calls, waited) = self
            .renewed
            .wait_timeout_while(calls, FAILSAFE, |c| count(c) < want)
            .unwrap();
        !waited.timed_out()
    }
}

impl Exec for Store {
    fn exec(&self, prog: &str, args: &[String], _: Option<Vec<u8>>, _: Option<&Path>) -> Out {
        let verb = args.first().map(String::as_str).unwrap_or("");
        if prog == "spira-lc" && verb != "show" {
            self.calls.lock().unwrap().push(verb.to_string());
            self.renewed.notify_all();
        }
        // No panic here: unwinding out of `Run::main` would wait forever on the heartbeat.
        if self.hold_building && verb == "phase" && args.last().is_some_and(|p| p == "building") {
            self.renewed_within(1);
        }
        match (prog, verb) {
            ("spira-claim", "stack") => Out::ok(r#"{"claimable":true,"stack":{},"stack_depth":0,"stack_max_depth":4}"#),
            ("spira-claim", "rejections") => Out::ok(r#"{"rejections":0,"stronger_rejections":0,"history":[]}"#),
            ("spira-lc", "list") => Out::ok("[]"),
            ("spira-lc", "renew") => Out { code: self.renew_rc.load(Ordering::SeqCst), stdout: String::new(), stderr: String::new() },
            ("spira-lc", "show") => Out::ok(json!({"bead": {"bead_id": "sp-x", "state": "WORKING", "holder": *self.holder.lock().unwrap(), "holds": [], "builder_claims": "4"}}).to_string()),
            _ => Out::ok(""),
        }
    }
}

impl Seam for Store {
    fn call(&self, f: &str, a: &[String]) -> Out {
        if f == "lc_claim_bead" {
            *self.holder.lock().unwrap() = a[1].clone();
        }
        Out::ok("")
    }
}

struct Beads;
impl Bd for Beads {
    fn bd(&self, args: &[String]) -> Out {
        match args.first().map(String::as_str) {
            Some("show") => Out::ok(r#"[{"id":"sp-x","title":"t","description":"d","labels":[]}]"#),
            _ => Out::ok("[]"),
        }
    }
}

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);
impl Sink for Lines {
    fn out(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_string());
    }
    fn err(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_string());
    }
}

/// A panic in the session is held until the run ends: unwinding out of `Run::main` would wait
/// forever on a heartbeat nothing told to stop.
struct Session<'a> {
    during: Box<dyn Fn() + Send + Sync + 'a>,
    panicked: Mutex<Option<Box<dyn std::any::Any + Send>>>,
}
impl Launcher for Session<'_> {
    fn run(&self, _: &SessionSpec, _: &Stop) -> i32 {
        if let Err(why) = catch_unwind(AssertUnwindSafe(|| (self.during)())) {
            *self.panicked.lock().unwrap() = Some(why);
        }
        SESSION_RC
    }
}

struct Outcome {
    exit: i32,
    session_rc: i32,
    /// Each lifecycle call's verb, in order.
    calls: Vec<String>,
    lease_written: bool,
    log: String,
}

/// `Run::main` over a fresh run directory and repository, publishing to `socket`;
/// `during` is the model session.
fn run(
    socket: &Path,
    store: &Store,
    clock: &AtomicI64,
    during: impl Fn() + Send + Sync,
) -> Outcome {
    let dir = testkit::TempDir::new("dwarf-pub");
    let run_dir = dir.join("run");
    let repo = dir.join("repo");
    let home = dir.join("home");
    for d in [&run_dir, &repo, &home.join("runes")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(home.join("runes/builder.md"), "You are a builder.").unwrap();
    testkit::git(&repo, &["init", "-q", "-b", "main"]);
    testkit::git(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
    let map = dir.join("repos");
    std::fs::write(&map, format!("shared {} pr main\n", repo.display())).unwrap();
    let bin = dir.join("model-bin");
    std::fs::create_dir_all(&bin).unwrap();
    testkit::write_exe(bin.join("work"), "#!/bin/sh\n");

    let doc = spira_config::validate(&spira_config::process::complete_fixture_text()).unwrap();
    let mut vars: BTreeMap<String, String> = spira_config::spira_string_map(&doc)
        .into_iter()
        .map(|(k, v)| {
            if k.starts_with("COCKPIT_") {
                (k, v)
            } else {
                (format!("SPIRA_{k}"), v)
            }
        })
        .collect();
    let toml = spira_config::resolve::locate_home_for_process()
        .unwrap()
        .join("testlib/complete.toml");
    for (k, v) in [
        ("SPIRA_TOML", toml.display().to_string()),
        ("SPIRA_RUN", run_dir.display().to_string()),
        ("SPIRA_REPO", repo.display().to_string()),
        ("SPIRA_HOME_REPO", "shared".to_string()),
        ("SPIRA_REPO_MAP", map.display().to_string()),
        ("SPIRA_MAIL", dir.join("mail").display().to_string()),
        ("SPIRA_BROKER_SOCKET", socket.display().to_string()),
        ("SPIRA_METRICS_ENDPOINT", String::new()),
        ("SPIRA_SCOPE_LABEL", String::new()),
        ("SPIRA_ADMIT_JITTER_SECS", "0".to_string()),
        ("SPIRA_THRASH_MINUTES", "100000".to_string()),
    ] {
        vars.insert(k.to_string(), v);
    }
    let process: BTreeMap<String, String> = std::env::vars()
        .filter(|(k, _)| k == "PATH" || k == "HOME" || k == "TMPDIR")
        .collect();
    let env = Env::new(process.clone(), process);
    env.set(
        spira_config::release_env::MODEL_BIN_OVERRIDE_ENV,
        &bin.display().to_string(),
    );
    let conf = Conf::new(
        &Snapshot {
            vars,
            ..Default::default()
        },
        &home,
    );
    let mut rune = Rune::from_vars(
        "builder",
        &BTreeMap::from([("RUNE_LABELS".to_string(), "plan".to_string())]),
    );
    rune.static_prompt = true;
    rune.heartbeat_seconds = 1;
    // Longer than any jump of the clock, so the still trace never lapses the lease.
    rune.lease_minutes = Some(600);
    let lease = run_dir.join("dwarf/sp-x.lease");
    let lease_written = AtomicBool::new(false);
    let session = Session {
        during: Box::new(|| {
            store.await_renewals(1);
            lease_written.store(lease.is_file(), Ordering::SeqCst);
            during();
        }),
        panicked: Mutex::new(None),
    };
    let sink = Lines::default();
    let git_port = RealGit { env: &env };
    let now = || clock.load(Ordering::SeqCst);
    let mut r = Run {
        d: Deps {
            bd: &Beads,
            seam: store,
            git: &git_port,
            exec: store,
            launcher: &session,
            sink: &sink,
            env: &env,
            clock: &now,
            sleep: &|_| {},
        },
        ledger: Ledger {
            path: run_dir.join("dwarf-ledger.log"),
            dry: false,
        },
        conf,
        rune,
        snap: Snapshot::default(),
        mode: Mode::Directed(dwarf::direct::Direct {
            bead: "sp-x".into(),
            by: "test".into(),
            reason: "test".into(),
            replaced: None,
        }),
        pid: std::process::id(),
        own_unit: String::new(),
        t0: NOW,
        bus: spira_pub::report::Bus::Off,
        claim_bin: "spira-claim".into(),
        stop: Arc::new(Stop::default()),
        hb_shutdown: Arc::new(AtomicBool::new(false)),
        hb_done: Arc::new(AtomicBool::new(false)),
        rune_file: PathBuf::new(),
        s: State::default(),
    };
    let cwd = std::env::current_dir().unwrap();
    let exit = r.main();
    std::env::set_current_dir(cwd).unwrap();
    if let Some(why) = session.panicked.lock().unwrap().take() {
        resume_unwind(why);
    }
    let session_rc = r.s.session_rc;
    let log = sink.0.lock().unwrap().join("\n");
    Outcome {
        exit,
        session_rc,
        calls: store.calls.lock().unwrap().clone(),
        lease_written: lease_written.load(Ordering::SeqCst),
        log,
    }
}

/// What two runs of the same work must agree on. Beats are timed by the wall clock, so
/// renewals are left out here and each run is separately required to have made one.
fn compared(o: &Outcome) -> (i32, i32, Vec<String>) {
    let calls = o.calls.iter().filter(|v| *v != "renew").cloned().collect();
    (o.exit, o.session_rc, calls)
}

fn renewed(o: &Outcome) -> bool {
    o.calls.iter().any(|v| v == "renew")
}

/// A run moves this process into its worktree, so one at a time.
static ONE_RUN: Mutex<()> = Mutex::new(());

#[test_id(trt6vvp)]
#[test]
fn a_run_publishes_its_session_started_then_ended_and_runs_the_same_with_the_broker_stopped() {
    let _one = ONE_RUN.lock().unwrap_or_else(|e| e.into_inner());
    let mut broker = Broker::up();
    let watching = Mutex::new(Subscriber::to(broker.socket(), &[STATE]));
    let seen = Mutex::new(Vec::new());
    let clock = AtomicI64::new(NOW);
    let up = run(broker.socket(), &Store::default(), &clock, || {
        seen.lock()
            .unwrap()
            .push(next(&mut watching.lock().unwrap()))
    });
    let mut watching = watching.into_inner().unwrap();
    let started = seen
        .lock()
        .unwrap()
        .pop()
        .unwrap_or_else(|| panic!("no session ran:\n{}", up.log));
    assert_eq!(
        started,
        json!({"state": "started", "bead": "sp-x", "rune": "builder", "started_at": NOW, "sessions": 4}),
        "{}",
        up.log
    );
    assert_eq!(
        next(&mut watching),
        json!({"state": "ended", "rc": SESSION_RC, "wall_s": 0, "at": NOW})
    );
    assert_eq!(
        broker.retained("session/sp-x/#"),
        [],
        "a later subscriber is handed nothing"
    );
    assert_eq!(
        up.session_rc, SESSION_RC,
        "positive control: the session ran\n{}",
        up.log
    );

    broker.stop();
    let down = run(broker.socket(), &Store::default(), &clock, || {});
    assert!(down.lease_written && up.lease_written, "{}", down.log);
    assert_eq!(compared(&down), compared(&up), "{}", down.log);
    assert!(renewed(&down) && renewed(&up), "{:?}", down.calls);
}

#[test_id(twa3euy)]
#[test]
fn a_run_held_past_a_heartbeat_before_its_session_compares_equal_to_one_not_held() {
    let _one = ONE_RUN.lock().unwrap_or_else(|e| e.into_inner());
    let mut broker = Broker::up();
    let clock = AtomicI64::new(NOW);
    let slow = Store {
        hold_building: true,
        ..Default::default()
    };
    let held = run(broker.socket(), &slow, &clock, || {});
    broker.stop();
    let free = run(broker.socket(), &Store::default(), &clock, || {});
    let at = |verb: &str| held.calls.iter().position(|v| v == verb).unwrap();
    assert!(
        held.calls[at("phase")..at("fact")].contains(&"renew".to_string()),
        "positive control: a beat fell in the hold: {:?}",
        held.calls
    );
    assert!(renewed(&held) && renewed(&free), "{:?}", free.calls);
    assert_eq!(compared(&free), compared(&held), "{}", free.log);
}

#[test_id(txcx5qi)]
#[test]
fn the_run_comparison_ignores_when_renewals_fell_and_catches_any_other_difference() {
    let of = |exit, session_rc, calls: &[&str]| Outcome {
        exit,
        session_rc,
        calls: calls.iter().map(|v| v.to_string()).collect(),
        lease_written: true,
        log: String::new(),
    };
    let base = compared(&of(0, 7, &["phase", "renew", "phase", "fact"]));
    assert_eq!(
        compared(&of(
            0,
            7,
            &["renew", "phase", "phase", "renew", "fact", "renew"]
        )),
        base
    );
    for other in [
        of(0, 7, &["phase", "renew", "phase", "fact", "unclaim"]),
        of(0, 7, &["phase", "renew", "phase"]),
        of(0, 7, &["phase", "renew", "fact"]),
        of(0, 7, &["phase", "renew", "phase", "phase", "fact"]),
        of(0, 7, &["fact", "renew", "phase", "phase"]),
        of(1, 7, &["phase", "renew", "phase", "fact"]),
        of(0, 0, &["phase", "renew", "phase", "fact"]),
    ] {
        assert_ne!(compared(&other), base, "{:?}", other.calls);
    }
}

#[test_id(tk4kxi3)]
#[test]
fn a_runs_heartbeat_publishes_its_age_and_lingering_the_configured_time_after_the_item_is_first_seen_to_have_left_working(
) {
    let _one = ONE_RUN.lock().unwrap_or_else(|e| e.into_inner());
    let broker = Broker::up();
    let socket = broker.socket().to_path_buf();
    let (store, clock) = (Store::default(), AtomicI64::new(NOW));
    let at = |secs: i64| clock.store(NOW + secs, Ordering::SeqCst);
    let renewals_exit = |rc: i32| {
        store.renew_rc.store(rc, Ordering::SeqCst);
        store.await_renewals(2);
    };
    // The fixture configures the linger time as 301, not the shipped 300.
    let linger = 301;
    let left = 910;
    let seen = Mutex::new(Vec::new());
    let outcome = run(&socket, &store, &clock, || {
        let mut age = Subscriber::to(&socket, &["session/sp-x/age/15m"]);
        at(900);
        let aged = next(&mut age);
        // Neither "cannot tell" nor a refused event says the item left WORKING; exit 1 does.
        renewals_exit(2);
        renewals_exit(3);
        at(left);
        store.await_renewals(2);
        renewals_exit(1);
        // An unsteady store afterwards does not restart the wait.
        renewals_exit(2);
        at(1000);
        store.await_renewals(2);
        renewals_exit(3);
        at(left + linger - 1);
        store.await_renewals(2);
        let before = retained_state(&socket);
        at(left + linger);
        store.await_renewals(2);
        *seen.lock().unwrap() = vec![aged, before, retained_state(&socket)];
    });
    let seen = std::mem::take(&mut *seen.lock().unwrap());
    assert_eq!(seen.len(), 3, "{}", outcome.log);
    assert_eq!(seen[0], json!({"at": NOW + 900, "sessions": 4}));
    assert_eq!(seen[1]["state"], "started", "not before: {}", seen[1]);
    assert_eq!(
        seen[2],
        json!({"state": "lingering", "at": NOW + left + linger, "sessions": 4})
    );
}

#[test_id(tgx0nj9)]
#[test]
fn a_subscriber_arriving_after_an_aged_session_ended_is_handed_nothing_for_it() {
    let _one = ONE_RUN.lock().unwrap_or_else(|e| e.into_inner());
    let broker = Broker::up();
    let socket = broker.socket().to_path_buf();
    let clock = AtomicI64::new(NOW);
    let during = Mutex::new(Vec::new());
    let outcome = run(&socket, &Store::default(), &clock, || {
        let mut age = Subscriber::to(&socket, &["session/sp-x/age/15m"]);
        clock.store(NOW + 900, Ordering::SeqCst);
        next(&mut age);
        *during.lock().unwrap() = broker.retained("session/sp-x/#");
    });
    let mut during: Vec<String> = during
        .into_inner()
        .unwrap()
        .into_iter()
        .map(|(topic, _)| topic)
        .collect();
    during.sort();
    assert_eq!(
        during,
        ["session/sp-x/age/15m", STATE],
        "positive control\n{}",
        outcome.log
    );
    assert_eq!(broker.retained("session/#"), [], "{}", outcome.log);
}

#[test_id(twonu66)]
#[test]
fn a_broker_restarted_during_a_session_is_told_the_session_state_again() {
    let _one = ONE_RUN.lock().unwrap_or_else(|e| e.into_inner());
    let broker = Mutex::new(Broker::up());
    let socket = broker.lock().unwrap().socket().to_path_buf();
    let told = Mutex::new(None);
    let outcome = run(&socket, &Store::default(), &AtomicI64::new(NOW), || {
        let before = retained_state(&socket);
        broker.lock().unwrap().restart();
        let after = retained_state(&socket);
        *told.lock().unwrap() = Some((before, after));
    });
    let (before, after) = told
        .lock()
        .unwrap()
        .take()
        .unwrap_or_else(|| panic!("no session ran:\n{}", outcome.log));
    assert_eq!(before["state"], "started");
    assert_eq!(after, before);
}

const REFUSED: &str = "The work is finished and checked, but work submit refuses: spira-lc content: cannot tell\nmore";

/// A dwarf over the run directory `dir` at `NOW + at`, publishing on `socket`.
fn dwarf_at(dir: &Path, socket: &Path, at: i64, act: impl FnOnce(&mut Run)) {
    let doc = spira_config::validate(&spira_config::process::complete_fixture_text()).unwrap();
    let mut vars: BTreeMap<String, String> = spira_config::spira_string_map(&doc)
        .into_iter()
        .map(|(k, v)| (format!("SPIRA_{k}"), v))
        .collect();
    vars.insert("SPIRA_RUN".into(), dir.display().to_string());
    let conf = Conf::new(
        &Snapshot {
            vars,
            ..Default::default()
        },
        Path::new("h/spira"),
    );
    let (store, sink) = (Store::default(), Lines::default());
    let env = Env::new(BTreeMap::new(), BTreeMap::new());
    let git_port = RealGit { env: &env };
    let session = Session {
        during: Box::new(|| {}),
        panicked: Mutex::new(None),
    };
    let now = move || NOW + at;
    let mut r = Run {
        d: Deps {
            bd: &Beads,
            seam: &store,
            git: &git_port,
            exec: &store,
            launcher: &session,
            sink: &sink,
            env: &env,
            clock: &now,
            sleep: &|_| {},
        },
        ledger: Ledger {
            path: dir.join("dwarf-ledger.log"),
            dry: true,
        },
        conf,
        rune: Rune::from_vars("builder", &BTreeMap::new()),
        snap: Snapshot::default(),
        mode: Mode::DryRun,
        pid: std::process::id(),
        own_unit: String::new(),
        t0: NOW,
        bus: spira_pub::report::Bus::At(socket.to_path_buf()),
        claim_bin: String::new(),
        stop: Arc::new(Stop::default()),
        hb_shutdown: Arc::new(AtomicBool::new(false)),
        hb_done: Arc::new(AtomicBool::new(true)),
        rune_file: PathBuf::new(),
        s: State::default(),
    };
    act(&mut r);
}

/// `report_refused_submit` for `bead` at `NOW`.
fn refuse(dir: &Path, socket: &Path, bead: &str) {
    refuse_at(dir, socket, 0, bead);
}

fn refuse_at(dir: &Path, socket: &Path, at: i64, bead: &str) {
    dwarf_at(dir, socket, at, |r| r.report_refused_submit(bead, REFUSED));
}

/// A whole teardown, with no refusal of its own, at `NOW + at`.
fn teardown(dir: &Path, socket: &Path, at: i64) {
    dwarf_at(dir, socket, at, |r| {
        r.teardown(0);
    });
}

const BLOCKED: &str = "watch/dwarf/submit-blocked";

/// What a subscriber arriving now is handed for the dwarf's conditions.
fn standing(broker: &Broker) -> Vec<(String, Value)> {
    broker
        .retained("watch/dwarf/#")
        .into_iter()
        .map(|(t, v)| (t, serde_json::from_str(&v).unwrap()))
        .collect()
}

/// What `watch/dwarf/event` carries while `act` runs, closed off by a report of the test's own.
fn reported(broker: &Broker, act: impl FnOnce()) -> Vec<String> {
    let mut watching = Subscriber::to(broker.socket(), &["watch/dwarf/event"]);
    act();
    let end = spira_pub::report::Reporter {
        bus: spira_pub::report::Bus::At(broker.socket().to_path_buf()),
        name: "dwarf".into(),
    };
    end.report("end", 1).unwrap();
    std::iter::from_fn(|| next(&mut watching)["text"].as_str().map(str::to_string))
        .take_while(|t| t != "end")
        .collect()
}

fn logged(dir: &Path, bead: &str, ago: i64) {
    let line = format!(
        "{} SUBMIT REFUSED {bead}: work submit refuses\n",
        dwarf::util::iso_utc(NOW - ago)
    );
    std::fs::write(dir.join("dwarf-submit-refused.log"), line).unwrap();
}

#[test_id(txjv53k)]
#[test]
fn the_same_bead_or_an_old_line_is_not_a_second_bead() {
    for (bead, ago) in [("sp-a", 300), ("sp-b", 700)] {
        let (broker, dir) = (Broker::up(), testkit::TempDir::new("dwarf-refused-one"));
        logged(dir.path(), bead, ago);
        let said = reported(&broker, || refuse(dir.path(), broker.socket(), "sp-a"));
        assert_eq!(said.len(), 1, "{bead}: {said:?}");
    }
}

#[test_id(t0iob5k)]
#[test]
fn a_page_the_broker_missed_is_retained_by_a_later_teardown_with_no_refusal() {
    let (mut broker, dir) = (Broker::up(), testkit::TempDir::new("dwarf-refused-owed"));
    broker.stop();
    refuse(dir.path(), broker.socket(), "sp-a");
    refuse(dir.path(), broker.socket(), "sp-b");
    broker.restart();
    assert_eq!(standing(&broker), vec![]);
    teardown(dir.path(), broker.socket(), 60);
    let held = standing(&broker);
    assert!(
        matches!(held.as_slice(), [(t, v)] if t == BLOCKED && v["since"] == NOW),
        "{held:?}"
    );
}

#[test_id(t4a7jrs)]
#[test]
fn a_teardown_after_the_window_clears_the_page() {
    let (broker, dir) = (Broker::up(), testkit::TempDir::new("dwarf-refused-past"));
    refuse(dir.path(), broker.socket(), "sp-a");
    refuse(dir.path(), broker.socket(), "sp-b");
    teardown(dir.path(), broker.socket(), 600);
    assert_eq!(
        standing(&broker).len(),
        1,
        "the window's last second still holds it"
    );
    teardown(dir.path(), broker.socket(), 601);
    assert_eq!(standing(&broker), vec![]);
}

#[test_id(thh59mi)]
#[test]
fn a_page_that_outlives_its_own_stamp_keeps_its_first_words_and_since() {
    let (broker, dir) = (Broker::up(), testkit::TempDir::new("dwarf-refused-long"));
    refuse_at(dir.path(), broker.socket(), 0, "sp-a");
    refuse_at(dir.path(), broker.socket(), 100, "sp-b");
    let first = standing(&broker);
    assert_eq!(first.len(), 1, "{first:?}");
    refuse_at(dir.path(), broker.socket(), 500, "sp-c");
    refuse_at(dir.path(), broker.socket(), 750, "sp-d");
    teardown(dir.path(), broker.socket(), 760);
    assert_eq!(standing(&broker), first);
}
