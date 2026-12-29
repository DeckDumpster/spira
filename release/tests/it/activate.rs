// The built `release` run as a real child: its exit status and `activating`'s answer while
// another activation runs, and `release activate` while `<queue dir>/<repo>/lock.activate` is held
// the way each of its callers holds it: the landing path and the child redrive from an open file in their
// own process, the own-unit redrive from a shell's fd 9 the child inherits. A real process
// because what is under test is which lock the built binary takes: an in-process call cannot
// inherit a descriptor, nor show what `main` locks.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use testkit::ClearedEnv as _;

use release::manifest::Manifest;
use testkit::TempDir;
use unit_run::dbus::{decode, encode_empty_return, encode_signal, message_len, unit_object_path};
use unit_run::fakebus::{array, entry, pad, reply, str_};

const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const UNITS: [&str; 2] = ["spira-tool-prod.service", "spira-other-prod.service"];

/// An install holding release `SHA`, both units installed and up.
struct Install {
    dir: TempDir,
    bus: PathBuf,
    sha: String,
    late: Arc<Late>,
}

/// A reply the bus holds back: the one that opens the read before `unit`'s restart.
#[derive(Default)]
struct Late {
    unit: OnceLock<&'static str>,
    loads: AtomicUsize,
}

impl Install {
    fn new() -> Install {
        Install::of(TempDir::new("activate-child"), SHA)
    }

    fn of(dir: TempDir, sha: &str) -> Install {
        for d in ["home", "run", "units", "repo", "queue/spira"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        let repo_spira = testkit::manifest_dir().join("../spira");
        let rel = dir.join("releases").join(sha);
        for d in ["bin", "systemd", "spira"] {
            std::fs::create_dir_all(rel.join(d)).unwrap();
        }
        for registry in ["conf.d", "conf.toml.d"] {
            std::os::unix::fs::symlink(repo_spira.join(registry), rel.join("spira").join(registry))
                .unwrap();
        }
        for unit in UNITS {
            let template = unit.replace("-prod", "");
            std::fs::write(
                rel.join("systemd").join(template),
                "[Service]\nType=simple\nExecStart=@SPIRA_RUN@/serve\n",
            )
            .unwrap();
            std::fs::write(dir.join("units").join(unit), "[Service]\nType=simple\n").unwrap();
        }
        testkit::write_exe(rel.join("bin/spira-config"), "#!/bin/sh\nexit 0\n");
        testkit::write_exe(
            rel.join("bin/spira-lc"),
            "#!/bin/sh\ncase \"$1\" in list) echo '[]' ;; *) echo ok ;; esac\n",
        );
        std::fs::copy(
            repo_spira.join("testlib/complete.toml"),
            dir.join("base.toml"),
        )
        .unwrap();

        testkit::write_exe(
            rel.join("bin/unit-ensure"),
            &format!(
                "#!/bin/sh\necho \"$*\" >> {}/ensured\n",
                dir.path().display()
            ),
        );
        testkit::write_exe(
            dir.join("systemctl"),
            &format!(
                "#!/bin/sh\nshift\ncase \"$1\" in\ndaemon-reload) [ ! -e {0}/late-reset ] || sleep {2} ;;\nreset-failed) [ \"$2\" != \"$(cat {0}/late-reset 2>/dev/null)\" ] || sleep {2} ;;\nrestart) echo \"$2\" >> {0}/restarts\n[ ! -e {0}/again/$2.json ] || mv {0}/again/$2.json \"{1}\" ;;\nesac\n",
                dir.path().display(),
                live_units(&dir).display(),
                LATE.as_secs(),
            ),
        );
        std::fs::write(
            dir.join("override.toml"),
            format!(
                "[spira]\nreleases = \"{d}/releases\"\nrun = \"{d}/run\"\ninstance = \"prod\"\ntailscale = false\ndeploy_adapter = \"\"\nunits = \"scripted\"\n",
                d = dir.path().display()
            ),
        )
        .unwrap();
        let bus = dir.join("bus");
        let late = Arc::new(Late::default());
        serve_user_manager(UnixListener::bind(&bus).unwrap(), late.clone());
        #[cfg(target_os = "macos")]
        plant_live_units(&dir);
        let sha = sha.to_string();
        let install = Install {
            dir,
            bus,
            sha,
            late,
        };
        install.seal();
        install
    }

    /// Writes the release's MANIFEST over its files as they stand.
    fn seal(&self) {
        let rel = self.dir.join("releases").join(&self.sha);
        let _ = std::fs::remove_file(rel.join("MANIFEST"));
        let manifest = Manifest {
            commit: self.sha.clone(),
            built: None,
            repo: None,
            entries: Manifest::scan(&rel).unwrap(),
        };
        std::fs::write(rel.join("MANIFEST"), manifest.render()).unwrap();
    }

    fn lock_path(&self) -> PathBuf {
        self.dir.join("queue/spira/lock.activate")
    }

    fn lock_file(&self) -> File {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.lock_path())
            .unwrap()
    }

    /// `command` with the fixture's environment and no other but `PATH`.
    fn isolated(&self, mut command: Command) -> Command {
        command
            .env_cleared()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.dir.join("home"))
            .env("SPIRA_UNIT_DIR", self.dir.join("units"))
            .env("SPIRA_UNITS", "scripted")
            .env("SPIRA_RELEASE", self.dir.join("releases").join(&self.sha))
            .env("SPIRA_SYSTEMCTL", self.dir.join("systemctl"))
            .env(
                "SPIRA_TOML",
                format!(
                    "{}:{}",
                    self.dir.join("base.toml").display(),
                    self.dir.join("override.toml").display()
                ),
            )
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}", self.bus.display()),
            );
        command
    }

    fn activate_argv(&self) -> Vec<std::ffi::OsString> {
        let repo = self.dir.join("repo");
        [
            testkit::bin_exe("release").into_os_string(),
            "activate".into(),
            SHA.into(),
            "--repo".into(),
            repo.into_os_string(),
            "--settle".into(),
            "0".into(),
        ]
        .into()
    }

    fn activate(&self) -> Output {
        let argv = self.activate_argv();
        let mut command = Command::new(&argv[0]);
        command.args(&argv[1..]);
        self.isolated(command).output().unwrap()
    }

    fn release(&self, args: &[&str]) -> Output {
        let mut command = Command::new(testkit::bin_exe("release"));
        command.args(args);
        self.isolated(command).output().unwrap()
    }

    fn assert_activated(&self, out: Output) {
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{}: {said}", out.status);
        let restarts = std::fs::read_to_string(self.dir.join("restarts"))
            .unwrap_or_else(|e| panic!("no restarts ({e}): {said}"));
        for unit in UNITS {
            assert!(restarts.lines().any(|l| l == unit), "{restarts}: {said}");
        }
        let state = self.dir.join("run/release");
        let record = release::machine::load(&state, &self.sha).unwrap().unwrap();
        assert_eq!(
            record.state(),
            Some(release::machine::ReleaseState::Activated)
        );
    }
}

#[test_id(tyrtrrq)]
#[test]
fn activate_and_rollback_beside_a_running_activation_exit_75_and_activating_names_it() {
    let install = Install::new();
    let state = install.dir.join("run/release");
    let _running = release::waiting::begin_run(&state, SHA).unwrap();

    for argv in [vec!["activate", SHA], vec!["rollback"]] {
        let out = install.release(&argv);
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(75), "{argv:?}: {said}");
        assert!(said.contains(SHA), "{said}");
        assert!(said.contains("run `release activating`"), "{said}");
    }
    assert!(!install.dir.join("restarts").exists());
    assert_eq!(release::machine::load(&state, SHA).unwrap(), None);

    let out = install.release(&["activating"]);
    let answered: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(answered["sha"], SHA);
}

/// Gives the release a registry key no layer holds and a delta, in `file`, setting it to `value`.
fn declare_new_key(install: &Install, file: &str, value: &str) {
    let rel = install.dir.join("releases").join(&install.sha);
    let conf_d = rel.join("spira/conf.d");
    let shipped = std::fs::read_link(&conf_d).unwrap();
    std::fs::remove_file(&conf_d).unwrap();
    std::fs::create_dir(&conf_d).unwrap();
    for f in std::fs::read_dir(shipped).unwrap() {
        let f = f.unwrap();
        if f.path().is_file() {
            std::fs::copy(f.path(), conf_d.join(f.file_name())).unwrap();
        }
    }
    std::fs::write(
        conf_d.join("SPIRA_ZZ_NEW_URL"),
        "TYPE=string\nGROUP=metrics\nDOC=d\nSCHEMA=No default.\nDEFAULT<<'SPIRA_CONF_DEFAULT_EOF'\n    # NO DEFAULT.\nSPIRA_CONF_DEFAULT_EOF\n",
    )
    .unwrap();
    let delta = rel.join("spira").join(file);
    std::fs::create_dir_all(delta.parent().unwrap()).unwrap();
    std::fs::write(delta, format!("[spira]\nzz_new_url = \"{value}\"\n")).unwrap();
    install.seal();
}

fn assert_key_is_live(install: &Install, value: &str) {
    let live = std::fs::read_to_string(install.dir.join("base.toml")).unwrap();
    let live: toml::Value = live.parse().unwrap();
    assert_eq!(live["spira"]["zz_new_url"].as_str(), Some(value));
}

/// Activates a release whose registry declares a key no layer holds.
fn a_new_delta_key_is_written_before_anything_reads_without_it(file: &str, value: &str) {
    let install = Install::new();
    declare_new_key(&install, file, value);

    let out = install.activate();

    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(!said.contains("is not declared"), "{said}");
    install.assert_activated(out);
    assert_key_is_live(&install, value);
}

const RESOLVE_FAILURES: &str = "spira_config_resolve_failures";

/// A verify then an activate of a release adding a required key, with the real `spira-config`
/// as the release's own, while an older release is `current` and the config is production's.
#[test_id(t7k5j04)]
#[test]
fn verifying_then_activating_a_release_that_adds_a_key_counts_no_resolve_failure() {
    let install = Install::new();
    declare_new_key(&install, "config-delta.d/x.toml", "http://fixture.invalid");
    let rel = install.dir.join("releases").join(&install.sha);
    std::fs::remove_file(rel.join("bin/spira-config")).unwrap();
    std::fs::remove_file(rel.join("bin/spira-lc")).unwrap();
    std::fs::copy(
        testkit::bin_exe("spira-config"),
        rel.join("bin/spira-config"),
    )
    .unwrap();
    std::fs::copy(testkit::bin_exe("spira-lc"), rel.join("bin/spira-lc")).unwrap();
    std::fs::write(rel.join("spira/deps.toml"), "").unwrap();
    testkit::write_exe(rel.join("spira/pre-activate.sh"), "#!/bin/sh\nexit 0\n");
    install.seal();
    release::fsutil::set_readonly(&rel).unwrap();
    struct Writable(PathBuf);
    impl Drop for Writable {
        fn drop(&mut self) {
            release::fsutil::make_writable(&self.0);
        }
    }
    let _writable = Writable(install.dir.join("releases"));
    let older = install.dir.join("releases/older");
    std::fs::create_dir_all(older.join("bin")).unwrap();
    std::os::unix::fs::symlink(&older, install.dir.join("releases/current")).unwrap();
    let xdg = install.dir.join("xdg");
    std::fs::create_dir_all(xdg.join("systemd/user")).unwrap();
    for unit in UNITS {
        let own = xdg.join("systemd/user").join(unit);
        std::os::unix::fs::symlink(install.dir.join("units").join(unit), own).unwrap();
    }
    let spec = format!(
        "{}:{}",
        install.dir.join("base.toml").display(),
        install.dir.join("override.toml").display()
    );
    std::fs::write(
        xdg.join("systemd/user/spira-runtime-prod.service"),
        format!(
            "[Service]\nEnvironment=SPIRA_TOML={spec}\nExecStart=rel/bin/spira-runtime serve\n"
        ),
    )
    .unwrap();
    let sink = testkit::otlp::Sink::start();
    let run = |args: &[&str]| {
        let mut command = Command::new(testkit::bin_exe("release"));
        command.args(args);
        let mut command = install.isolated(command);
        command
            .env("XDG_CONFIG_HOME", &xdg)
            .env("SPIRA_REPO", &rel)
            .env("SPIRA_METRICS_ENDPOINT", &sink.addr);
        command.output().unwrap()
    };

    let verified = run(&["verify", SHA]);
    let said = String::from_utf8_lossy(&verified.stderr);
    assert!(verified.status.success(), "{said}");
    release::fsutil::make_writable(&rel);
    testkit::write_exe(
        rel.join("bin/spira-lc"),
        "#!/bin/sh\ncase \"$1\" in list) echo '[]' ;; *) echo ok ;; esac\n",
    );
    install.seal();
    release::fsutil::set_readonly(&rel).unwrap();
    let activated = run(&["activate", SHA, "--settle", "0"]);
    let said = String::from_utf8_lossy(&activated.stderr);
    assert!(activated.status.success(), "{said}");

    let pushed = sink.expect(
        &["spira_component_invocations"],
        std::time::Duration::from_secs(30),
    );
    assert!(!pushed.contains(RESOLVE_FAILURES), "{pushed}");
    assert_key_is_live(&install, "http://fixture.invalid");
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "user.name=t", "-c", "user.email=t@fixture.invalid"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test_id(tzuc3c6)]
#[test]
fn an_empty_new_key_from_the_base_delta_is_written_before_it_is_needed() {
    a_new_delta_key_is_written_before_anything_reads_without_it("config-delta.toml", "");
}

#[test_id(t98xz9m)]
#[test]
fn an_empty_new_key_from_a_delta_fragment_is_written_before_it_is_needed() {
    a_new_delta_key_is_written_before_anything_reads_without_it("config-delta.d/x.toml", "");
}

#[test_id(tk5lbr1)]
#[test]
fn a_non_empty_new_key_is_written_before_it_is_needed() {
    a_new_delta_key_is_written_before_anything_reads_without_it(
        "config-delta.d/x.toml",
        "http://fixture.invalid",
    );
}

/// With no `--repo` the checkout comes from the repo registry, and a standing hotfix is checked there.
#[test_id(taxj6w2)]
#[test]
fn a_checkout_named_only_by_the_registry_is_found_while_a_delta_key_is_still_unwritten() {
    let dir = TempDir::new("activate-child");
    let repo = dir.join("checkout");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(
        &repo,
        &["commit", "-q", "--allow-empty", "-m", "the hotfix"],
    );
    let sha = git(&repo, &["rev-parse", "HEAD"]);
    let install = Install::of(dir, &sha);
    let mut doc = spira_config::load(&install.dir.join("base.toml")).unwrap();
    doc.repo.get_mut("spira").unwrap().path = repo.display().to_string();
    let map = spira_config::repos::map_path_at(install.dir.path());
    std::fs::write(&map, spira_config::repos::render_map(&doc)).unwrap();
    let mut layer = std::fs::OpenOptions::new()
        .append(true)
        .open(install.dir.join("override.toml"))
        .unwrap();
    writeln!(layer, "repo_map = \"{}\"", map.display()).unwrap();
    let state = install.dir.join("run/release");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(
        state.join("hotfix"),
        format!("sha {sha}\nreason r\nat 2000-01-01T00:00:00Z\n"),
    )
    .unwrap();
    declare_new_key(&install, "config-delta.d/x.toml", "");

    let out = install.release(&["activate", &sha, "--landed-ref", "main", "--settle", "0"]);

    install.assert_activated(out);
    assert_key_is_live(&install, "");
}

/// The hold must be one a second locker is refused by, or the case proves nothing.
fn assert_held(path: &Path) {
    let other = File::open(path).unwrap();
    assert!(other.try_lock().is_err(), "{} is not held", path.display());
}

#[test_id(tis51j5)]
#[test]
fn an_activation_under_the_landing_paths_hold_of_lock_activate_succeeds() {
    let install = Install::new();
    let lock = install.lock_file();
    // SAFETY: flock on a descriptor this test owns.
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
    assert_held(&install.lock_path());
    install.assert_activated(install.activate());
}

#[test_id(to3zpiy)]
#[test]
fn an_activation_under_the_child_redrives_hold_of_lock_activate_succeeds() {
    let install = Install::new();
    let lock = install.lock_file();
    lock.try_lock().unwrap();
    assert_held(&install.lock_path());
    install.assert_activated(install.activate());
}

#[test_id(t83hkef)]
#[test]
fn an_activation_inheriting_the_own_unit_redrives_locked_fd_succeeds() {
    let install = Install::new();
    let lock = install.lock_path();
    let mut command = Command::new("sh");
    command
        .arg("-c")
        // `flock -n 8` on a second open proves fd 9 holds it, in the same shell the child has.
        .arg(r#"exec 9>>"$1"; flock -n 9 || exit 90; (exec 8>>"$1"; flock -n 8) && exit 91; shift; exec "$@""#)
        .arg("activate-retry")
        .arg(&lock)
        .args(install.activate_argv());
    let out = install.isolated(command).output().unwrap();
    install.assert_activated(out);
}

/// Longer than the reply limit a bus connection has unless it asks for more.
const LATE: Duration = Duration::from_secs(6);

#[test_id(tq7m2xd)]
#[test]
fn an_activation_waits_for_a_late_read_before_a_restart_and_restarts_each_unit_once() {
    let install = Install::new();
    install.late.unit.set(UNITS[0]).unwrap();

    let out = install.activate();

    assert!(install.late.loads.load(SeqCst) >= 2, "no reply was held");
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    let waiting = format!("no answer yet to the invocation of {}", UNITS[0]);
    assert!(said.contains(&waiting), "{said}");
    install.assert_activated(out);
    assert_restarted_once_each(&install);
}

#[test_id(tk3w9fa)]
#[test]
fn an_activation_waits_for_a_late_reload_and_reset_and_restarts_each_unit_once() {
    let install = Install::new();
    std::fs::write(install.dir.join("late-reset"), UNITS[0]).unwrap();

    let out = install.activate();

    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    for call in ["daemon-reload", "reset-failed"] {
        let waiting = format!("no answer yet to `systemctl {call}");
        assert!(said.contains(&waiting), "{said}");
    }
    install.assert_activated(out);
    assert_restarted_once_each(&install);
    let ensured = std::fs::read_to_string(install.dir.join("ensured")).unwrap();
    assert_eq!(ensured, "--retire --wait-for-systemd\n");
}

fn assert_restarted_once_each(install: &Install) {
    let restarts = std::fs::read_to_string(install.dir.join("restarts")).unwrap();
    let mut restarted: Vec<&str> = restarts.lines().collect();
    restarted.sort_unstable();
    let mut each_once = UNITS.to_vec();
    each_once.sort_unstable();
    assert_eq!(restarted, each_once);
}

/// Enough of the user manager's bus for `release` to watch a restart: every unit is `active`, and
/// reading one is followed by the signal that a new invocation of it is up.
/// Where a Mac's units say they run, in this install's home.
fn live_units(dir: &Path) -> PathBuf {
    dir.join("home/Library/Application Support/spira/units/live")
}

/// What the message bus answers on Linux, where a Mac's reader looks: both units up under this
/// process, and beside them the run each has once it is restarted.
#[cfg(target_os = "macos")]
fn plant_live_units(dir: &Path) {
    use spira_provider_sdk::process;
    let config = dir.join("home/.config/systemd");
    std::fs::create_dir_all(&config).unwrap();
    std::os::unix::fs::symlink(dir.join("units"), config.join("user")).unwrap();
    let own = std::process::id();
    let start = process::info(own).unwrap().start;
    for (at, run) in [(live_units(dir), 1), (dir.join("again"), 2)] {
        std::fs::create_dir_all(&at).unwrap();
        for unit in UNITS {
            let record = serde_json::json!({
                "name": unit, "invocation": format!("{unit}-{run}"), "started_ms": run,
                "supervisor": {"pid": own, "start": start}, "boot": process::boot_id(),
                "coalition": 0, "main": null, "phase": "Up", "since_ms": run,
                "installed": true, "restarts": 0, "next_ms": null, "last_ms": null,
            });
            std::fs::write(at.join(format!("{unit}.json")), record.to_string()).unwrap();
        }
    }
}

fn serve_user_manager(listener: UnixListener, late: Arc<Late>) {
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let late = late.clone();
            std::thread::spawn(move || answer(stream, &late));
        }
    });
}

fn answer(mut s: UnixStream, late: &Late) {
    let mut line = Vec::new();
    let mut b = [0u8; 1];
    while !line.ends_with(b"\r\n") {
        s.read_exact(&mut b).unwrap();
        line.push(b[0]);
    }
    s.write_all(b"OK 0123456789abcdef\r\n").unwrap();
    let mut begin = [0u8; 7];
    s.read_exact(&mut begin).unwrap();
    let mut serial = 0;
    loop {
        let mut head = [0u8; 16];
        if s.read_exact(&mut head).is_err() {
            return;
        }
        let total = message_len(&head).unwrap().unwrap();
        let mut rest = vec![0u8; total - 16];
        s.read_exact(&mut rest).unwrap();
        let call = decode(&[head.to_vec(), rest].concat()).unwrap();
        serial += 1;
        let arg = call.body.first().and_then(|v| v.as_str()).unwrap_or("");
        let out = match call.member.as_deref() {
            Some("LoadUnit") => {
                // The first load of a unit reads its state; the second is the read before its restart.
                if late.unit.get() == Some(&arg) && late.loads.fetch_add(1, SeqCst) == 1 {
                    std::thread::sleep(LATE);
                }
                let mut body = Vec::new();
                str_(&mut body, &unit_object_path(arg));
                reply(serial, call.serial, "o", &body)
            }
            Some("GetAll") if arg.ends_with(".Unit") => {
                let mut running = Vec::new();
                unit_properties(&mut running, 1);
                let mut out = reply(serial, call.serial, "a{sv}", &running);
                let mut body = Vec::new();
                str_(&mut body, arg);
                unit_properties(&mut body, 2);
                array(&mut body, 4, |_| {});
                serial += 1;
                out.extend(encode_signal(
                    serial,
                    call.path.as_deref().unwrap(),
                    "org.freedesktop.DBus.Properties",
                    "PropertiesChanged",
                    "sa{sv}as",
                    &body,
                ));
                out
            }
            Some("GetAll") => {
                let mut body = Vec::new();
                array(&mut body, 8, |b| {
                    entry(b, "Result", "s", |b| str_(b, "success"));
                    entry(b, "Type", "s", |b| str_(b, "simple"));
                    entry(b, "TimeoutStopUSec", "t", |b| {
                        pad(b, 8);
                        b.extend(5_000_000u64.to_le_bytes());
                    });
                });
                reply(serial, call.serial, "a{sv}", &body)
            }
            _ => encode_empty_return(serial, call.serial),
        };
        if s.write_all(&out).is_err() {
            return;
        }
    }
}

/// Appends the unit's `a{sv}`: `active`, in the invocation numbered `invocation`.
fn unit_properties(body: &mut Vec<u8>, invocation: u8) {
    array(body, 8, |b| {
        entry(b, "ActiveState", "s", |b| str_(b, "active"));
        entry(b, "InvocationID", "ay", |b| {
            array(b, 1, |b| b.extend([invocation; 16]))
        });
    });
}
