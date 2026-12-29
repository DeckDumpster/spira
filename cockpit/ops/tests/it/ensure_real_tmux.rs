//! `layout ensure` against a real tmux server: the snapshot format must expand the way the
//! parser expects, or a healthy layout would be rewritten every minute.

use cockpit_ops::layout::{Conf, Layout, PaneFacts, Role};
use cockpit_ops::tmux::Tmux;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant, UNIX_EPOCH};

/// Backdates the stamp, makes `change`, and waits for the hook, which tmux runs in the background.
fn touches_the_stamp(stamp: &Path, change: impl FnOnce()) -> bool {
    fs::File::create(stamp)
        .and_then(|f| f.set_modified(UNIX_EPOCH))
        .expect("backdate the stamp");
    change();
    let deadline = Instant::now() + Duration::from_secs(5); // clock-safe: caps the wait for the stamp the hook touches
    while fs::metadata(stamp)
        .and_then(|m| m.modified())
        .expect("stamp")
        == UNIX_EPOCH
    {
        if Instant::now() > deadline {
            // clock-safe: the same cap
            return false;
        }
        std::thread::sleep(Duration::from_millis(2)); // clock-safe: tmux runs the hook in the background; the stamp is its only signal
    }
    true
}

#[test_id(tr3a8kq)]
#[test]
fn a_second_ensure_over_a_real_tmux_makes_one_read_and_no_writes() {
    let dir = testkit::TempDir::new("ensure-real-tmux");
    let sock = dir.join("tmux.sock");
    let log = dir.join("calls.log");
    let wrapper = dir.join("tmux-wrapper");
    testkit::write_exe(
        &wrapper,
        &format!(
            "#!/bin/sh\necho \"$*\" >> {}\nexec tmux -S {} -f /dev/null \"$@\"\n",
            log.display(),
            sock.display()
        ),
    );
    let tmux = Tmux::with_bin(wrapper.to_str().unwrap());
    let health_sh = dir.join("health.sh");
    fs::write(&health_sh, "sleep 60\n").unwrap();

    assert!(tmux.ok(&[
        "new-session",
        "-d",
        "-s",
        "cockpit",
        "-x",
        "200",
        "-y",
        "50",
        "sleep 60"
    ]));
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
            &format!("sh {}", health_sh.display()),
        ])
        .expect("split");
    assert!(tmux.ok(&["set-option", "-p", "-t", &health, "@cockpit", "health"]));
    assert!(tmux.ok(&["set-option", "-w", "@cockpit_up", "1"]));

    let conf = Conf {
        spira_release: String::new(),
        cock: dir.path().to_path_buf(),
        run: dir.path().to_path_buf(),
        cwd: dir.path().display().to_string(),
        right_pct: 33,
        idle_secs: 600,
        mouse_on: true,
        clipboard_on: true,
        spira_repo: String::new(),
        spira_conf: None,
        runtime_dir: None,
        env_bin: "env/bin".into(),
    };
    let health_pid = tmux
        .run(&["display-message", "-p", "-t", &health, "#{pane_pid}"])
        .and_then(|p| p.parse().ok())
        .expect("health pane pid");
    // /proc names the pane's role only once its shell has exec'd the script, which load delays.
    let layout = Layout {
        tmux: Tmux::with_bin(wrapper.to_str().unwrap()),
        conf,
        pane_facts: Some(PaneFacts {
            roles: [(health_pid, Role::Health)].into(),
            health_stale: false,
        }),
    };
    let me = std::env::current_exe().unwrap();
    layout.ensure(&me, &me).expect("first ensure");
    let moved = dir.join("cockpit.moved");
    let touch = format!("run-shell -b touch {}", moved.display());
    let hooks = tmux
        .run(&["show-hooks", "-g", ";", "show-hooks", "-gw"])
        .expect("show-hooks")
        .replace('"', "");
    for (name, _) in spira_config::cockpit_hooks::HOOKS {
        assert!(
            hooks.lines().any(|l| l == format!("{name}[0] {touch}")),
            "{name}: {hooks}"
        );
    }
    fs::write(&log, "").unwrap();
    layout.ensure(&me, &me).expect("second ensure");
    let calls = fs::read_to_string(&log).unwrap();
    assert_eq!(calls.lines().count(), 1, "{calls}");
    for change in [
        &["rename-session", "-t", "cockpit", "renamed"][..],
        &["set-option", "-pu", "-t", &health, "@cockpit"][..],
    ] {
        assert!(
            touches_the_stamp(&moved, || assert!(tmux.ok(change))),
            "{change:?} left the stamp alone"
        );
    }
    let _ = tmux.ok(&["kill-server"]);
}

#[test_id(tsefloy)]
#[test]
fn ensure_over_a_real_tmux_closes_a_mail_pane_and_the_session_pane_takes_its_rows() {
    let dir = testkit::TempDir::new("ensure-real-tmux-mail");
    let sock = dir.join("tmux.sock");
    let wrapper = dir.join("tmux-wrapper");
    testkit::write_exe(
        &wrapper,
        &format!(
            "#!/bin/sh\nexec tmux -S {} -f /dev/null \"$@\"\n",
            sock.display()
        ),
    );
    let tmux = Tmux::with_bin(wrapper.to_str().unwrap());
    let health_sh = dir.join("health.sh");
    fs::write(&health_sh, "sleep 60\n").unwrap();

    assert!(tmux.ok(&[
        "new-session",
        "-d",
        "-s",
        "cockpit",
        "-x",
        "200",
        "-y",
        "50",
        "sleep 60"
    ]));
    let session = tmux
        .run(&["display-message", "-p", "#{pane_id}"])
        .expect("session pane")
        .trim()
        .to_string();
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
            &format!("sh {}", health_sh.display()),
        ])
        .expect("split");
    let mail = tmux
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
            &session,
            "sleep 60",
        ])
        .expect("split");
    assert!(tmux.ok(&[
        "set-option",
        "-p",
        "-t",
        health.trim(),
        "@cockpit",
        "health"
    ]));
    assert!(tmux.ok(&["set-option", "-p", "-t", mail.trim(), "@cockpit", "mail"]));
    assert!(tmux.ok(&["set-option", "-w", "@cockpit_up", "1"]));
    let rows = |pane: &str| {
        tmux.run(&["display-message", "-p", "-t", pane, "#{pane_height}"])
            .and_then(|h| h.trim().parse::<u32>().ok())
    };
    assert!(
        rows(&session).unwrap() < 50,
        "the mail pane takes rows from the session pane"
    );

    let conf = Conf {
        spira_release: String::new(),
        cock: dir.path().to_path_buf(),
        run: dir.path().to_path_buf(),
        cwd: dir.path().display().to_string(),
        right_pct: 33,
        idle_secs: 0,
        mouse_on: true,
        clipboard_on: true,
        spira_repo: String::new(),
        spira_conf: None,
        runtime_dir: None,
        env_bin: "env/bin".into(),
    };
    let layout = Layout {
        tmux: Tmux::with_bin(wrapper.to_str().unwrap()),
        conf,
        pane_facts: None,
    };
    let me = std::env::current_exe().unwrap();
    layout.ensure(&me, &me).expect("ensure");
    let panes = tmux
        .run(&["list-panes", "-F", "#{pane_id}"])
        .expect("panes");
    assert!(!panes.lines().any(|p| p == mail.trim()), "{panes}");
    assert_eq!(
        rows(&session),
        Some(50),
        "the session pane fills the left column"
    );
    let _ = tmux.ok(&["kill-server"]);
}
