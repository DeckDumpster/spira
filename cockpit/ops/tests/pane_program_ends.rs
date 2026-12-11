//! Closing or respawning a cockpit pane ends the pane's program and what it started, even a
//! program that ignores SIGHUP, against a real tmux server.

#[macro_use]
extern crate spira_test_id;
use cockpit_ops::layout::{Conf, Layout};
use cockpit_ops::tmux::Tmux;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

const ROUNDS: usize = 5;

struct Cockpit {
    dir: testkit::TempDir,
    tmux: Tmux,
    session: String,
}

impl Cockpit {
    fn new(tag: &str) -> Cockpit {
        let dir = testkit::TempDir::new(tag);
        let wrapper = dir.join("tmux-wrapper");
        testkit::write_exe(
            &wrapper,
            &format!(
                "#!/bin/sh\nexec tmux -S {} -f /dev/null \"$@\"\n",
                dir.join("tmux.sock").display()
            ),
        );
        let tmux = Tmux::with_bin(wrapper.to_str().unwrap());
        fs::write(dir.join("health.sh"), "sleep 600\n").unwrap();
        assert!(tmux.ok(&[
            "new-session",
            "-d",
            "-s",
            "cockpit",
            "-x",
            "200",
            "-y",
            "50",
            "sleep 600"
        ]));
        let session = tmux
            .run(&["display-message", "-p", "#{pane_id}"])
            .expect("session pane");
        let health = tmux
            .run(&[
                "split-window",
                "-P",
                "-F",
                "#{pane_id}",
                "-d",
                "-h",
                "-f",
                "-l",
                "33%",
                &format!("sh {}", dir.join("health.sh").display()),
            ])
            .expect("split");
        assert!(tmux.ok(&["set-option", "-p", "-t", &health, "@cockpit", "health"]));
        assert!(tmux.ok(&["set-option", "-w", "@cockpit_up", "1"]));
        Cockpit { dir, tmux, session }
    }

    fn layout(&self) -> Layout {
        Layout {
            tmux: Tmux::with_bin(&self.tmux.bin),
            conf: Conf {
                spira_release: String::new(),
                cock: self.dir.path().to_path_buf(),
                run: self.dir.path().to_path_buf(),
                cwd: self.dir.path().display().to_string(),
                right_pct: 33,
                idle_secs: 0,
                mouse_on: true,
                clipboard_on: true,
                spira_repo: String::new(),
                spira_conf: None,
                runtime_dir: None,
            },
            pane_facts: None,
        }
    }

    fn pane_ids(&self) -> Vec<String> {
        self.tmux
            .run(&["list-panes", "-a", "-F", "#{pane_id}"])
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }
}

impl Drop for Cockpit {
    fn drop(&mut self) {
        let _ = self.tmux.ok(&["kill-server"]);
    }
}

/// A program that records its own pid and its child's, then ignores SIGHUP.
fn stubborn(pids: &Path, hup: &str) -> String {
    format!(
        "sh -c 'trap \"{hup}\" HUP; echo $$ >> {p}; sleep 600 & echo $! >> {p}; wait'",
        p = pids.display()
    )
}

/// Polls `ready` until it answers or the cap passes; the cap only ends the wait.
fn waits_for<T>(mut ready: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + Duration::from_secs(5); // clock-safe: caps the wait for a signal from the pane
    loop {
        if let Some(v) = ready() {
            return Some(v);
        }
        if Instant::now() > deadline {
            // clock-safe: the same cap
            return None;
        }
        std::thread::sleep(Duration::from_millis(2)); // clock-safe: polls the file the pane writes
    }
}

fn recorded(pids: &Path) -> Vec<i32> {
    waits_for(|| {
        let got: Vec<i32> = fs::read_to_string(pids)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.parse().ok())
            .collect();
        (got.len() == 2).then_some(got)
    })
    .expect("program never recorded its pids")
}

fn alive(pid: i32) -> bool {
    fs::read_to_string(format!("{}/{pid}/stat", system_paths::PROC))
        .ok()
        .and_then(|s| s.rfind(')').map(|c| s[c + 2..].starts_with('Z')))
        .is_some_and(|zombie| !zombie)
}

fn assert_ended(pids: &[i32], what: &str) {
    for &p in pids {
        assert!(!alive(p), "{what}: pid {p} survived");
    }
}

#[test_id(tnw8ib8)]
#[test]
fn a_retired_mail_pane_ignoring_sighup_ends_with_its_children_when_ensure_closes_it() {
    let c = Cockpit::new("pane-ends-mail");
    let layout = c.layout();
    let me = std::env::current_exe().unwrap();
    for i in 0..ROUNDS {
        let pids = c.dir.join(format!("mail-{i}.pids"));
        let mail = c
            .tmux
            .run(&[
                "split-window",
                "-P",
                "-F",
                "#{pane_id}",
                "-d",
                "-v",
                "-l",
                "28%",
                "-t",
                &c.session,
                &stubborn(&pids, ""),
            ])
            .expect("split");
        assert!(c
            .tmux
            .ok(&["set-option", "-p", "-t", &mail, "@cockpit", "mail"]));
        let started = recorded(&pids);
        layout.ensure(&me, &me).expect("ensure");
        assert!(!c.pane_ids().contains(&mail));
        assert_ended(&started, "retired mail pane");
    }
}

#[test_id(tamzh6w)]
#[test]
fn a_tagged_pane_ignoring_sighup_ends_when_layout_down_closes_it() {
    let c = Cockpit::new("pane-ends-down");
    let layout = c.layout();
    for i in 0..ROUNDS {
        let pids = c.dir.join(format!("down-{i}.pids"));
        let script = c.dir.join(format!("down-{i}/health.sh"));
        fs::create_dir_all(script.parent().unwrap()).unwrap();
        fs::write(
            &script,
            format!(
                "trap '' HUP; echo $$ >> {p}; sleep 600 & echo $! >> {p}; wait\n",
                p = pids.display()
            ),
        )
        .unwrap();
        let pane = c
            .tmux
            .run(&[
                "split-window",
                "-P",
                "-F",
                "#{pane_id}",
                "-d",
                "-v",
                "-l",
                "28%",
                "-t",
                &c.session,
                &format!("sh {}", script.display()),
            ])
            .expect("split");
        assert!(c
            .tmux
            .ok(&["set-option", "-p", "-t", &pane, "@cockpit", "health"]));
        let started = recorded(&pids);
        layout.down("cockpit:0").expect("down");
        assert!(!c.pane_ids().contains(&pane));
        assert_ended(&started, "tagged pane");
    }
}

#[test_id(tzqp08a)]
#[test]
fn a_respawned_pane_ending_its_previous_program_runs_the_new_command_under_the_same_tag() {
    let c = Cockpit::new("pane-ends-respawn");
    let pane = c
        .tmux
        .run(&[
            "split-window",
            "-P",
            "-F",
            "#{pane_id}",
            "-d",
            "-v",
            "-t",
            &c.session,
            "sleep 600",
        ])
        .expect("split");
    assert!(c
        .tmux
        .ok(&["set-option", "-p", "-t", &pane, "@cockpit", "ops"]));
    for i in 0..ROUNDS {
        let pids = c.dir.join(format!("respawn-{i}.pids"));
        assert!(c.tmux.respawn_pane(&pane, &stubborn(&pids, "")));
        let started = recorded(&pids);
        let marker = c.dir.join(format!("new-{i}"));
        assert!(c
            .tmux
            .respawn_pane(&pane, &format!("touch {}; sleep 600", marker.display())));
        assert_ended(&started, "respawned pane");
        assert!(
            waits_for(|| marker.exists().then_some(())).is_some(),
            "new command never ran"
        );
        assert_eq!(
            c.tmux
                .run(&["display-message", "-p", "-t", &pane, "#{@cockpit}"])
                .as_deref(),
            Some("ops")
        );
    }
}

#[test_id(tneobkl)]
#[test]
fn a_pane_program_that_exits_on_sighup_still_ends_when_its_pane_is_closed() {
    let c = Cockpit::new("pane-ends-hup");
    let pids = c.dir.join("hup.pids");
    let pane = c
        .tmux
        .run(&[
            "split-window",
            "-P",
            "-F",
            "#{pane_id}",
            "-d",
            "-v",
            "-t",
            &c.session,
            &stubborn(&pids, "exit 0"),
        ])
        .expect("split");
    let started = recorded(&pids);
    assert!(c.tmux.kill_pane(&pane));
    assert_ended(&started, "pane closed");
    assert!(!c.pane_ids().contains(&pane));
}

#[test_id(t221y6l)]
#[test]
fn layout_respawn_pane_ends_a_sighup_ignoring_program_and_runs_the_new_command() {
    let c = Cockpit::new("pane-ends-bin");
    for i in 0..ROUNDS {
        let pids = c.dir.join(format!("bin-{i}.pids"));
        let pane = c
            .tmux
            .run(&[
                "split-window",
                "-P",
                "-F",
                "#{pane_id}",
                "-d",
                "-v",
                "-t",
                &c.session,
                &stubborn(&pids, ""),
            ])
            .expect("split");
        let started = recorded(&pids);
        let marker = c.dir.join(format!("bin-new-{i}"));
        let status = std::process::Command::new(env!("CARGO_BIN_EXE_layout"))
            .env("TMUX_BIN", &c.tmux.bin)
            .env_remove("TMUX")
            .args([
                "respawn-pane",
                &pane,
                &format!("touch {}; sleep 600", marker.display()),
            ])
            .status()
            .expect("layout runs");
        assert!(status.success());
        assert_ended(&started, "layout respawn-pane");
        assert!(waits_for(|| marker.exists().then_some(())).is_some());
    }
}
