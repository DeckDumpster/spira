//! A `grafana-load.sh` run's containers do not outlive it, on the real backend and the real unit
//! manager. Ignored outside a `testenv --tests` run naming them; `SPIRA_CONTAINER_BACKEND` (podman when
//! unset) and `SPIRA_DOCKER_HOST` pick the backend.

use crate::container_fences::{spira, write, Backend, Rig, COMMIT};
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use testkit::git;

const KILL: &[&str] = &["kill", "--signal=SIGKILL", "--kill-whom=all"];
const IMAGE: &str = "docker.io/victoriametrics/victoria-metrics:v1.102.1";
const UP: Duration = Duration::from_secs(150);
const GONE: Duration = Duration::from_secs(30);
const DRILL: &str = "spira/metrics/alert-drills/spira-gate-unit-test-recompiled.toml";
const RULE_FILE: &str = "spira/metrics/grafana/provisioning/alerting/gate-recompile.yaml";

#[derive(Clone)]
struct Host {
    backend: Backend,
    argv: Vec<String>,
}

fn host() -> Host {
    assert!(
        std::env::var_os("SPIRA_VM_CONTAINER_TEST").is_some(),
        "needs a container backend: run it through `testenv --tests <name>`"
    );
    let (backend, argv) = match std::env::var("SPIRA_CONTAINER_BACKEND").as_deref() {
        Ok("docker") => {
            let endpoint = std::env::var("SPIRA_DOCKER_HOST").expect("SPIRA_DOCKER_HOST");
            (
                Backend::Docker,
                vec!["docker".into(), "-H".into(), endpoint],
            )
        }
        Ok("podman") | Ok("") | Err(_) => (Backend::Podman, vec!["podman".to_string()]),
        Ok(other) => panic!("SPIRA_CONTAINER_BACKEND={other} is neither podman nor docker"),
    };
    Host { backend, argv }
}

impl Host {
    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(&self.argv[0]);
        c.args(&self.argv[1..]).args(args).env_remove("DOCKER_HOST");
        c
    }

    fn listed(&self, pid: u32) -> Vec<String> {
        let mut found = Vec::new();
        for filter in [
            format!("name=^spira-grafana-load-{pid}$"),
            format!("name=^spira-alert-drill-{pid}-"),
        ] {
            let args = ["ps", "-a", "--filter", &filter, "--format", "{{.Names}}"];
            let o = self.command(&args).output().unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
            found.extend(
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .map(str::to_string),
            );
        }
        found
    }

    fn remove(&self, names: &[String]) {
        // A drill's Grafana goes before the store whose network namespace it holds.
        let mut names = names.to_vec();
        names.sort_by_key(|n| n.rsplit('-').next().is_some_and(|p| p.starts_with('v')));
        for name in names {
            let _ = self.command(&["rm", "-f", &name]).output();
        }
    }
}

/// The backend's own account of containers starting and going, from before the run began.
struct Events {
    child: Child,
    lines: Receiver<(String, String)>,
}

impl Drop for Events {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn events(host: &Host) -> Events {
    let since = (SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        - 1)
    .to_string();
    let format = match host.backend {
        Backend::Podman => "{{.Status}} {{.Name}}",
        Backend::Docker => "{{.Action}} {{.Actor.Attributes.name}}",
    };
    let args = [
        "events",
        "--since",
        &since,
        "--filter",
        "type=container",
        "--format",
        format,
    ];
    let mut child = host.command(&args).stdout(Stdio::piped()).spawn().unwrap();
    let out = child.stdout.take().unwrap();
    let (tx, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(out).lines() {
            let Ok(line) = line else { break };
            if let Some((what, name)) = line.split_once(' ') {
                let _ = tx.send((what.to_string(), name.to_string()));
            }
        }
    });
    Events { child, lines }
}

fn of_run(name: &str, pid: u32) -> bool {
    name == format!("spira-grafana-load-{pid}")
        || name.starts_with(&format!("spira-alert-drill-{pid}-"))
}

impl Events {
    fn until(&self, event: &str, names: &[String], said: &dyn Fn() -> String) {
        let mut waiting: BTreeSet<&str> = names.iter().map(String::as_str).collect();
        let until = Instant::now() + UP;
        while !waiting.is_empty() {
            let left = until.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok((what, name)) if what == event => {
                    waiting.remove(name.as_str());
                }
                Ok(_) => {}
                Err(why) => panic!("no {event} of {waiting:?} ({why:?}): {}", said()),
            }
        }
    }

    /// Waits, no longer than `within`, until every container of the run the backend has named is
    /// removed.
    fn until_removed(&self, pid: u32, up: &[String], within: Duration) {
        let mut there: BTreeSet<String> = up.iter().cloned().collect();
        let until = Instant::now() + within;
        while !there.is_empty() {
            let left = until.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok((what, name)) if of_run(&name, pid) => match what.as_str() {
                    "remove" | "destroy" => {
                        there.remove(&name);
                    }
                    "create" | "start" => {
                        there.insert(name);
                    }
                    _ => {}
                },
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => panic!("the event stream ended"),
            }
        }
    }
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &to.join(e.file_name()));
        } else {
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
}

fn commit_all(rig: &Rig, message: &str) {
    git(&rig.tree, &["add", "-A"]);
    let mut c = COMMIT.to_vec();
    c.extend(["commit", "-qm", message]);
    git(&rig.tree, &c);
}

/// A tree with the shipped Grafana files and a drill that stays under its rule's threshold, and
/// the base a branch of it is judged against: it loads and drills, or only drills.
fn rig(host: &Host, load: bool) -> (Rig, &'static str) {
    let endpoint = std::env::var("SPIRA_DOCKER_HOST").unwrap_or_default();
    let name = match host.backend {
        Backend::Docker => "docker",
        Backend::Podman => "podman",
    };
    let mut rig = Rig::real(
        host.backend,
        &[
            ("SPIRA_CONTAINER_BACKEND", name),
            (
                "SPIRA_DOCKER_HOST",
                if host.backend == Backend::Docker {
                    &endpoint
                } else {
                    ""
                },
            ),
        ],
    );
    for dir in [
        "spira/metrics/grafana",
        "spira/metrics/alert-routes",
        "spira/metrics/alert-drills",
    ] {
        copy_dir(&spira().join("..").join(dir), &rig.tree.join(dir));
    }
    // The scripted rig's placeholders, which a real Grafana refuses.
    for placeholder in ["provisioning/a.yaml", "dashboards/d.json"] {
        let path = rig.tree.join("spira/metrics/grafana").join(placeholder);
        if !spira().join("metrics/grafana").join(placeholder).exists() {
            std::fs::remove_file(path).unwrap();
        }
    }
    commit_all(&rig, "shipped");
    let drill = rig.tree.join(DRILL);
    let before = std::fs::read_to_string(&drill).unwrap();
    assert!(before.contains("value = 3,"), "{before}");
    write(&drill, &before.replace("value = 3,", "value = 0,"));
    commit_all(&rig, "a drill that stays under its threshold");
    let base = if load {
        rig.commit(RULE_FILE);
        "HEAD~2"
    } else {
        "HEAD~1"
    };
    let manager = Command::new("systemd-run")
        .args(["--user", "--scope", "--quiet", "--collect", "true"])
        .status()
        .expect("systemd-run");
    assert!(manager.success(), "no systemd user manager: {manager}");
    for key in ["HOME", "XDG_RUNTIME_DIR"] {
        let v = std::env::var(key).unwrap_or_else(|_| panic!("{key} is not set"));
        rig.set(key, &v);
    }
    (rig, base)
}

fn expected(pid: u32, load: bool) -> Vec<String> {
    let mut v = vec![
        format!("spira-alert-drill-{pid}-g0"),
        format!("spira-alert-drill-{pid}-v0"),
    ];
    if load {
        v.push(format!("spira-grafana-load-{pid}"));
    }
    v
}

fn fence_args(rig: &Rig, base: &str) -> Vec<String> {
    let tree = rig.tree.display().to_string();
    let gate = testkit::bin_exe("gate").display().to_string();
    ["--tree", &tree, "--gate-bin", &gate, "--base", base]
        .map(str::to_string)
        .to_vec()
}

/// A run's output, and the end of every process that holds it.
struct Said {
    text: std::sync::Arc<std::sync::Mutex<String>>,
    ended: Receiver<()>,
    /// The pid a `run-pid` line names.
    pid: Receiver<u32>,
}

fn said(child: &mut Child) -> Said {
    let text = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let (tx, ended) = std::sync::mpsc::channel::<()>();
    let (pid_tx, pid) = std::sync::mpsc::channel();
    let pipes: [Box<dyn Read + Send>; 2] = [
        Box::new(child.stdout.take().unwrap()),
        Box::new(child.stderr.take().unwrap()),
    ];
    for pipe in pipes {
        let (text, tx, pid_tx) = (text.clone(), tx.clone(), pid_tx.clone());
        std::thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                if let Some(Ok(pid)) = line.strip_prefix("run-pid ").map(str::parse) {
                    let _ = pid_tx.send(pid);
                }
                let mut t = text.lock().unwrap();
                t.push_str(&line);
                t.push('\n');
            }
            drop(tx);
        });
    }
    Said { text, ended, pid }
}

impl Said {
    fn text(&self) -> String {
        self.text.lock().unwrap().clone()
    }

    fn assert_every_process_ends(&self) {
        let ended = self.ended.recv_timeout(Duration::from_secs(90)); // clock-safe: caps the wait for the pipes to close
        assert_eq!(
            ended,
            Err(RecvTimeoutError::Disconnected),
            "a process of the run is still there: {}",
            self.text()
        );
    }
}

/// Ends what a failed test left: the run's process group, its unit and its containers.
struct Cleanup {
    host: Host,
    pid: u32,
    group: bool,
    unit: Option<String>,
    others: Vec<String>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(unit) = &self.unit {
            let _ = systemctl(&["kill", "--signal=SIGKILL", unit]).output();
        }
        if self.group {
            unsafe { libc::kill(-(self.pid as i32), libc::SIGKILL) };
        }
        let mut left = self.host.listed(self.pid);
        left.extend(self.others.iter().cloned());
        self.host.remove(&left);
    }
}

fn systemctl(args: &[&str]) -> Command {
    let mut c = Command::new("systemctl");
    c.arg("--user").args(args);
    c
}

fn assert_gone(host: &Host, events: &Events, pid: u32, up: &[String], said: &Said) {
    let killed = Instant::now();
    events.until_removed(pid, up, GONE);
    let left = host.listed(pid);
    assert!(
        left.is_empty(),
        "still listed {:?} after the run ended: {left:?}\n{}",
        killed.elapsed(),
        said.text()
    );
}

/// A start asked for through the killed run's client, as a drill it started would ask.
fn refuses_a_start(host: &Host, rig: &Rig, pid: u32) {
    let dir = std::fs::read_dir(rig.dir.join("tmp"))
        .unwrap()
        .map(|e| e.unwrap().path().join("guard"))
        .find(|p| p.is_dir())
        .expect("the killed run left its scratch");
    let words = host.argv.len().to_string();
    let name = format!("spira-alert-drill-{pid}-v9");
    let gate = testkit::bin_exe("gate");
    let o = Command::new(gate)
        .args(["run-guard", "client"])
        .arg(dir)
        .args(["30", &words])
        .args(&host.argv)
        .args(["run", "-d", "--name", &name, "--pull", "never"])
        .args(["--network", "none", "--entrypoint", "sleep", IMAGE, "600"])
        .output()
        .unwrap();
    assert_eq!(
        o.status.code(),
        Some(125),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
}

/// Starts the run directly, sees its containers up, SIGKILLs `grafana-load.sh` alone and requires
/// them gone, and nothing further brought up.
fn killed_alone(load: bool, another_run: bool) {
    let host = host();
    let (rig, base) = rig(&host, load);
    let events = events(&host);
    let other = format!("spira-alert-drill-{}-v0", std::process::id());
    let mut cleanup = Cleanup {
        host: host.clone(),
        pid: 0,
        group: false,
        unit: None,
        others: vec![],
    };
    if another_run {
        let args = [
            "run",
            "-d",
            "--name",
            &other,
            "--network",
            "none",
            "--pull",
            "never",
            "--rm",
            "--entrypoint",
            "sleep",
            IMAGE,
            "600",
        ];
        cleanup.others.push(other.clone());
        let o = host.command(&args).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }
    let args = fence_args(&rig, base);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut command = rig.command("grafana-load.sh", &args);
    command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = command.spawn().unwrap();
    let pid = child.id();
    (cleanup.pid, cleanup.group) = (pid, true);
    let said = said(&mut child);
    let up = expected(pid, load);
    events.until("start", &up, &|| said.text());
    let listed = host.listed(pid);
    for name in &up {
        assert!(listed.contains(name), "{name} is not listed: {listed:?}");
    }
    child.kill().unwrap();
    child.wait().unwrap();
    assert_gone(&host, &events, pid, &up, &said);
    said.assert_every_process_ends();
    refuses_a_start(&host, &rig, pid);
    assert_eq!(host.listed(pid), Vec::<String>::new(), "{}", said.text());
    cleanup.group = false;
    if another_run {
        let args = [
            "ps",
            "--filter",
            &format!("name=^{other}$"),
            "--format",
            "{{.Names}}",
        ];
        let o = host.command(&args).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), other);
    }
}

// covers: UC-safety-fences-36
#[test_id(tthi87c)]
#[test]
#[ignore = "needs nested containers"]
fn a_killed_load_and_drill_leaves_no_container_and_another_runs_stays() {
    killed_alone(true, true);
}

// covers: UC-safety-fences-36
#[test_id(tht8l5d)]
#[test]
#[ignore = "needs nested containers"]
fn a_killed_run_that_only_drills_leaves_no_container() {
    killed_alone(false, false);
}

#[derive(Clone, Copy)]
enum At {
    AllUp,
    /// The load's `run` has been asked for and may not have returned.
    LoadStarting,
}

/// Starts the run inside a transient user service, as a session runs, with a gate step's lack of
/// a user bus address, ends the unit with `end` once it is `at` and requires its containers gone.
fn unit_ended(tag: &str, end: &[&str], at: At) {
    let host = host();
    let (rig, base) = rig(&host, true);
    let events = events(&host);
    let unit = format!("spira-test-outlive-{tag}-{}.service", std::process::id());
    let args = fence_args(&rig, base);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let inner = rig.command("grafana-load.sh", &args);
    let mut run = Command::new("systemd-run");
    run.args(["--user", "--wait", "--pipe", "--collect", "--quiet"])
        .arg(format!("--unit={unit}"));
    for (key, value) in inner.get_envs() {
        let value = value.expect("the rig removes no variable");
        let mut pair = std::ffi::OsString::from("--setenv=");
        pair.push(key);
        pair.push("=");
        pair.push(value);
        run.arg(pair);
    }
    // A file, since systemd expands `$` in a unit's arguments.
    let wrapper = rig.dir.join("says-its-pid");
    testkit::write_exe(
        &wrapper,
        "#!/bin/bash\nunset XDG_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS\necho \"run-pid $$\"\nexec \"$@\"\n",
    );
    run.arg("--")
        .arg(&wrapper)
        .arg(inner.get_program())
        .args(inner.get_args())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut cleanup = Cleanup {
        host: host.clone(),
        pid: 0,
        group: false,
        unit: Some(unit.clone()),
        others: vec![],
    };
    let mut client = run.spawn().expect("systemd-run");
    let said = said(&mut client);
    let pid = said
        .pid
        .recv_timeout(Duration::from_secs(30)) // clock-safe: caps the wait for the unit's first line
        .unwrap_or_else(|e| panic!("the unit never said its pid ({e}): {}", said.text()));
    cleanup.pid = pid;
    let up = match at {
        At::AllUp => {
            let up = expected(pid, true);
            events.until("start", &up, &|| said.text());
            let listed = host.listed(pid);
            for name in &up {
                assert!(listed.contains(name), "{name} is not listed: {listed:?}");
            }
            up
        }
        At::LoadStarting => {
            let load = vec![format!("spira-grafana-load-{pid}")];
            events.until("create", &load, &|| said.text());
            load
        }
    };
    let mut args = end.to_vec();
    args.push(&unit);
    let o = systemctl(&args).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    client.wait().unwrap();
    cleanup.unit = None;
    assert_gone(&host, &events, pid, &up, &said);
}

// covers: UC-safety-fences-36
#[test_id(tx295tk)]
#[test]
#[ignore = "needs nested containers"]
fn a_killed_session_unit_leaves_no_container() {
    unit_ended("kill", KILL, At::AllUp);
}

// covers: UC-safety-fences-36
#[test_id(thvy407)]
#[test]
#[ignore = "needs nested containers"]
fn a_stopped_session_unit_leaves_no_container() {
    unit_ended("stop", &["stop"], At::AllUp);
}

// covers: UC-safety-fences-36
#[test_id(tdz99om)]
#[test]
#[ignore = "needs nested containers"]
fn a_session_unit_killed_while_a_container_is_starting_leaves_none() {
    unit_ended("starting", KILL, At::LoadStarting);
}

// covers: UC-safety-fences-36
#[test_id(towmhoq)]
#[test]
#[ignore = "needs nested containers"]
fn a_session_unit_stopped_while_a_container_is_starting_leaves_none() {
    unit_ended("stop-starting", &["stop"], At::LoadStarting);
}
