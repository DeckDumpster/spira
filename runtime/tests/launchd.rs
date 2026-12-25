//! The unit port over this user's real launchd, each test with a store of its own.
#![cfg(target_os = "macos")]

use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use launchd_units::{Installed, Store};
use runtime::launchd::LaunchdUnits;
use runtime::units::*;

/// `unit-supervise` is another package's program, so cargo is asked where it built it.
fn supervisor() -> PathBuf {
    static AT: OnceLock<PathBuf> = OnceLock::new();
    AT.get_or_init(|| {
        let built = Command::new(env!("CARGO"))
            .args([
                "build",
                "-q",
                "-p",
                "launchd-units",
                "--bin",
                "unit-supervise",
            ])
            .status()
            .unwrap();
        assert!(built.success());
        let deps = std::env::current_exe().unwrap();
        deps.ancestors().nth(2).unwrap().join("unit-supervise")
    })
    .clone()
}

struct Fixture {
    root: PathBuf,
    tag: String,
}

impl Fixture {
    fn new(tag: &str) -> Fixture {
        let tag = format!("test{tag}{}", std::process::id());
        let root = std::env::temp_dir().join(format!("runtime-launchd-{tag}"));
        Fixture { root, tag }
    }

    fn installed(&self) -> Installed {
        let store = Store::at(self.root.clone());
        Installed::at(store, self.root.join("files"), Some(supervisor())).unwrap()
    }

    fn units(&self) -> LaunchdUnits {
        LaunchdUnits::over(self.installed()).unwrap()
    }

    fn sh(&self, key: &str, script: &str) -> UnitSpec {
        UnitSpec {
            task: self.tag.clone(),
            key: key.into(),
            argv: ["/bin/sh", "-c", script].map(String::from).to_vec(),
            ..UnitSpec::default()
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let store = Store::at(self.root.clone());
        for r in store.all().unwrap_or_default() {
            let _ = store.stop(&r.name);
            let until = Instant::now() + Duration::from_secs(10);
            while matches!(store.live(&r.name), Ok(Some(_))) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Waits as the runtime does, on the wake alone: no look is taken without news.
async fn next_ends(u: &LaunchdUnits) -> Vec<(UnitRan, RanOutput)> {
    let Some(Wake::Bus(wake)) = u.wake().unwrap() else {
        panic!("no descriptor to wait on");
    };
    let interest = tokio::io::Interest::READABLE;
    let fd = tokio::io::unix::AsyncFd::try_with_interest(wake.fd, interest).unwrap();
    let wait = async {
        loop {
            let ends = u.ended().unwrap();
            if !ends.is_empty() {
                return ends;
            }
            tokio::select! {
                ready = fd.readable() => ready.unwrap().clear_ready(),
                _ = wake.pending.notified() => {}
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(20), wait)
        .await
        .unwrap()
}

#[tokio::test]
async fn an_end_wakes_every_reader_and_is_told_to_each_once() {
    let f = Fixture::new("ends");
    let (starter, other) = (f.units(), f.units());
    let scope = ScopeSpec::new(f.sh("a", "echo out; echo err >&2; exit 3"));
    let h = starter.run_scope(&scope).unwrap().unit;
    for u in [&starter, &other] {
        let ends = next_ends(u).await;
        let [(ran, out)] = &ends[..] else {
            panic!("{ends:?}");
        };
        assert_eq!((&ran.handle, ran.exit), (&h, Exit::Code(3)));
        assert_eq!(out.stdout_tail.as_deref(), Some("out\n"));
        assert_eq!(out.stderr_tail.as_deref(), Some("err\n"));
        assert!(u.ended().unwrap().is_empty());
    }
    // A run that began after the reader did wakes it too.
    let again = starter.start(&f.sh("a", "sleep 0.2")).unwrap();
    let ends = next_ends(&other).await;
    assert_eq!((&ends[0].0.handle, ends[0].0.exit), (&again, Exit::Code(0)));
    assert!(ends[0].1.is_empty());
}

#[tokio::test]
async fn a_new_reader_is_told_only_the_ends_it_takes_up() {
    let f = Fixture::new("follow");
    let first = f.units();
    let a = first.start(&f.sh("a", "exit 4")).unwrap();
    first.start(&f.sh("b", "exit 5")).unwrap();
    let mut seen = 0;
    while seen < 2 {
        seen += next_ends(&first).await.len();
    }
    let second = f.units();
    assert!(second.ended().unwrap().is_empty());
    second.follow(std::slice::from_ref(&a.name)).unwrap();
    let ends = next_ends(&second).await;
    assert_eq!(ends.len(), 1);
    assert_eq!((&ends[0].0.handle, ends[0].0.exit), (&a, Exit::Code(4)));
}

#[tokio::test]
async fn a_unit_is_listed_read_restarted_and_stopped_by_name() {
    let f = Fixture::new("read");
    let (starter, other) = (f.units(), f.units());
    let mut spec = f.sh("a", "sleep 60");
    spec.env = vec![("K".into(), "v".into())];
    let h = starter.start(&spec).unwrap();
    let d = other.detail(&h).unwrap();
    assert_eq!(
        (d.state, d.active_state.as_deref()),
        (UnitState::Active, Some("active"))
    );
    assert_eq!(d.environment, ["K=v"]);
    let pids: Vec<u32> = other.processes(&h).unwrap().iter().map(|p| p.pid).collect();
    assert!(pids.contains(&d.main_pid.unwrap()));
    assert_eq!(
        other.list(&format!("spira-run-{}-*", f.tag)).unwrap(),
        [d.clone()]
    );
    assert!(other.list("nothing-*").unwrap().is_empty());
    assert!(starter.start(&spec).unwrap_err().is_refused());
    other.restart(&h).unwrap();
    let again = starter.detail(&h).unwrap();
    assert_ne!(again.invocation_id, d.invocation_id);
    assert_eq!(again.environment, ["K=v"]);
    assert_eq!(next_ends(&starter).await[0].0.exit, Exit::Signal(15));
    other.stop(&h).unwrap();
    assert_eq!(next_ends(&starter).await[0].0.exit, Exit::Signal(15));
    assert_eq!(starter.detail(&h).unwrap(), UnitDetail::absent(&h.name));
    other.stop(&h).unwrap();
}

#[tokio::test]
async fn a_lighter_weight_runs_nicer_and_what_no_mac_can_hold_refuses() {
    let f = Fixture::new("props");
    let u = f.units();
    let mut scope = ScopeSpec::new(f.sh("a", "ps -o nice= -p $$ | tr -d ' '"));
    scope.cpu_weight = Some(20);
    u.run_scope(&scope).unwrap();
    assert_eq!(next_ends(&u).await[0].1.stdout_tail.as_deref(), Some("7\n"));
    scope.cpu_quota_pct = Some(200);
    scope.memory_max_bytes = Some(1 << 30);
    let e = u.run_scope(&scope).unwrap_err();
    assert!(
        e.is_refused() && e.0.contains("CPUQuota, MemoryMax"),
        "{e:?}"
    );
    assert!(u.list("*").unwrap().is_empty());
}

#[test]
fn changes_are_heard_and_quiet_is_none() {
    let f = Fixture::new("changes");
    let u = f.units();
    u.follow_changes().unwrap();
    assert!(!u.drain_changes().unwrap());
    f.units().start(&f.sh("a", "sleep 60")).unwrap();
    assert!(u.drain_changes().unwrap());
}

#[test]
fn installed_units_go_through_the_same_port_and_their_changes_are_heard() {
    let f = Fixture::new("inst");
    let files = f.root.join("files");
    std::fs::create_dir_all(&files).unwrap();
    let name = |u: &str| UnitHandle::named(&format!("spira-{}-{u}", f.tag));
    let put = |h: &UnitHandle, text: &str| std::fs::write(files.join(&h.name), text).unwrap();
    let (service, timer) = (name("a.service"), name("a.timer"));
    put(
        &service,
        "[Service]\nExecStart=/bin/sleep 60\nTimeoutStopSec=7\nRestart=always\nRestartSec=0\n[Install]\nWantedBy=default.target\n",
    );
    put(&timer, "[Timer]\nOnCalendar=*-*-* 03:00:00\n");
    let u = f.units();
    let mut watch = UnitWatch::over(f.installed()).unwrap();

    let idle = u.detail(&service).unwrap();
    assert_eq!(idle.state, UnitState::Inactive);
    assert_eq!(idle.unit_file_state.as_deref(), Some("disabled"));
    assert_eq!(
        u.detail(&name("b.service")).unwrap().state,
        UnitState::Absent
    );
    u.enable(&service).unwrap();
    assert_eq!(
        u.detail(&service).unwrap().unit_file_state.as_deref(),
        Some("enabled")
    );
    u.start_installed(&service).unwrap();
    u.start_installed(&timer).unwrap();

    let mut hear = |want: &dyn Fn(&UnitChange) -> bool| loop {
        let c = watch
            .next(Duration::from_secs(15))
            .unwrap()
            .expect("no news");
        if want(&c) {
            return c;
        }
    };
    let up = |c: &UnitChange| c.unit == service.name && c.active.as_deref() == Some("active");
    let first = hear(&up);
    let pid = u.detail(&service).unwrap().main_pid.unwrap();
    // SAFETY: a process this test's unit started.
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    let second = hear(&|c| up(c) && c.invocation != first.invocation);
    let now = u.detail(&service).unwrap();
    assert_eq!(
        (now.n_restarts, now.invocation_id),
        (Some(1), second.invocation)
    );

    let glob = format!("spira-{}-*", f.tag);
    let timers = u.timers(&glob).unwrap();
    assert_eq!(timers[0].unit.as_ref(), Some(&service.name));
    assert!(timers[0].next_elapse_ms.is_some());
    assert_eq!(u.list(&glob).unwrap().len(), 2);

    u.stop(&service).unwrap();
    hear(&|c| c.unit == service.name && c.active.as_deref() == Some("inactive"));
    u.disable(&service).unwrap();
    assert_eq!(
        u.detail(&service).unwrap().unit_file_state.as_deref(),
        Some("disabled")
    );
    let shown = watch.state(&service.name).unwrap().unwrap();
    assert_eq!(
        (shown.active.as_str(), shown.kind.as_str()),
        ("inactive", "simple")
    );
    assert_eq!(
        watch.stop_bound(&service.name).unwrap(),
        Some(Duration::from_secs(7))
    );
    assert_eq!(watch.next(Duration::ZERO).unwrap(), None);
}
