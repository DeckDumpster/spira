//! `ensure-cockpit`'s real side of each port, against the real thing it stands on: a throwaway
//! tmux server, the kernel's own events, and a process started as a unit.

#[macro_use]
extern crate spira_test_id;
use cockpit_ops::ensure::ports::*;
use cockpit_ops::ensure::real::{RealEvents, RealPanes, RealSysd};
use std::process::{Command, Stdio};
use std::time::Duration;

const SECS: Duration = Duration::from_secs(10);

fn tmux(sock: &str, args: &[&str]) -> bool {
    Command::new("tmux")
        .args(["-L", sock, "-f", system_paths::DEV_NULL])
        .args(args)
        .env_remove("TMUX")
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn panes(sock: &str) -> RealPanes {
    RealPanes {
        socket: sock.into(),
        session: "sess".into(),
        dash: "dash".into(),
    }
}

// covers: UC-operator-launchers-09
#[test_id(tn0inxs)]
#[test]
fn the_concierge_pane_is_read_as_live_dead_or_absent_from_a_real_tmux_server() {
    let dir = testkit::TempDir::new("ensure-real-panes");
    let _env = testkit::env(&[("TMUX_TMPDIR", Some(dir.display().to_string().as_str()))]);
    let sock = "ensure-real-live";
    let p = panes(sock);
    assert_eq!(p.concierge(), Ok(ConciergePane::NoSession));

    assert!(tmux(sock, &["new-session", "-d", "-s", "sess", "cat"]));
    assert_eq!(p.concierge(), Ok(ConciergePane::Live));
    assert!(tmux(sock, &["kill-server"]));

    let release = dir.join("release");
    assert_eq!(
        Command::new("mkfifo")
            .arg(&release)
            .status()
            .unwrap()
            .code(),
        Some(0)
    );
    let command = format!("echo launched-and-died; cat {}; exit 3", release.display());
    assert!(tmux(sock, &["new-session", "-d", "-s", "sess", &command]));
    assert!(tmux(sock, &["set-option", "-g", "remain-on-exit", "on"]));
    assert!(tmux(
        sock,
        &["set-hook", "-g", "pane-died", "wait-for -S pane-died"]
    ));
    let mut died = Command::new("tmux")
        .args(["-L", sock, "wait-for", "pane-died"])
        .env_remove("TMUX")
        .spawn()
        .unwrap();
    std::fs::write(&release, "go\n").unwrap();
    assert!(RealEvents.pid_gone(died.id(), SECS), "the pane never died");
    died.wait().unwrap();
    match p.concierge() {
        Ok(ConciergePane::Dead { printed }) => {
            assert!(
                printed.iter().any(|l| l.contains("launched-and-died")),
                "{printed:?}"
            )
        }
        other => panic!("{other:?}"),
    }
    let _ = tmux(sock, &["kill-server"]);
}

// covers: UC-operator-launchers-09
#[test_id(t99u5l9)]
#[test]
fn a_process_is_waited_for_by_its_pidfd_and_a_change_by_inotify() {
    let _env = testkit::env_read();
    let mut child = Command::new("cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    assert!(
        !RealEvents.pid_gone(child.id(), Duration::from_millis(50)),
        "a process that is running is not gone"
    );
    drop(child.stdin.take());
    assert!(RealEvents.pid_gone(child.id(), SECS));
    child.wait().unwrap();

    let dir = testkit::TempDir::new("ensure-real-events");
    let marker = dir.join("marker");
    assert!(!RealEvents.wait_until(
        &[dir.path().to_path_buf()],
        Duration::from_millis(50),
        &|| marker.exists()
    ));
    let writer = {
        let marker = marker.clone();
        std::thread::spawn(move || std::fs::write(marker, "x").unwrap())
    };
    assert!(RealEvents.wait_until(&[dir.path().to_path_buf()], SECS, &|| marker.exists()));
    writer.join().unwrap();
}

// covers: UC-operator-launchers-10
#[test_id(t8lpeud)]
#[test]
fn the_rotation_unit_is_started_under_the_name_status_and_up_read_with_its_argv_and_log() {
    let dir = testkit::TempDir::new("ensure-real-unit");
    let _env = testkit::env(&[(runtime::units::UNITS_KEY, Some("process"))]);
    let log = dir.join("detached/rotate.log");
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    let unit = cockpit_ops::ensure::up::rotation_unit();
    let sysd = RealSysd::new();
    sysd.start_detached(
        &unit,
        &Detached {
            argv: vec!["sh".into(), "-c".into(), "echo \"$MARK from $PWD\"".into()],
            env: vec![("MARK".into(), "in-unit".into())],
            cwd: dir.path().to_path_buf(),
            log: log.clone(),
        },
    )
    .unwrap();
    let wrote = RealEvents.wait_until(&[log.parent().unwrap().to_path_buf()], SECS, &|| {
        std::fs::read_to_string(&log).is_ok_and(|t| t.contains("in-unit from"))
    });
    assert!(wrote, "the unit's output never reached its log");
    assert!(sysd
        .start_detached(
            "not-one-of-ours.service",
            &Detached {
                argv: vec![],
                env: vec![],
                cwd: dir.path().to_path_buf(),
                log,
            }
        )
        .is_err());
}
