// The deployment adapter exchange against a real adapter process: a good answer, a non-zero
// exit and an overrun deadline. A real process because what is under test is the spawn, the
// stdin/stdout framing and the deadline kill, which a stub cannot reach.

#[macro_use]
extern crate spira_test_id;

use release::deploy::{self, RealAdapter, Request, Rules};
use std::collections::BTreeSet;
use std::path::Path;
use testkit::TempDir;

const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

struct Host {
    dir: TempDir,
    units: std::path::PathBuf,
}

impl Host {
    fn new() -> Host {
        let dir = TempDir::new("adapter-exchange");
        let units = dir.join("units");
        std::fs::create_dir_all(&units).unwrap();
        Host { dir, units }
    }

    fn adapter(&self, body: &str) -> std::path::PathBuf {
        let p = self.dir.join("adapter");
        testkit::write_exe(&p, &format!("#!/bin/sh\n{body}\n"));
        p
    }

    fn render(&self, program: &Path, secs: &str) -> Result<deploy::Plan, String> {
        let releases = self.dir.join("rel");
        let config = self.dir.join("config.toml");
        let rules = Rules {
            unit_dir: &self.units,
            releases: &releases,
            run: None,
            config_files: vec![],
            managed: BTreeSet::new(),
        };
        let request = Request {
            sha: SHA,
            release: &releases.join(SHA),
            instance: "prod",
            unit_dir: &self.units,
            config: &config.display().to_string(),
        };
        let adapter = RealAdapter {
            deadline_secs: secs.into(),
        };
        deploy::render(&adapter, program, &request, &rules)
    }
}

#[test_id(tl5r9ya)]
#[test]
fn a_real_adapter_is_asked_render_with_the_request_on_stdin_and_its_plan_is_read() {
    let h = Host::new();
    let unit = h.units.join("web.service");
    let program = h.adapter(&format!(
        "[ \"$1\" = render ] || exit 3\ncat > \"{dir}/asked.json\"\nprintf '%s' '{{\"files\":[{{\"path\":\"{unit}\",\"kind\":\"unit\",\"content\":\"[Service]\\nExecStart=/bin/true\\n\",\"mode\":\"0644\",\"enabled\":true}}]}}'",
        dir = h.dir.display(),
        unit = unit.display()
    ));

    let plan = h.render(&program, "10").unwrap();

    assert_eq!(plan.entries.len(), 1);
    assert_eq!(plan.entries[0].path, unit);
    assert!(plan.entries[0].enabled);
    let asked: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(h.dir.join("asked.json")).unwrap()).unwrap();
    assert_eq!(asked["sha"], SHA);
    assert_eq!(asked["instance"], "prod");
    assert_eq!(asked["unit_dir"], h.units.display().to_string());
    assert_eq!(
        asked["config"],
        h.dir.join("config.toml").display().to_string()
    );
}

#[test_id(tz4w8nk)]
#[test]
fn a_real_adapter_that_exits_non_zero_is_refused_without_its_standard_output() {
    let h = Host::new();
    let program = h.adapter("echo 'TOKEN=hunter2'\necho 'cannot reach the inventory' >&2\nexit 7");

    let e = h.render(&program, "10").unwrap_err();

    assert!(
        e.contains("render failed") && e.contains("cannot reach the inventory"),
        "{e}"
    );
    assert!(e.contains("nothing changed"), "{e}");
    assert!(!e.contains("hunter2"), "{e}");
}

#[test_id(tp3c6vd)]
#[test]
fn a_real_adapter_that_overruns_its_deadline_is_killed_and_refused() {
    let h = Host::new();
    let program = h.adapter("exec sleep 60");

    // clock-safe: the deadline is the behaviour under test; the adapter never answers.
    let e = h.render(&program, "0.3").unwrap_err();

    assert!(e.contains("overran its deadline"), "{e}");
}

fn ready(h: &Host, program: &Path, secs: f64) -> Result<(), String> {
    let units = vec!["web.service".to_string()];
    let releases = h.dir.join("rel");
    let request = deploy::ReadyRequest {
        sha: SHA,
        release: &releases.join(SHA),
        instance: "prod",
        units: &units,
    };
    let adapter = RealAdapter::default();
    match deploy::ready(
        &adapter,
        program,
        &request,
        std::time::Duration::from_secs_f64(secs),
    ) {
        release::machine::Ready::Yes => Ok(()),
        release::machine::Ready::No(why) => Err(why),
    }
}

#[test_id(tsrgmjt)]
#[test]
fn a_real_probe_is_asked_ready_with_the_request_on_stdin_and_exit_zero_is_ready() {
    let h = Host::new();
    let program = h.adapter(&format!(
        "[ \"$1\" = ready ] || exit 3\ncat > \"{}/asked.json\"",
        h.dir.display()
    ));

    ready(&h, &program, 10.0).unwrap();

    let asked: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(h.dir.join("asked.json")).unwrap()).unwrap();
    assert_eq!(asked["sha"], SHA);
    assert_eq!(asked["instance"], "prod");
    assert_eq!(asked["units"], serde_json::json!(["web.service"]));
    assert_eq!(
        asked["release"],
        h.dir.join("rel").join(SHA).display().to_string()
    );
}

#[test_id(t8kz8y1)]
#[test]
fn a_real_probe_that_exits_non_zero_is_not_ready_and_the_reason_is_its_last_stderr_line() {
    let h = Host::new();
    let program = h.adapter(
        "echo 'TOKEN=hunter2'\necho 'warming up' >&2\necho 'db refused the login' >&2\nexit 9",
    );

    let why = ready(&h, &program, 10.0).unwrap_err();

    assert_eq!(why, "db refused the login");
}

#[test_id(tuxnbqj)]
#[test]
fn a_probe_that_cannot_be_run_is_not_ready_and_says_so() {
    let h = Host::new();

    let why = ready(&h, &h.dir.join("missing"), 10.0).unwrap_err();

    assert!(why.contains("missing"), "{why}");
}

#[test_id(thlc5y7)]
#[test]
fn a_probe_that_overruns_is_stopped_with_what_it_started_and_is_not_ready() {
    let h = Host::new();
    let pidfile = h.dir.join("child.pid");
    let program = h.adapter(&format!(
        "sleep 300 >/dev/null 2>&1 &\necho $! > \"{}\"\nwait",
        pidfile.display()
    ));

    // clock-safe: the deadline is the behaviour under test; the probe never answers.
    let why = ready(&h, &program, 0.5).unwrap_err();

    assert!(why.contains("overran its deadline"), "{why}");
    let child: libc::pid_t = std::fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(exited(child), "the probe's child {child} is still running");
}

/// Whether `pid` has exited: a pidfd turns readable at its exit, and a process already reaped
/// cannot be opened.
fn exited(pid: libc::pid_t) -> bool {
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if fd < 0 {
        return true;
    }
    let mut p = libc::pollfd {
        fd: fd as i32,
        events: libc::POLLIN,
        revents: 0,
    };
    // clock-safe: the pidfd is the signal; the cap only bounds a child that was never killed.
    let readable = unsafe { libc::poll(&mut p, 1, 10_000) } == 1;
    unsafe { libc::close(fd as i32) };
    readable
}
