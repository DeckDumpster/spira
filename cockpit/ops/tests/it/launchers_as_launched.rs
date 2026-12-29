//! Every command the harness hands to something outside itself, run the way that something
//! runs it: the text the harness registers, under `env_clear`, never a path this target
//! assembled. The scripts are the subject; the programs beside them that other crates own
//! (`spira-config`, `watchd`) are stubs, because an integration target of this crate is not
//! built with those binaries. Each case also runs the command broken, because a launcher
//! that passes either way proves nothing.

use release::session_hook::{resolve, Paths};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use testkit::ClearedEnv as _;
use testkit::TempDir;

const SPIRA_CONFIG: &str = "#!/bin/bash\ncase \"$1\" in resolve) cat \"$STUB_RESOLVED\" ;; env-bootstrap) ;; *) exit 1 ;; esac\n";
const WATCHD: &str = "#!/bin/sh\n[ -n \"$SPIRA_TOML\" ] || { echo 'watchd: manifest unreadable: SPIRA_TOML is not set' >&2; exit 2; }\nprintf 'NAME UNIT HEALTH UNREAD\\nprobe daemon ok 0\\n'\n";
fn sys_path() -> String {
    testkit::script_path()
}

fn repo() -> PathBuf {
    testkit::manifest_dir()
        .join("../..")
        .canonicalize()
        .unwrap()
}

struct Rig {
    dir: TempDir,
    toml: PathBuf,
    release: PathBuf,
}

impl Rig {
    fn new() -> Rig {
        let dir = TempDir::new("launchers");
        let release = dir.join("rel");
        std::fs::create_dir_all(release.join("bin")).unwrap();
        std::os::unix::fs::symlink(repo().join("spira"), release.join("spira")).unwrap();
        let (run, mail) = (dir.join("run"), dir.join("mail"));
        let (prod, run_s, mail_s) = (
            release.join("spira").display().to_string(),
            run.display().to_string(),
            mail.display().to_string(),
        );
        let brain = dir.join("brain").display().to_string();
        std::fs::create_dir_all(&brain).unwrap();
        let toml = spira_config::process::fixture_toml(
            &dir,
            &[
                ("SPIRA_PROD", &prod),
                ("SPIRA_RUN", &run_s),
                ("SPIRA_MAIL", &mail_s),
                ("SPIRA_DB", ""),
                ("SPIRA_WIKI", &brain),
            ],
        );
        let doc = spira_config::validate(&std::fs::read_to_string(&toml).unwrap()).unwrap();
        let home = repo().join("spira");
        let env: BTreeMap<String, String> =
            [("HOME".to_string(), dir.display().to_string())].into();
        let resolved = spira_config::resolve::resolve(spira_config::resolve::ResolveInput {
            env: &env,
            home: &home,
            repo: &repo(),
            toml: Some(&doc),
            conf_d: &home.join("conf.d"),
        })
        .unwrap_or_else(|_| panic!("the fixture config resolves"));
        std::fs::write(dir.join("resolved.sh"), resolved.to_sh_all()).unwrap();
        for (name, body) in [("spira-config", SPIRA_CONFIG), ("watchd", WATCHD)] {
            testkit::write_exe(release.join("bin").join(name), body);
        }
        Rig { dir, toml, release }
    }

    fn paths(&self) -> Paths {
        resolve(
            &self.release,
            "",
            &sys_path(),
            &self.toml.display().to_string(),
            self.dir.join("settings.json"),
        )
        .unwrap()
    }

    /// `sh -c <command>` under the environment the client gives it: a home, a bare `PATH`,
    /// and nothing of Spira's.
    fn as_client(&self, command: &str, stdin: &str) -> Output {
        let mut c = Command::new("bash");
        c.env_cleared()
            .env("HOME", &*self.dir)
            .env("PATH", sys_path())
            .env("STUB_RESOLVED", self.dir.join("resolved.sh"))
            .args(["-c", command])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = c.spawn().unwrap();
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    /// A launcher at the repository root, run from the operator's login environment: `SPIRA_TOML`
    /// and `SPIRA_RELEASE` when `profile`, nothing when not.
    fn launcher(&self, script: &str, profile: Profile) -> Output {
        let mut c = Command::new(repo().join(script));
        c.env_cleared()
            .env("HOME", &*self.dir)
            .env(
                "PATH",
                format!("{}:{}", self.release.join("bin").display(), sys_path()),
            )
            .env("TMUX_TMPDIR", &*self.dir)
            .env("STUB_RESOLVED", self.dir.join("resolved.sh"))
            .arg("status")
            .stdin(Stdio::null());
        if profile != Profile::Nothing {
            c.env("SPIRA_RELEASE", &self.release);
        }
        if profile == Profile::Full {
            c.env("SPIRA_TOML", &self.toml);
        }
        c.output().unwrap()
    }
}

impl Rig {
    /// A program of the release, found on `PATH` the way an operator's shell finds it, under the
    /// login environment `profile` gives.
    fn on_path(&self, program: &str, args: &str, profile: Profile) -> Output {
        let mut c = Command::new("bash");
        c.env_cleared()
            .env("HOME", &*self.dir)
            .env(
                "PATH",
                format!("{}:{}", self.release.join("bin").display(), sys_path()),
            )
            .env("TMUX_TMPDIR", &*self.dir)
            .env("STUB_RESOLVED", self.dir.join("resolved.sh"))
            .args(["-c", &format!("{program} {args}")])
            .stdin(Stdio::null());
        if profile != Profile::Nothing {
            c.env("SPIRA_RELEASE", &self.release);
        }
        if profile == Profile::Full {
            c.env("SPIRA_TOML", &self.toml);
        }
        c.output().unwrap()
    }
}

#[derive(PartialEq, Clone, Copy)]
enum Profile {
    Full,
    WithoutToml,
    Nothing,
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// The registered command with its `SPIRA_TOML` assignment removed.
fn unconfigured(command: &str) -> String {
    command
        .split(' ')
        .filter(|w| !w.starts_with("SPIRA_TOML="))
        .collect::<Vec<_>>()
        .join(" ")
}

fn assert_launcher_reports_a_state_and_refuses_bare(script: &str) {
    let rig = Rig::new();
    link_built(&rig, "rebuild");
    let run = rig.launcher(script, Profile::Full);
    assert!(
        !text(&run).contains("SPIRA_TOML") && !text(&run).contains("refusing"),
        "{script} refused with its config set: {}",
        text(&run)
    );
    assert!(
        matches!(run.status.code(), Some(0 | 1)),
        "{script} status: {}",
        text(&run)
    );
    for profile in [Profile::WithoutToml, Profile::Nothing] {
        let bare = rig.launcher(script, profile);
        assert_ne!(
            bare.status.code(),
            Some(0),
            "{script} ran without its config: {}",
            text(&bare)
        );
        if profile == Profile::WithoutToml {
            assert!(
                text(&bare).contains("SPIRA_TOML"),
                "{script} refused without saying why: {}",
                text(&bare)
            );
        }
    }
}

// covers: UC-operator-launchers-02
#[test_id(tsnhuni)]
#[test]
fn cockpit_status_runs_from_a_login_environment_and_refuses_bare() {
    assert_launcher_reports_a_state_and_refuses_bare("cockpit.sh");
}

// covers: UC-operator-launchers-03
#[test_id(t5y02ii)]
#[test]
fn concierge_status_runs_from_a_login_environment_and_refuses_bare() {
    assert_launcher_reports_a_state_and_refuses_bare("concierge.sh");
}

// covers: UC-operator-launchers-07
#[test_id(ts1y6yf)]
#[test]
fn ensure_cockpit_status_runs_from_a_login_environment_and_names_its_release() {
    let rig = Rig::new();
    link_built(&rig, "ensure-cockpit");
    let run = rig.on_path("ensure-cockpit", "status", Profile::Full);
    assert!(
        matches!(run.status.code(), Some(0 | 1)),
        "status: {}",
        text(&run)
    );
    assert!(
        text(&run).contains(&rig.release.display().to_string()),
        "status does not name its release: {}",
        text(&run)
    );
    let no_config = rig.on_path("ensure-cockpit", "status", Profile::WithoutToml);
    assert_ne!(no_config.status.code(), Some(0), "{}", text(&no_config));
    assert!(
        text(&no_config).contains("SPIRA_TOML"),
        "refused without saying why: {}",
        text(&no_config)
    );
    let bare = rig.on_path("ensure-cockpit", "status", Profile::Nothing);
    assert_ne!(bare.status.code(), Some(0), "{}", text(&bare));
}

// covers: UC-operator-launchers-05, UC-operator-channel-48
#[test_id(tiga8ed)]
#[test]
fn the_registered_session_start_command_prints_the_watcher_summary_as_the_client_runs_it() {
    let rig = Rig::new();
    let command = rig.paths().hook_command();
    let hook_in = r#"{"hook_event_name":"SessionStart","source":"startup"}"#;
    let out = rig.as_client(&command, hook_in);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(
        text(&out).contains("probe"),
        "no watcher summary: {}",
        text(&out)
    );

    let broken = rig.as_client(&unconfigured(&command), hook_in);
    assert!(
        !text(&broken).contains("probe"),
        "the summary survived without SPIRA_TOML: {}",
        text(&broken)
    );
}

fn link_built(rig: &Rig, name: &str) {
    std::os::unix::fs::symlink(testkit::bin_exe(name), rig.release.join("bin").join(name)).unwrap();
}

// covers: UC-operator-launchers-04
#[test_id(tkynw66)]
#[test]
fn the_ops_pane_renders_once_from_a_login_environment_and_names_the_missing_runtime_directory_without_it(
) {
    let rig = Rig::new();
    link_built(&rig, "health");
    let xdg = rig.dir.join("xdg");
    let document = cockpit_ops::lcview::document_path(&spira_config::cockpit_view_dir(&xdg));
    std::fs::create_dir_all(document.parent().unwrap()).unwrap();
    std::fs::write(
        &document,
        serde_json::to_vec(&cockpit_ops::lcview::Snapshot {
            now: 1,
            world: "plane work: RUNNING".into(),
            ..Default::default()
        })
        .unwrap(),
    )
    .unwrap();
    let health = |runtime: Option<&Path>| {
        let mut c = Command::new(rig.release.join("bin/health"));
        c.env_cleared()
            .env("HOME", &*rig.dir)
            .env("PATH", sys_path())
            .arg("once")
            .stdin(Stdio::null());
        if let Some(d) = runtime {
            c.env("XDG_RUNTIME_DIR", d);
        }
        c.output().unwrap()
    };
    let run = health(Some(&xdg));
    assert_eq!(run.status.code(), Some(0), "{}", text(&run));
    assert!(
        text(&run).contains("SPIRA") && text(&run).contains("world RUNNING"),
        "{}",
        text(&run)
    );
    let bare = health(None);
    assert_eq!(bare.status.code(), Some(1));
    assert!(
        text(&bare).contains("XDG_RUNTIME_DIR"),
        "no runtime directory refuses by name: {}",
        text(&bare)
    );
}

/// Runs `command` under `sh -c` on a pseudo-terminal that is its controlling one, as a tmux
/// pane does, and returns what it drew once `until` appears or the cap is reached.
fn on_a_pty(command: &str, env: &[(&str, &Path)], until: &[&str]) -> String {
    use std::io::Read;
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    let (mut master, mut slave) = (0, 0);
    let mut size = libc::winsize {
        ws_row: 50,
        ws_col: 160,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                // macOS takes *mut, Linux *const; a bare `&mut` gets "fixed" by clippy.
                std::ptr::from_mut(&mut size),
            )
        },
        0
    );
    let dup = |fd| Stdio::from(unsafe { OwnedFd::from_raw_fd(libc::dup(fd)) });
    let mut c = Command::new("sh");
    c.env_cleared()
        .env("TERM", "xterm")
        .args(["-c", command])
        .stdin(dup(slave))
        .stdout(dup(slave))
        .stderr(dup(slave));
    for (k, v) in env {
        c.env(k, v);
    }
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            libc::ioctl(0, libc::TIOCSCTTY as _, 0);
            Ok(())
        });
    }
    let mut child = testkit::ChildGuard::spawn(&mut c);
    unsafe { libc::close(slave) };
    let mut reader = unsafe { std::fs::File::from_raw_fd(master) };
    let (mut seen, mut buf) = (String::new(), [0u8; 8192]);
    for _ in 0..100 {
        let mut p = libc::pollfd {
            fd: master,
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&mut p, 1, 100) } > 0 {
            match reader.read(&mut buf) {
                Ok(n) if n > 0 => seen.push_str(&String::from_utf8_lossy(&buf[..n])),
                _ => break,
            }
        }
        if until.iter().any(|u| seen.contains(u)) {
            break;
        }
    }
    child.kill();
    seen
}

// covers: UC-cockpit-observability-51
#[test_id(t04pbhv)]
#[test]
fn the_ops_pane_start_command_resolves_its_config_and_draws_the_lifecycle_view() {
    let rig = Rig::new();
    link_built(&rig, "lc-view");
    let conf = cockpit_ops::layout::Conf {
        spira_release: rig.release.display().to_string(),
        cock: PathBuf::new(),
        run: PathBuf::new(),
        cwd: String::new(),
        right_pct: 33,
        idle_secs: 0,
        mouse_on: true,
        clipboard_on: true,
        spira_repo: String::new(),
        spira_conf: None,
        runtime_dir: Some(rig.dir.join("xdg").display().to_string()),
        env_bin: "env/bin".into(),
    };
    let document =
        cockpit_ops::lcview::document_path(&spira_config::cockpit_view_dir(&rig.dir.join("xdg")));
    std::fs::create_dir_all(document.parent().unwrap()).unwrap();
    std::fs::write(
        &document,
        serde_json::to_vec(&cockpit_ops::lcview::Snapshot {
            now: 1,
            ..Default::default()
        })
        .unwrap(),
    )
    .unwrap();
    let command = conf.health_cmd();
    let server_env = [
        ("HOME", &*rig.dir as &Path),
        ("SPIRA_TOML", rig.toml.as_path()),
    ];
    let drawn = on_a_pty(&command, &server_env, &["refresh", "SPIRA_TOML is not set"]);
    assert!(drawn.contains("refresh"), "no frame: {drawn}");
    assert!(
        !drawn.contains("SPIRA_TOML is not set") && !drawn.contains("cannot resolve"),
        "{drawn}"
    );

    let without_config = on_a_pty(
        &command,
        &server_env[..1],
        &["refresh", "SPIRA_TOML is not set"],
    );
    assert!(
        without_config.contains("SPIRA_TOML is not set"),
        "the pane drew a frame with no config: {without_config}"
    );
}

#[test_id(tzf34g4)]
#[test]
fn the_ops_pane_prints_the_document_once_and_names_what_is_missing() {
    let rig = Rig::new();
    link_built(&rig, "lc-view");
    let xdg = rig.dir.join("xdg");
    let once = |runtime: Option<&Path>| {
        let mut c = Command::new(rig.release.join("bin/lc-view"));
        c.env_cleared()
            .env("HOME", &*rig.dir)
            .env("PATH", sys_path())
            .arg("once")
            .stdin(Stdio::null());
        if let Some(d) = runtime {
            c.env("XDG_RUNTIME_DIR", d);
        }
        c.output().unwrap()
    };
    let missing = once(Some(&xdg));
    assert!(
        text(&missing).contains("spira-cockpit/snapshot.json"),
        "{}",
        text(&missing)
    );
    let document = cockpit_ops::lcview::document_path(&spira_config::cockpit_view_dir(&xdg));
    std::fs::create_dir_all(document.parent().unwrap()).unwrap();
    let snap = cockpit_ops::lcview::Snapshot {
        now: 1,
        world: "plane work: RUNNING".into(),
        ..Default::default()
    };
    std::fs::write(&document, serde_json::to_vec(&snap).unwrap()).unwrap();
    let drawn = once(Some(&xdg));
    assert_eq!(drawn.status.code(), Some(0), "{}", text(&drawn));
    assert!(
        text(&drawn).contains("LIFECYCLE") && !text(&drawn).contains("snapshot.json"),
        "{}",
        text(&drawn)
    );
    let bare = once(None);
    assert_eq!(bare.status.code(), Some(1));
    assert!(
        text(&bare).contains("XDG_RUNTIME_DIR"),
        "no runtime directory refuses by name: {}",
        text(&bare)
    );
}

// covers: UC-operator-launchers-14
#[test_id(tre5qac)]
#[test]
fn cockpit_remote_status_runs_from_a_bare_ssh_environment_in_the_release_it_sits_in() {
    let rig = Rig::new();
    let installed = rig.release.join("bin/cockpit-remote");
    std::fs::copy(testkit::bin_exe("cockpit-remote"), &installed).unwrap();
    let config = rig.dir.join(".config/spira").join(spira_config::FILE_NAME);
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::copy(&rig.toml, &config).unwrap();
    let ssh = |args: &[&str]| {
        Command::new(&installed)
            .env_cleared()
            .env("HOME", &*rig.dir)
            .env("PATH", sys_path())
            .env("TMUX_TMPDIR", &*rig.dir)
            .env("STUB_RESOLVED", rig.dir.join("resolved.sh"))
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };

    let status = ssh(&["status"]);
    assert!(
        matches!(status.status.code(), Some(0 | 1)),
        "status: {}",
        text(&status)
    );
    assert!(
        text(&status).contains(&rig.release.display().to_string()),
        "status does not name its release: {}",
        text(&status)
    );

    let unknown = ssh(&["frobnicate"]);
    assert_eq!(unknown.status.code(), Some(2), "{}", text(&unknown));
    assert!(
        text(&unknown).contains("attach") && text(&unknown).contains("status"),
        "{}",
        text(&unknown)
    );

    std::fs::remove_file(&config).unwrap();
    let unconfigured = ssh(&["status"]);
    assert_eq!(
        unconfigured.status.code(),
        Some(1),
        "{}",
        text(&unconfigured)
    );
    assert!(
        text(&unconfigured).contains("SPIRA_TOML"),
        "{}",
        text(&unconfigured)
    );
}

/// The installed `cockpit-remote` over a bare ssh environment, with the unit manager, the unit's
/// own program and tmux stood in. `SPIRA_UNITS` picks the stubbed host.
struct RotateRig {
    rig: Rig,
    stubs: PathBuf,
}

const OLD_ROTATION: &str = "{\"id\":\"old\",\"event\":\"start\",\"at\":1}\n{\"id\":\"old\",\"event\":\"end\",\"at\":2,\"outcome\":\"failed\",\"detail\":\"an earlier reason\"}\n";

const STUB_TMUX: &str = r#"#!/bin/sh
here="$(dirname "$0")"
echo "$*" >> "$here/tmux.calls"
case "$*" in
*list-panes*pane_pid*) echo "|4242" ;;
*list-clients*) echo 4242 ;;
esac
exit 0
"#;

const STUB_BUSY_SYSTEMCTL: &str = r#"#!/bin/sh
printf 'Id=%s\nLoadState=loaded\nActiveState=active\n' "$3"
"#;

impl RotateRig {
    fn new(wait_secs: &str) -> RotateRig {
        let rig = Rig::new();
        std::fs::copy(
            testkit::bin_exe("cockpit-remote"),
            rig.release.join("bin/cockpit-remote"),
        )
        .unwrap();
        let config = rig.dir.join(".config/spira").join(spira_config::FILE_NAME);
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        let text = std::fs::read_to_string(&rig.toml).unwrap();
        let key = "cockpit_rotate_wait_secs = ";
        let set: String = text
            .lines()
            .map(|l| {
                if l.starts_with(key) {
                    format!("{key}{wait_secs}\n")
                } else {
                    format!("{l}\n")
                }
            })
            .collect();
        assert!(set.contains(&format!("{key}{wait_secs}")), "{set}");
        std::fs::write(&config, set).unwrap();
        let stubs = rig.dir.join("stubs");
        std::fs::create_dir_all(&stubs).unwrap();
        testkit::write_exe(stubs.join("tmux"), STUB_TMUX);
        testkit::write_exe(stubs.join("systemctl"), STUB_BUSY_SYSTEMCTL);
        #[cfg(target_os = "macos")]
        testkit::write_exe(stubs.join("timeout"), "#!/bin/sh\nshift 2\nexec \"$@\"\n");
        let notes = rig.dir.join("run/concierge-notes");
        std::fs::create_dir_all(notes.join("detached")).unwrap();
        std::fs::write(notes.join("rotations.jsonl"), OLD_ROTATION).unwrap();
        std::fs::write(
            notes.join("detached/rotate.log"),
            "a line of an earlier rotation\n",
        )
        .unwrap();
        RotateRig { rig, stubs }
    }

    /// The program the rotation unit runs: two progress lines, then `ending`.
    fn unit_that(&self, ending: &str) {
        let records = self.rig.dir.join("run/concierge-notes/rotations.jsonl");
        let body = format!(
            r#"#!/bin/sh
records='{records}'
echo "$$" > '{pid}'
echo 'rotate: starting'
echo 'rotate: old session has exited'
{ending}
"#,
            records = records.display(),
            pid = self.rig.dir.join("unit.pid").display(),
        );
        testkit::write_exe(self.rig.release.join("bin/ensure-cockpit"), &body);
    }

    fn rotate(&self, units: &str, args: &[&str]) -> Output {
        Command::new(self.rig.release.join("bin/cockpit-remote"))
            .env_cleared()
            .env("HOME", &*self.rig.dir)
            .env("PATH", format!("{}:{}", self.stubs.display(), sys_path()))
            .env("TMUX_TMPDIR", &*self.rig.dir)
            .env("STUB_RESOLVED", self.rig.dir.join("resolved.sh"))
            .env("SPIRA_UNITS", units)
            .arg("rotate")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn attached(&self) -> bool {
        std::fs::read_to_string(self.stubs.join("tmux.calls"))
            .is_ok_and(|c| c.lines().any(|l| l == "attach -t =cockpit"))
    }
}

fn ends(outcome: &str, detail: &str) -> String {
    format!(
        r#"echo '{{"id":"'"$4"'","event":"end","at":4,"outcome":"{outcome}","detail":"{detail}"}}' >> "$records""#
    )
}

// covers: UC-operator-launchers-14
#[test_id(t2072mr)]
#[test]
fn cockpit_remote_rotate_shows_a_good_rotations_progress_and_outcome_then_attaches() {
    let r = RotateRig::new("60");
    r.unit_that(&ends("confirmed", "new-session-id"));
    let run = r.rotate("process", &[]);
    let out = text(&run);
    assert_eq!(run.status.code(), Some(0), "{out}");
    for said in [
        "rotating the Concierge session in ",
        "rotate: starting",
        "rotate: old session has exited",
        "ended: confirmed",
    ] {
        assert!(out.contains(said), "no {said:?}: {out}");
    }
    assert!(!out.contains("earlier"), "an earlier rotation shown: {out}");
    assert!(r.attached(), "{out}");
}

// covers: UC-operator-launchers-14
#[test_id(t63dnc0)]
#[test]
fn cockpit_remote_rotate_that_fails_exits_nonzero_with_the_records_reason_and_does_not_attach() {
    let r = RotateRig::new("60");
    r.unit_that(&ends("failed", "concierge.sh start failed: no such model"));
    let run = r.rotate("process", &["--force"]);
    let out = text(&run);
    assert_eq!(run.status.code(), Some(1), "{out}");
    assert!(
        out.contains("ended: FAILED: concierge.sh start failed: no such model"),
        "{out}"
    );
    assert!(!r.attached(), "{out}");
}

// covers: UC-operator-launchers-14
#[test_id(t0s4d1q)]
#[test]
fn cockpit_remote_rotate_is_refused_while_one_is_in_flight_and_does_not_attach() {
    let r = RotateRig::new("60");
    r.unit_that("exit 0");
    let run = r.rotate("cli", &[]);
    let out = text(&run);
    assert_eq!(run.status.code(), Some(1), "{out}");
    assert!(
        out.contains("ensure-cockpit rotate: REFUSED: a rotation is already in flight"),
        "{out}"
    );
    assert!(
        !r.rig.dir.join("unit.pid").exists() && !r.attached(),
        "{out}"
    );
}

// covers: UC-operator-launchers-14
#[test_id(tewo1yb)]
#[test]
fn cockpit_remote_rotate_past_its_deadline_exits_nonzero_naming_what_it_waited_for() {
    // Long enough for the unit to start, which a Mac's look at each new script delays.
    let secs = if cfg!(target_os = "macos") { "8" } else { "1" };
    let r = RotateRig::new(secs);
    r.unit_that("exec sleep 600");
    let run = r.rotate("process", &[]);
    let pid = std::fs::read_to_string(r.rig.dir.join("unit.pid")).unwrap();
    unsafe { libc::kill(pid.trim().parse().unwrap(), libc::SIGKILL) };
    let out = text(&run);
    assert_eq!(run.status.code(), Some(1), "{out}");
    assert!(
        out.contains(&format!("waited {secs} s for the rotation in "))
            && out.contains("rotations.jsonl"),
        "{out}"
    );
    assert!(out.contains("rotate: starting") && !r.attached(), "{out}");
}

// covers: UC-operator-launchers-14
#[test_id(t1u3zqm)]
#[test]
fn cockpit_remote_rotate_whose_unit_dies_without_an_outcome_says_so_without_waiting_out_the_deadline(
) {
    let r = RotateRig::new("600");
    r.unit_that("exit 3");
    let run = r.rotate("process", &[]);
    let out = text(&run);
    assert_eq!(run.status.code(), Some(1), "{out}");
    assert!(
        out.contains("ended without writing its outcome") && out.contains("rotate: starting"),
        "{out}"
    );
    assert!(!r.attached(), "{out}");
}

// covers: UC-operator-launchers-14
#[test_id(tplurva)]
#[test]
fn cockpit_remote_rotate_with_no_usable_wait_is_refused_before_any_rotation_starts() {
    let r = RotateRig::new("0");
    r.unit_that("exit 0");
    let run = r.rotate("process", &[]);
    let out = text(&run);
    assert_eq!(run.status.code(), Some(1), "{out}");
    assert!(
        out.contains("COCKPIT_ROTATE_WAIT_SECS")
            && out.contains(&r.rig.dir.join(".config/spira").display().to_string()),
        "{out}"
    );
    assert!(
        !r.rig.dir.join("unit.pid").exists() && !r.attached(),
        "{out}"
    );
}

// covers: UC-operator-launchers-14
#[test_id(td9cnrr)]
#[test]
fn cockpit_remote_rotate_dry_run_says_what_it_would_do_and_does_not_attach() {
    let r = RotateRig::new("60");
    r.unit_that("exit 0");
    let run = r.rotate("process", &["--dry-run"]);
    let out = text(&run);
    assert_eq!(run.status.code(), Some(0), "{out}");
    assert!(
        out.contains("rotate: dry run: would stop the session"),
        "{out}"
    );
    assert!(
        !r.rig.dir.join("unit.pid").exists() && !r.attached(),
        "{out}"
    );
}

const UNIT_SYSTEMD_RUN: &str = r#"#!/bin/sh
unit=""; remain=0; scope=0
while [ $# -gt 0 ]; do
    case "$1" in
    --unit=*) unit="${1#--unit=}" ;;
    --remain-after-exit) remain=1 ;;
    --scope) scope=1 ;;
    --setenv=*) export "${1#--setenv=}" ;;
    --) shift; break ;;
    esac
    shift
done
[ "$scope" = 1 ] && exec "$@"
[ -n "$unit" ] || unit="run-u$$"
mkdir -p "$STUB_UNITS/$unit"
echo "$remain" > "$STUB_UNITS/$unit/remain"
own=; command -v setsid > /dev/null && own=setsid
STUB_UNIT="$unit" $own "$@" > /dev/null 2>&1 &
echo "$!" > "$STUB_UNITS/$unit/pid"
"#;
const UNIT_SYSTEMCTL: &str = r#"#!/bin/sh
shift
case "$1" in
stop)
    unit="${2%.service}"
    touch "$STUB_UNITS/$unit/stopped"
    [ -d /proc ] || ps -axEww -o pid=,command= | grep "STUB_UNIT=$unit " |
        while read -r pid _; do kill "$pid" 2>/dev/null; done
    for env in /proc/[0-9]*/environ; do
        if tr '\0' '\n' < "$env" 2>/dev/null | grep -qx "STUB_UNIT=$unit"; then
            pid="${env#/proc/}"; kill "${pid%/environ}" 2>/dev/null
        fi
    done ;;
show) echo inactive ;;
esac
exit 0
"#;
const UNIT_CLAUDE: &str = r#"#!/bin/sh
settle="$STUB_UNITS/../settle"
mkdir -p "$settle"
case " $* " in
*" --resume "*) touch "$settle/resumed"; exit 1 ;;
esac
touch "$settle/up"
exec sleep 600
"#;
/// Stands in for the settle `sleep`: returns when the stub client has either come up or tmux
/// itself reports the resumed client's pane dead (the flag the launcher then reads), under a
/// deadline, so the check that follows never runs before the event it judges.
const UNIT_SETTLE_SLEEP: &str = r#"#!/bin/sh
[ "$1" = "0.15" ] || exec /bin/sleep "$@"
settle="$STUB_UNITS/../settle"
i=0
while [ "$i" -lt 12000 ]; do
    if [ -e "$settle/up" ]; then rm -f "$settle/up"; exit 0; fi
    if [ -e "$settle/resumed" ] && [ "$(tmux -L "$STUB_SOCKET" list-panes -t "$STUB_SOCKET" -F '#{pane_dead}' 2>/dev/null | head -1)" = 1 ]; then rm -f "$settle/resumed"; exit 0; fi
    /bin/sleep 0.01
    i=$((i + 1))
done
touch "$settle/timeout"
exit 0
"#;
const UNIT_RULE: &str = "#!/bin/sh\nprintf '## law-fixture\\nbody\\n'\n";
const UNIT_RELEASE: &str = "#!/bin/sh\nexit 0\n";
const UNIT_SPIRA_CONFIG: &str = "#!/bin/bash\ncase \"$1\" in resolve) cat \"$STUB_RESOLVED\" ;; env-bootstrap|require) ;; rune) case \"$2\" in model) echo fixture-model ;; *) echo \"$4\" ;; esac ;; *) exit 1 ;; esac\n";

/// A real tmux server on a private socket, driven by the real `concierge.sh`, with `claude`,
/// `systemd-run` and `systemctl` replaced by stand-ins that model a transient unit: active
/// while its process lives, and with `--remain-after-exit` until it is stopped.
struct UnitRig {
    rig: Rig,
    socket: String,
}

impl Drop for UnitRig {
    fn drop(&mut self) {
        self.tmux(&["kill-server"]);
    }
}

impl UnitRig {
    fn new(tag: &str) -> UnitRig {
        let rig = Rig::new();
        let bin = rig.release.join("bin");
        for (name, body) in [
            ("systemd-run", UNIT_SYSTEMD_RUN),
            ("systemctl", UNIT_SYSTEMCTL),
            ("claude", UNIT_CLAUDE),
            ("sleep", UNIT_SETTLE_SLEEP),
            ("rule", UNIT_RULE),
            ("release", UNIT_RELEASE),
            ("spira-config", UNIT_SPIRA_CONFIG),
        ] {
            testkit::write_exe(bin.join(name), body);
        }
        link_built(&rig, "concierge");
        std::fs::create_dir_all(rig.dir.join("units")).unwrap();
        std::fs::create_dir_all(rig.dir.join("projects")).unwrap();
        let socket = format!("concierge-{tag}-{}", std::process::id());
        UnitRig { rig, socket }
    }

    fn brain(&self) -> PathBuf {
        self.rig.dir.join("brain")
    }

    fn path(&self) -> String {
        format!(
            "{}:{}",
            self.rig.release.join("bin").display(),
            std::env::var("PATH").unwrap_or_else(|_| sys_path())
        )
    }

    fn concierge(&self, verb: &[&str]) -> Output {
        Command::new(repo().join("concierge.sh"))
            .env_cleared()
            .env("HOME", &*self.rig.dir)
            .env("PATH", self.path())
            .env("TMUX_TMPDIR", &*self.rig.dir)
            .env("STUB_RESOLVED", self.rig.dir.join("resolved.sh"))
            .env("STUB_UNITS", self.rig.dir.join("units"))
            .env("SPIRA_RELEASE", &self.rig.release)
            .env("SPIRA_TOML", &self.rig.toml)
            .env("SPIRA_TOKEN_PROJECTS", self.rig.dir.join("projects"))
            .env("STUB_SOCKET", &self.socket)
            .env("CONCIERGE_SOCKET", &self.socket)
            .env("CONCIERGE_SESSION", &self.socket)
            .env("CONCIERGE_LAUNCH_SETTLE", "0.15")
            .args(verb)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn tmux(&self, args: &[&str]) -> Output {
        Command::new("tmux")
            .env("PATH", self.path())
            .env("TMUX_TMPDIR", &*self.rig.dir)
            .args(["-L", &self.socket])
            .args(args)
            .output()
            .unwrap()
    }

    fn units(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.rig.dir.join("units"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        v.sort();
        v
    }

    /// Active as systemd documents it: not stopped, and either `--remain-after-exit` or the
    /// main process still alive.
    fn active_units(&self) -> Vec<String> {
        self.units()
            .into_iter()
            .filter(|u| {
                let d = self.rig.dir.join("units").join(u);
                let remain = std::fs::read_to_string(d.join("remain")).unwrap_or_default();
                let pid: u32 = std::fs::read_to_string(d.join("pid"))
                    .ok()
                    .and_then(|p| p.trim().parse().ok())
                    .unwrap_or(0);
                !d.join("stopped").exists() && (remain.trim() == "1" || testkit::alive(pid))
            })
            .collect()
    }

    /// The unit the live server was started in: the stand-in tags it into the environment of
    /// everything it launches.
    fn server_unit(&self) -> Option<String> {
        let pid = self.tmux(&["display-message", "-p", "#{pid}"]);
        let pid = String::from_utf8_lossy(&pid.stdout).trim().to_string();
        let env = spira_config::proc_table::environ(pid.parse().ok()?).ok()?;
        env.split(|b| *b == 0)
            .filter_map(|kv| {
                std::str::from_utf8(kv)
                    .ok()?
                    .strip_prefix("STUB_UNIT=")
                    .map(str::to_owned)
            })
            .next()
    }

    fn assert_only_the_servers_unit_is_active(&self) {
        let active = self.active_units();
        let holder = self.server_unit().expect("the server carries its unit");
        assert_eq!(
            active,
            vec![holder],
            "units {:?}: active ones must be exactly the one holding the server",
            self.units()
        );
    }
}

// covers: UC-operator-launchers-15
#[test_id(tcxunt1)]
#[test]
fn five_starts_and_stops_leave_one_active_unit_and_it_holds_the_server() {
    let r = UnitRig::new("five");
    for i in 0..5 {
        // The stub client writes no transcript, so the id a start records could not be resumed.
        let _ = std::fs::remove_file(r.rig.dir.join("run/concierge-session"));
        let start = r.concierge(&["start"]);
        assert!(
            start.status.success(),
            "start {i} ({:?}): {}",
            start.status,
            text(&start)
        );
        assert!(
            text(&start).contains("started as Remote Control"),
            "{}",
            text(&start)
        );
        r.assert_only_the_servers_unit_is_active();
        if i < 4 {
            assert!(r.concierge(&["stop"]).status.success());
        }
    }
}

// covers: UC-operator-launchers-15
#[test_id(tcxunt2)]
#[test]
fn a_start_beside_a_running_session_prints_already_running_and_creates_no_unit() {
    let r = UnitRig::new("again");
    let first = r.concierge(&["start"]);
    assert!(first.status.success(), "{}", text(&first));
    let before = r.units();
    let again = r.concierge(&["start"]);
    assert!(again.status.success(), "{}", text(&again));
    assert!(
        text(&again).contains("concierge: already running"),
        "{}",
        text(&again)
    );
    assert_eq!(r.units(), before);
    r.assert_only_the_servers_unit_is_active();
}

// covers: UC-operator-launchers-15
#[test_id(tcxunt3)]
#[test]
fn the_fresh_start_retry_leaves_one_active_unit_and_it_holds_the_server() {
    let r = UnitRig::new("fresh");
    std::fs::create_dir_all(r.rig.dir.join("run")).unwrap();
    std::fs::write(
        r.rig.dir.join("run/concierge-session"),
        format!("gone-id\n{}\n", r.brain().display()),
    )
    .unwrap();
    for i in 0..2 {
        let start = r.concierge(&["start"]);
        assert!(
            start.status.success(),
            "start {i} ({:?}): {}",
            start.status,
            text(&start)
        );
        assert!(text(&start).contains("started FRESH"), "{}", text(&start));
        let settle = r.rig.dir.join("settle");
        assert!(
            !settle.join("timeout").exists(),
            "a settle wait ran out its deadline"
        );
        assert!(
            !settle.join("resumed").exists() && !settle.join("up").exists(),
            "the settle waits consumed neither the resumed marker nor the fresh client's"
        );
        r.assert_only_the_servers_unit_is_active();
        r.concierge(&["stop"]);
    }
}

const LAPTOP_HALF: &str = "cockpit/remote/cockpit-spira";
const LAPTOP_INSTALL: &str = "cockpit/remote/cockpit-spira-install";

/// A laptop whose only `ssh` records its arguments and runs the remote command as a worker would:
/// in the worker's home, whose `~/.local/bin/cockpit-remote` links into its active release.
struct LaptopRig {
    dir: TempDir,
    release: PathBuf,
}

impl LaptopRig {
    fn new() -> LaptopRig {
        let dir = TempDir::new("laptop-half");
        let release = dir.join("worker/aaaa");
        for d in ["bin", "cockpit/remote"] {
            std::fs::create_dir_all(release.join(d)).unwrap();
        }
        for half in [LAPTOP_HALF, LAPTOP_INSTALL] {
            std::fs::copy(repo().join(half), release.join(half))
                .unwrap_or_else(|e| panic!("no {half} to release: {e}"));
        }
        testkit::write_exe(
            release.join("bin/cockpit-remote"),
            "#!/bin/sh\necho \"cockpit-remote $*\"\n",
        );
        std::os::unix::fs::symlink("aaaa", dir.join("worker/active")).unwrap();
        std::fs::create_dir_all(dir.join("worker/.local/bin")).unwrap();
        std::os::unix::fs::symlink(
            dir.join("worker/active/bin/cockpit-remote"),
            dir.join("worker/.local/bin/cockpit-remote"),
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("stubs")).unwrap();
        std::fs::create_dir_all(dir.join("laptop")).unwrap();
        let sh = format!("{}/sh", system_paths::BIN);
        testkit::write_exe(
            dir.join("stubs/ssh"),
            &format!(
                "#!{sh}\necho \"$*\" >> \"${{0%/*}}/ssh.calls\"\nwhile case $1 in -*) :;; *) false;; esac; do shift; done\nshift\nHOME=\"${{0%/*}}/../worker\" PATH={path} exec {sh} -c \"$1\"\n",
                path = sys_path()
            ),
        );
        std::os::unix::fs::symlink(on_test_path("dash"), dir.join("stubs/sh")).unwrap();
        LaptopRig { dir, release }
    }

    fn home(&self) -> PathBuf {
        self.dir.join("laptop")
    }

    /// The release's laptop half under `dash`, its `PATH` holding nothing but the stubs.
    fn cockpit_spira(&self, host: Option<&str>, args: &[&str]) -> Output {
        let _ = std::fs::remove_file(self.dir.join("stubs/ssh.calls"));
        let mut c = Command::new(on_test_path("dash"));
        c.env_cleared()
            .env("HOME", self.home())
            .env("PATH", self.dir.join("stubs"))
            .arg(self.release.join(LAPTOP_HALF))
            .args(args)
            .stdin(Stdio::null());
        if let Some(h) = host {
            c.env("COCKPIT_HOST", h);
        }
        c.output().unwrap()
    }

    fn ssh_calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("stubs/ssh.calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn record(&self, worker: &str) {
        let dir = self.home().join(".config/cockpit-spira");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("worker"), format!("{worker}\n")).unwrap();
    }
}

/// A program of the pinned tool environment the tests run under.
fn on_test_path(program: &str) -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|d| d.join(program))
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("{program} is not on PATH"))
}

fn dials(worker: &str, verb: &str) -> String {
    format!("-t {worker} exec \"$HOME/.local/bin/cockpit-remote\" {verb}")
}

// covers: UC-operator-launchers-16
#[test_id(t8qj4cl)]
#[test]
fn the_laptop_half_runs_the_workers_cockpit_remote_with_the_verb_it_was_given() {
    let rig = LaptopRig::new();
    rig.record("recorded-worker");
    for (args, verb) in [
        (&[][..], "attach"),
        (&["attach"], "attach"),
        (&["status"], "status"),
        (&["rotate"], "rotate"),
        (&["rotate", "--force"], "rotate --force"),
        (&["rotate", "--dry-run"], "rotate --dry-run"),
    ] {
        let run = rig.cockpit_spira(None, args);
        assert_eq!(run.status.code(), Some(0), "{args:?}: {}", text(&run));
        assert_eq!(
            rig.ssh_calls(),
            [dials("recorded-worker", verb)],
            "{args:?}"
        );
        assert_eq!(text(&run), format!("cockpit-remote {verb}\n"), "{args:?}");
    }

    rig.cockpit_spira(Some("env-worker"), &["status"]);
    assert_eq!(rig.ssh_calls(), [dials("env-worker", "status")]);
    rig.cockpit_spira(Some(""), &["status"]);
    assert_eq!(rig.ssh_calls(), [dials("recorded-worker", "status")]);

    for args in [
        &["frobnicate"][..],
        &["status", "; true"],
        &["rotate", "--in-unit"],
    ] {
        let run = rig.cockpit_spira(None, args);
        let said = text(&run);
        assert_eq!(run.status.code(), Some(2), "{args:?}: {said}");
        for name in ["attach", "status", "rotate"] {
            assert!(said.contains(name), "{args:?}: {said}");
        }
        assert!(
            rig.ssh_calls().is_empty(),
            "{args:?}: {:?}",
            rig.ssh_calls()
        );
    }

    std::fs::remove_dir_all(rig.home().join(".config")).unwrap();
    let unset = rig.cockpit_spira(None, &[]);
    assert_eq!(unset.status.code(), Some(1), "{}", text(&unset));
    assert!(
        text(&unset).contains("COCKPIT_HOST") && text(&unset).contains("install step"),
        "{}",
        text(&unset)
    );
    assert!(rig.ssh_calls().is_empty(), "{:?}", rig.ssh_calls());
}

// covers: UC-operator-launchers-16
#[test_id(tvtu4y4)]
#[test]
fn the_laptop_half_is_posix_sh_that_a_mac_runs_with_nothing_installed() {
    let rig = LaptopRig::new();
    let lint = |file: &Path| {
        Command::new(on_test_path("shellcheck"))
            .args(["--norc", "--shell=sh"])
            .arg(file)
            .output()
            .unwrap()
    };
    let planted = rig.dir.join("planted");
    std::fs::write(&planted, "#!/bin/sh\n[[ -n $1 ]] && source ./x\n").unwrap();
    let refused = lint(&planted);
    assert!(
        !refused.status.success() && text(&refused).contains("SC3"),
        "the lint does not refuse bash: {}",
        text(&refused)
    );

    for half in [LAPTOP_HALF, LAPTOP_INSTALL] {
        let file = rig.release.join(half);
        let clean = lint(&file);
        assert!(clean.status.success(), "{half}: {}", text(&clean));
        let bytes = std::fs::read(&file).unwrap();
        assert!(bytes.starts_with(b"#!/bin/sh\n"), "{half}");
        assert_ne!(&bytes[..4], b"\x7fELF", "{half}");
    }
}

/// The guide's own install command, with its placeholder filled in.
fn documented_install(worker: &str) -> String {
    let guide = std::fs::read_to_string(repo().join("docs/operating.md")).unwrap();
    let line = guide
        .lines()
        .find(|l| l.contains("cockpit-spira-install") && l.starts_with("w="))
        .expect("docs/operating.md gives no install command");
    line.replace("WORKER", worker)
}

// covers: UC-operator-launchers-17
#[test_id(tfx337a)]
#[test]
fn the_documented_install_step_installs_the_workers_laptop_half_and_records_the_worker() {
    let rig = LaptopRig::new();
    let path = format!("{}:{}", rig.dir.join("stubs").display(), sys_path());
    let install = |worker: &str| {
        Command::new(on_test_path("dash"))
            .env_cleared()
            .env("HOME", rig.home())
            .env("PATH", &path)
            .args(["-c", &documented_install(worker)])
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let installed = rig.home().join(".local/bin/cockpit-spira");

    for worker in ["first-worker", "second-worker"] {
        std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
        std::fs::write(&installed, "an older copy").unwrap();
        let run = install(worker);
        assert_eq!(run.status.code(), Some(0), "{}", text(&run));
        let said = String::from_utf8_lossy(&run.stdout);
        assert!(
            said.contains(&installed.display().to_string()) && said.contains(worker),
            "{said}"
        );
        assert_eq!(
            std::fs::read(&installed).unwrap(),
            std::fs::read(repo().join(LAPTOP_HALF)).unwrap()
        );
        let run = Command::new(&installed)
            .env_cleared()
            .env("HOME", rig.home())
            .env("PATH", &path)
            .arg("status")
            .output()
            .unwrap();
        assert_eq!(text(&run), "cockpit-remote status\n");
        assert_eq!(
            rig.ssh_calls().last(),
            Some(&dials(worker, "status")),
            "the recorded worker is the one dialled"
        );
    }

    let overridden = Command::new(on_test_path("dash"))
        .env_cleared()
        .env("HOME", rig.home())
        .env("PATH", &path)
        .env("COCKPIT_HOST", "env-worker")
        .args(["-c", &documented_install("second-worker")])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&overridden.stdout).into_owned();
    assert!(
        said.contains("COCKPIT_HOST") && said.contains("opens the cockpit on env-worker"),
        "{said}"
    );

    std::fs::remove_file(rig.release.join(LAPTOP_HALF)).unwrap();
    let before = std::fs::read(&installed).unwrap();
    let failed = install("third-worker");
    assert_eq!(failed.status.code(), Some(1), "{}", text(&failed));
    assert!(text(&failed).contains("spira-install"), "{}", text(&failed));
    assert_eq!(std::fs::read(&installed).unwrap(), before);
    assert_eq!(
        std::fs::read_to_string(rig.home().join(".config/cockpit-spira/worker")).unwrap(),
        "second-worker\n"
    );
}
