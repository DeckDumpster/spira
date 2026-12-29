//! A real rootless Docker daemon. A test that needs one is gated
//! `#[cfg(feature = "docker-rootless")]`, which only a round's run enables, and takes it from
//! [`need`]; with no such daemon it faults, never skips.

use round_vm::host::{reply, Client};
use spira_config::bounded::{bounded_for, Bounded, EXIT_DEADLINE};
use spira_config::container_backend::{Backend, BACKEND_KEY, CLIENT_ENV, DOCKER_HOST_KEY};
use std::process::{Command, Output};
use std::sync::OnceLock;

const NEED: &str = "docker-rootless";

/// The longest one call may wait on the daemon: under the 120 s of its own a test has, so a
/// daemon that stops answering is named by the call and not by the runner's timeout.
const CALL_SECS: &str = "60";

#[derive(Debug)]
pub struct Daemon {
    pub endpoint: String,
    /// No other client uses the daemon while this lives.
    _held: Option<Held>,
    call_secs: &'static str,
    stuck: OnceLock<String>,
}

/// A shell that holds the daemon's lock until its stdin closes.
#[derive(Debug)]
struct Held(std::process::Child);

impl Held {
    #[cfg_attr(not(feature = "docker-rootless"), allow(dead_code))]
    fn take(endpoint: &str, said_to: std::process::Stdio) -> Held {
        let script = concat!(
            spira_config::test_daemon_lock_fns!(),
            "test_daemon_lock \"$1\" 'a docker-rootless test' ",
            spira_config::test_daemon_wait_secs!(),
            " || exit\necho held\nread -r _\ntest_daemon_unlock\n"
        );
        let mut child = Command::new("bash")
            .args(["-c", script, "test-daemon-lock", endpoint])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(said_to)
            .spawn()
            .unwrap();
        let mut said = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(child.stdout.take().unwrap()),
            &mut said,
        )
        .unwrap();
        assert_eq!(said, "held\n", "FAULT: need {NEED}: {endpoint} is not ours");
        Held(child)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.wait();
    }
}

impl Daemon {
    /// `docker -H <endpoint>`, with the client's own daemon selectors removed.
    #[cfg_attr(not(feature = "docker-rootless"), allow(dead_code))]
    pub fn command(&self) -> Command {
        let mut c = Command::new("docker");
        for k in CLIENT_ENV {
            c.env_remove(k);
        }
        c.args(["-H", &self.endpoint]);
        c
    }

    /// A program that waits on this daemon, for [`Daemon::answer`] to run.
    pub fn bounded(&self, program: impl AsRef<std::ffi::OsStr>) -> Bounded {
        bounded_for(program, self.call_secs)
    }

    /// Once one call has missed the deadline the daemon is not asked again, so a teardown that
    /// follows costs nothing. An unwinding test is only told: a second panic would abort.
    pub fn answer(&self, mut call: Bounded) -> Output {
        let asked = std::iter::once(call.get_program())
            .chain(call.get_args())
            .map(|a| a.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ");
        let line = match self.stuck.get() {
            Some(first) => format!("`{asked}` was not run: {first}"),
            None => {
                let out = call.output().unwrap();
                if out.status.code() != Some(EXIT_DEADLINE) {
                    return out;
                }
                let line = format!(
                    "FAULT: need {NEED}: docker at {} stopped answering: `{asked}` was killed \
                     at its {}s deadline",
                    self.endpoint, self.call_secs
                );
                self.stuck.get_or_init(|| line).clone()
            }
        };
        if std::thread::panicking() {
            eprintln!("{line}");
            return reply(EXIT_DEADLINE, "", &line);
        }
        panic!("{line}");
    }

    #[cfg_attr(not(feature = "docker-rootless"), allow(dead_code))]
    pub fn docker(&self, args: &[&str]) -> Output {
        let mut c = self.bounded("docker");
        for k in CLIENT_ENV {
            c.env_remove(k);
        }
        c.args(["-H", &self.endpoint]).args(args);
        self.answer(c)
    }
}

/// The rootless daemon the two declared values name, or the line the test faults with.
pub fn find(
    backend: &str,
    docker_host: &str,
    client: impl FnOnce(&Backend) -> Client,
) -> Result<Daemon, String> {
    let fault = |cause: String| format!("FAULT: need {NEED}: {cause}");
    let at = if docker_host.is_empty() {
        "(unset)"
    } else {
        docker_host
    };
    let declared =
        Backend::parse(backend, docker_host).map_err(|e| fault(format!("docker at {at}: {e}")))?;
    let Backend::Docker { endpoint } = &declared else {
        return Err(fault(format!(
            "docker at {at}: {BACKEND_KEY} is podman, not docker"
        )));
    };
    let scratch = testkit::TempDir::new("docker-client-config");
    client(&declared).fit(scratch.path()).map_err(fault)?;
    Ok(Daemon {
        endpoint: endpoint.clone(),
        _held: None,
        call_secs: CALL_SECS,
        stuck: OnceLock::new(),
    })
}

/// [`find`], holding the daemon from before its first call.
fn claim(
    backend: &str,
    docker_host: &str,
    client: impl FnOnce(&Backend) -> Client,
    said_to: std::process::Stdio,
) -> Result<Daemon, String> {
    let held = Held::take(docker_host, said_to);
    let mut daemon = find(backend, docker_host, client)?;
    daemon._held = Some(held);
    Ok(daemon)
}

#[cfg_attr(not(feature = "docker-rootless"), allow(dead_code))]
pub fn need() -> Daemon {
    let var = |k| std::env::var(k).unwrap_or_default();
    claim(
        &var(BACKEND_KEY),
        &var(DOCKER_HOST_KEY),
        Client::of,
        std::process::Stdio::inherit(),
    )
    .unwrap_or_else(|line| panic!("{line}"))
}

#[cfg(feature = "docker-rootless")]
#[test_id(tgb89b8)]
#[test]
fn the_daemon_the_round_provides_is_rootless() {
    let _env = testkit::env_read();
    let daemon = need();
    let info = daemon.docker(&["info", "--format", "{{json .SecurityOptions}}"]);
    let options = String::from_utf8_lossy(&info.stdout);
    assert!(options.contains("name=rootless"), "{options} {info:?}");
}

/// What `info` says about the quota is not evidence: this reads what the container got.
#[cfg(feature = "docker-rootless")]
#[test_id(t0blprq)]
#[test]
fn a_container_started_with_cpus_gets_that_quota() {
    use check_containers::{done, image, run_name, Shared, Tag};
    let _env = testkit::env_read();
    let daemon = need();
    let run = run_name();
    let shared = Shared::new(&run);
    let tag = Tag(&daemon, format!("localhost/{run}"));
    let image = image(&daemon, &shared.0, &tag.1);
    let cpu_max = format!("{}/cpu.max", system_paths::SYS_FS_CGROUP);
    let quota = done(
        &daemon,
        &[
            "run",
            "--rm",
            "--network",
            "none",
            "--cpus",
            "2",
            &image,
            "cat",
            &cpu_max,
        ],
    );
    assert_eq!(quota, "200000 100000");
}

const ENDPOINT: &str = "unix:///nonexistent/rootless/docker.sock";

fn answering(code: i32, stdout: &'static str) -> impl FnOnce(&Backend) -> Client {
    move |backend| {
        Client::scripted(
            backend,
            std::sync::Arc::new(move |_| Ok(reply(code, stdout, "connection refused"))),
        )
    }
}

#[test_id(t7gjr2d)]
#[test]
fn a_missing_or_rootful_daemon_faults_naming_the_need_the_endpoint_and_the_cause() {
    let rootless = r#"["name=rootless"]"#;
    let rootful = r#"["name=seccomp,profile=builtin"]"#;
    for (line, cause) in [
        (
            find("", "", answering(0, rootless)),
            "SPIRA_CONTAINER_BACKEND",
        ),
        (find("podman", "", answering(0, rootless)), "is podman"),
        (
            find("docker", "", answering(0, rootless)),
            "SPIRA_DOCKER_HOST is not set",
        ),
        (
            find("docker", ENDPOINT, answering(1, "")),
            "does not answer",
        ),
        (
            find("docker", ENDPOINT, answering(0, rootful)),
            "not rootless",
        ),
    ] {
        let line = line.unwrap_err();
        assert!(line.starts_with("FAULT: need docker-rootless: "), "{line}");
        assert!(
            line.contains("docker at ") && line.contains(cause),
            "{line}"
        );
    }
    let line = find("docker", ENDPOINT, answering(0, rootful)).unwrap_err();
    assert!(line.contains(ENDPOINT), "{line}");
    let found = find("docker", ENDPOINT, answering(0, rootless)).unwrap();
    assert_eq!(found.endpoint, ENDPOINT);
}

#[test_id(tvjhrvy)]
#[test]
fn the_real_probe_of_an_endpoint_with_no_daemon_faults_rather_than_passing() {
    let _env = testkit::env_read();
    let line = find("docker", ENDPOINT, Client::of).unwrap_err();
    assert!(line.contains(NEED) && line.contains(ENDPOINT), "{line}");
}

#[test_id(tpds0ku)]
#[test]
fn a_test_claiming_the_daemon_makes_no_call_until_its_holder_lets_go() {
    use std::io::{BufRead, Read};
    use std::sync::atomic::{AtomicBool, Ordering};
    let _env = testkit::env_read();
    let dir = testkit::TempDir::new("claim-daemon");
    let sock = dir.mkdir("sock");
    let endpoint = format!("unix://{}/spira-test-docker.sock", sock.display());
    let holder = std::fs::File::open(&sock).unwrap();
    holder.lock().unwrap();
    let called = std::sync::Arc::new(AtomicBool::new(false));
    let (said, says) = std::io::pipe().unwrap();

    std::thread::scope(|s| {
        let flag = called.clone();
        let endpoint = &endpoint;
        let claimed = s.spawn(move || {
            claim(
                "docker",
                endpoint,
                move |backend| {
                    flag.store(true, Ordering::SeqCst);
                    answering(0, r#"["name=rootless"]"#)(backend)
                },
                says.into(),
            )
        });
        let mut lines = std::io::BufReader::new(said);
        let mut line = String::new();
        lines.read_line(&mut line).unwrap();
        let early = called.load(Ordering::SeqCst);
        holder.unlock().unwrap();
        let daemon = claimed.join().unwrap().unwrap();
        assert!(line.contains("waiting for") && !early, "{line}");
        assert!(holder.try_lock().is_err(), "the claim does not hold it");
        drop(daemon);
        lines.read_to_string(&mut line).unwrap();
        holder.try_lock().unwrap();
    });
}

/// A daemon busy with container work answers `info` later than an ordinary call is given.
#[test_id(t92gsoj)]
#[test]
fn a_live_rootless_daemon_slower_than_the_call_deadline_is_fit() {
    let _env = testkit::env_read();
    let dir = testkit::TempDir::new("slow-daemon");
    let docker = dir.path().join("docker");
    let call_deadline: u64 = spira_config::bounded::CALL_TIMEOUT_SECS.parse().unwrap();
    testkit::write_exe(
        &docker,
        &format!(
            "#!/bin/sh\nsleep {}\necho '[name=rootless]'\n",
            call_deadline + 1
        ),
    );
    let backend = Backend::parse("docker", ENDPOINT).unwrap();
    let client = Client::at(&backend, docker.to_str().unwrap());
    assert_eq!(client.fit(dir.path()), Ok(()));
}

#[test_id(tvx6n78)]
#[test]
fn a_daemon_that_accepts_and_never_answers_faults_at_the_probe_deadline() {
    let _env = testkit::env_read();
    let dir = testkit::TempDir::new("hung-daemon");
    let docker = dir.path().join("docker");
    testkit::write_exe(&docker, "#!/bin/sh\nexec sleep 600\n");
    let backend = Backend::parse("docker", ENDPOINT).unwrap();
    let client = Client::at(&backend, docker.to_str().unwrap()).fit_within("0.2");
    let line = client.fit(dir.path()).unwrap_err();
    assert!(line.contains("does not answer"), "{line}");
    let client = Client::at(&backend, docker.to_str().unwrap())
        .within(std::time::Duration::from_millis(200));
    let line = client.holds(dir.path(), "image").unwrap_err();
    assert!(line.contains("does not answer"), "{line}");
}

/// A daemon on a socket that accepts every connection and answers none.
fn silent_daemon(dir: &std::path::Path) -> Daemon {
    let socket = dir.join("docker.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for connection in listener.incoming() {
            held.push(connection);
        }
    });
    Daemon {
        endpoint: format!("unix://{}", socket.display()),
        _held: None,
        call_secs: "1",
        stuck: OnceLock::new(),
    }
}

fn panic_words(body: impl FnOnce()) -> String {
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)).unwrap_err();
    let formatted = unwound.downcast_ref::<String>().cloned();
    formatted.unwrap_or_else(|| unwound.downcast_ref::<&str>().unwrap().to_string())
}

#[test_id(t4prbfm)]
#[test]
fn a_call_on_a_silent_daemon_fails_naming_both_and_the_teardown_after_it_asks_nothing() {
    struct Teardown<'a>(&'a Daemon);
    impl Drop for Teardown<'_> {
        fn drop(&mut self) {
            assert_eq!(
                self.0.docker(&["rmi", "i"]).status.code(),
                Some(EXIT_DEADLINE)
            );
        }
    }
    let _env = testkit::env_read();
    let dir = testkit::TempDir::new("silent");
    let daemon = silent_daemon(dir.path());
    let line = panic_words(|| {
        let _teardown = Teardown(&daemon);
        daemon.docker(&["rm", "--force", "c"]);
    });
    assert!(line.contains(&daemon.endpoint), "{line}");
    assert!(line.contains("rm --force c` was killed"), "{line}");
    let again = panic_words(|| {
        daemon.docker(&["ps"]);
    });
    assert!(again.contains("ps` was not run"), "{again}");
}

#[test_id(teamg40)]
#[test]
fn the_cleanup_of_a_pass_on_a_silent_daemon_ends_at_the_deadline_and_fails() {
    let _env = testkit::env_read();
    let dir = testkit::TempDir::new("silent");
    let daemon = silent_daemon(dir.path());
    let run = dir.join("run");
    let line = panic_words(|| {
        let mut cleanup = pass_support::Cleanup::arm(&daemon.command(), &run, daemon.call_secs);
        cleanup.container("c");
    });
    assert!(line.contains("removal"), "{line}");
}

/// The test sandbox's own `--print-args`, the statement of the environment it hands a test.
fn sandboxed(vars: &[(&str, &str)]) -> std::process::Output {
    let runner = testkit::manifest_dir().join("../tools/test-sandbox/runner");
    Command::new("bash")
        .arg(runner)
        .args(["--print-args", "--around", "bash"])
        .env_remove("SPIRA_TEST_DOCKER_HOST")
        .env_remove("ROUND_TEST_DOCKER_LOCKED")
        .env_remove(DOCKER_HOST_KEY)
        .envs(vars.iter().copied())
        .output()
        .unwrap()
}

#[test_id(twaesrs)]
#[test]
fn the_target_runner_runs_a_cargo_run_artifact_and_refuses_a_harness_of_either_layout() {
    let _env = testkit::env_read();
    let dir = testkit::TempDir::new("target-runner");
    let profile = dir.mkdir("release");
    std::fs::write(profile.join(".cargo-lock"), "").unwrap();
    let runner = testkit::manifest_dir().join("../tools/test-sandbox/runner");
    let run = |at: &str| {
        let bin = profile.join(at);
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(system_paths::BIN_SH, &bin).unwrap();
        Command::new("bash")
            .arg(&runner)
            .arg(&bin)
            .args(["-c", "echo ran"])
            .output()
            .unwrap()
    };
    let artifact = run("tool");
    assert!(artifact.status.success(), "{artifact:?}");
    assert_eq!(artifact.stdout, b"ran\n");
    for harness in ["deps/tool-0a", "build/tool/0a/out/tool"] {
        let refused = run(harness);
        assert_eq!(refused.status.code(), Some(2), "{harness}: {refused:?}");
        assert!(refused.stdout.is_empty(), "{harness}: {refused:?}");
        assert!(
            String::from_utf8_lossy(&refused.stderr).contains("runs outside the test sandbox"),
            "{harness}: {refused:?}"
        );
    }
}

#[test_id(togrycq)]
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "it is handed a rootless Docker, which only Linux runs"
)]
fn the_sandbox_hands_in_a_test_only_daemon_and_refuses_any_other() {
    let _env = testkit::env_read();
    let host = sandboxed(&[(DOCKER_HOST_KEY, "unix:///host/docker.sock")]);
    assert!(host.status.success(), "{host:?}");
    assert!(!String::from_utf8_lossy(&host.stdout).contains(DOCKER_HOST_KEY));
    let dir = testkit::TempDir::new("test-daemon");
    let client = dir.mkdir("client");
    let socket_dir = dir.mkdir("sock");
    let daemon = format!("unix://{}/spira-test-docker.sock", socket_dir.display());
    let given = sandboxed(&[
        ("SPIRA_TEST_DOCKER_HOST", &daemon),
        ("SPIRA_TEST_DOCKER_BIN", client.to_str().unwrap()),
    ]);
    let args = String::from_utf8_lossy(&given.stdout).into_owned();
    for (k, v) in [(BACKEND_KEY, "docker"), (DOCKER_HOST_KEY, daemon.as_str())] {
        assert!(args.contains(&format!("--setenv\n{k}\n{v}\n")), "{given:?}");
    }
    let bound = socket_dir.display();
    let covered = sandboxed(&[
        ("SPIRA_TEST_DOCKER_HOST", &daemon),
        ("ROUND_TEST_DOCKER_LOCKED", &bound.to_string()),
    ]);
    let covered = String::from_utf8_lossy(&covered.stdout).into_owned();
    assert!(
        covered.contains(&format!("--setenv\nROUND_TEST_DOCKER_LOCKED\n{bound}\n")),
        "a test under the holder would wait on it: {covered}"
    );
    assert!(
        args.contains(&format!("--ro-bind\n{bound}\n{bound}\n")),
        "{args}"
    );
    assert!(
        args.contains(&format!("--setenv\nPATH\n{}:", client.display())),
        "{args}"
    );
    for own in [
        "unix:///run/docker.sock",
        "unix:///run/user/1/podman/podman.sock",
    ] {
        let other = sandboxed(&[("SPIRA_TEST_DOCKER_HOST", own)]);
        assert!(!other.status.success(), "{other:?}");
        assert!(String::from_utf8_lossy(&other.stderr).contains(own));
    }
}

#[test_id(txl7p3a)]
#[test]
fn the_recipe_starts_its_daemon_where_the_round_and_the_sandbox_look_for_it() {
    let recipe = include_str!("../../ami-setup.sh");
    assert!(recipe.contains("docker_home=/var/lib/spira-docker"));
    assert!(recipe.contains("docker_sock=\"$docker_home/sock/spira-test-docker.sock\""));
    assert_eq!(
        system_paths::round_docker_host!(),
        "unix:///var/lib/spira-docker/sock/spira-test-docker.sock"
    );
}

/// `testenv container up` against the daemon itself, identity guard and all.
#[cfg(feature = "docker-rootless")]
mod fixture_up {
    use super::check_containers::{docker, done, on_path, run_name, Shared, Tag};
    use super::{need, Daemon};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};

    /// A checkout whose image tag no other run shares, so importing it replaces nothing.
    pub(super) fn checkout(tree: &Path, run: &str) {
        let root = testkit::manifest_dir().join("..");
        for rel in spira_config::recipe::TAG_INPUTS {
            let to = tree.join(rel);
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::copy(root.join(rel), to).unwrap();
        }
        let file = tree.join("spira/testenv/Containerfile");
        let mut text = std::fs::read_to_string(&file).unwrap();
        text.push_str(&format!("\nLABEL spira.fixture-up-test={run}\n"));
        std::fs::write(file, text).unwrap();
    }

    /// Busybox that idles, with an init and a login manager that answer yes to `up`.
    pub(super) fn import(daemon: &Daemon, dir: &Path, name: &str) {
        let bin = dir.join("rootfs/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::copy(on_path("busybox"), bin.join("busybox")).unwrap();
        for applet in ["sh", "sleep"] {
            std::os::unix::fs::symlink("busybox", bin.join(applet)).unwrap();
        }
        for yes in ["systemctl", "loginctl", "git", "bash"] {
            testkit::write_exe(bin.join(yes), "#!/bin/sh\nexit 0\n");
        }
        // The user `probe` and the setup exec run as.
        std::fs::create_dir_all(dir.join("rootfs/etc")).unwrap();
        std::fs::write(
            dir.join("rootfs/etc/passwd"),
            "spirauser:x:1001:1001::/tmp:/bin/sh\n",
        )
        .unwrap();
        let tar = dir.join("rootfs.tar");
        let packed = Command::new("tar")
            .arg("-C")
            .arg(dir.join("rootfs"))
            .arg("-cf")
            .arg(&tar)
            .arg(".")
            .status()
            .unwrap();
        assert!(packed.success());
        let cmd = r#"CMD ["/bin/sleep","600"]"#;
        let tar = tar.to_str().unwrap();
        done(
            daemon,
            &[
                "import",
                "--change",
                cmd,
                "--change",
                "ENV PATH=/bin",
                tar,
                name,
            ],
        );
    }

    struct Fixture<'a> {
        daemon: &'a Daemon,
        home: PathBuf,
        config: PathBuf,
        name: String,
    }

    impl Fixture<'_> {
        fn testenv(&self, args: &[&str]) -> Output {
            let mut c = self.daemon.bounded(testkit::bin_exe("testenv"));
            c.arg("container")
                .args(args)
                .env_clear()
                .env("HOME", &self.home)
                .env("PATH", std::env::var_os("PATH").unwrap())
                .env("SPIRA_HOME", testkit::manifest_dir().join("../spira"))
                .env("SPIRA_TOML", &self.config);
            self.daemon.answer(c)
        }
    }

    impl Drop for Fixture<'_> {
        fn drop(&mut self) {
            self.testenv(&["down", "--name", &self.name, "--volumes", "--no-grace"]);
            docker(self.daemon, &["rm", "--force", &self.name]);
        }
    }

    #[test_id(tg7ujbz)]
    #[test]
    fn container_up_starts_its_container_on_the_daemon_the_round_provides() {
        let _env = testkit::env_read();
        let daemon = need();
        let run = run_name();
        let shared = Shared::new(&run);
        let tree = shared.0.join("tree");
        checkout(&tree, &run);
        let home = shared.0.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let at = |leaf: &str| home.join(leaf).display().to_string();
        let config = testkit::config_fixture::fixture(
            &testkit::manifest_dir().join("../spira"),
            &home,
            &[
                ("SPIRA_CONTAINER_BACKEND", "docker"),
                ("SPIRA_DOCKER_HOST", &daemon.endpoint),
                ("SPIRA_TESTENV_PIDS_LIMIT", "256"),
                ("SPIRA_TESTENV_SCRATCH_ROOT", &at("scratch")),
                ("SPIRA_RUN", &at("run")),
            ],
        );
        // Dropped after the fixture: an image still in use is not removed.
        let image;
        let fixture = Fixture {
            daemon: &daemon,
            home: home.clone(),
            config,
            name: run.clone(),
        };
        let tagged = fixture.testenv(&["tag", "--tree", tree.to_str().unwrap()]);
        assert!(tagged.status.success(), "{tagged:?}");
        let tag = String::from_utf8_lossy(&tagged.stdout).trim().to_string();
        image = Tag(&daemon, format!("localhost/spira-testenv:{tag}"));
        import(&daemon, &shared.0, &image.1);

        let up = fixture.testenv(&[
            "up",
            "--no-build",
            "--name",
            &fixture.name,
            "--checkout",
            tree.to_str().unwrap(),
        ]);
        assert!(up.status.success(), "{up:?}");
        let running = done(
            &daemon,
            &["inspect", "--format", "{{.State.Running}}", &fixture.name],
        );
        assert_eq!(running, "true");
    }
}

/// The entry against the daemon itself: what a cut and a cancelled check leave on it.
#[cfg(feature = "docker-rootless")]
mod check_containers {
    use super::{need, Daemon};
    use round_vm::policy_run::{executor_entry, recorded_containers};
    use round_vm::run::{shell_quote, FOREIGN_SCRIPT};
    use spira_config::check_policy::{CheckPolicy, RoundRun};
    use spira_config::container_backend::{BACKEND_KEY, DOCKER_HOST_KEY};
    use std::io::{BufRead, Read};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    pub(super) fn docker(daemon: &Daemon, args: &[&str]) -> std::process::Output {
        daemon.docker(args)
    }

    pub(super) fn done(daemon: &Daemon, args: &[&str]) -> String {
        let o = docker(daemon, args);
        assert!(o.status.success(), "docker {args:?}: {o:?}");
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    /// A name no other run of the body has, in this process or another: it names what a run
    /// puts on the daemon and on disk. The pid alone repeats across the sandbox's pid
    /// namespaces.
    pub(super) fn run_name() -> String {
        let scratch = testkit::TempDir::new("round-vm-cut");
        let name = scratch.path().file_name().unwrap();
        name.to_str().unwrap().to_string()
    }

    /// A directory the daemon, outside the test sandbox, can mount: the sandbox's `/tmp` is its
    /// own, the profile directory is not. Its parent is read-only there when `target/debug` is a
    /// link out of the checkout.
    pub(super) struct Shared(pub(super) PathBuf);

    impl Shared {
        pub(super) fn path(run: &str) -> PathBuf {
            let exe = std::env::current_exe().unwrap();
            exe.ancestors().nth(2).unwrap().join(run)
        }

        pub(super) fn new(run: &str) -> Shared {
            let dir = Shared::path(run);
            std::fs::create_dir(&dir).unwrap();
            Shared(dir)
        }
    }

    impl Drop for Shared {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub(super) fn on_path(program: &str) -> PathBuf {
        spira_config::deps::which(&std::env::var("PATH").unwrap(), program)
            .unwrap_or_else(|| panic!("FAULT: need {program} on PATH"))
    }

    fn last_line(text: &str) -> &str {
        text.lines()
            .rfind(|l| !l.trim().is_empty())
            .unwrap_or_default()
    }

    /// A run's own image name, removed from the daemon with the run.
    pub(super) struct Tag<'a>(pub(super) &'a Daemon, pub(super) String);

    impl Drop for Tag<'_> {
        fn drop(&mut self) {
            docker(self.0, &["rmi", &self.1]);
        }
    }

    /// An image of the host's static busybox, loaded into the daemon as `name`, under its digest.
    pub(super) fn image(daemon: &Daemon, dir: &Path, name: &str) -> String {
        load(daemon, &rootfs(dir), name)
    }

    fn rootfs(dir: &Path) -> PathBuf {
        let busybox = on_path("busybox");
        let bin = dir.join("rootfs/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::copy(busybox, bin.join("busybox")).unwrap();
        for applet in ["sh", "sleep", "stat", "find", "cat"] {
            std::os::unix::fs::symlink("busybox", bin.join(applet)).unwrap();
        }
        let tar = dir.join("rootfs.tar");
        let packed = Command::new("tar")
            .arg("-C")
            .arg(dir.join("rootfs"))
            .arg("-cf")
            .arg(&tar)
            .arg(".")
            .status()
            .unwrap();
        assert!(packed.success());
        tar
    }

    fn load(daemon: &Daemon, tar: &Path, name: &str) -> String {
        done(daemon, &["import", tar.to_str().unwrap(), name]);
        under_digest(daemon, name)
    }

    fn under_digest(daemon: &Daemon, name: &str) -> String {
        let digests = done(
            daemon,
            &[
                "image",
                "inspect",
                "--format",
                "{{json .RepoDigests}}",
                name,
            ],
        );
        let digests: Vec<String> = serde_json::from_str(&digests).unwrap_or_default();
        // A daemon whose store keeps no manifest digest for an import names it by content ID.
        // Loads of one content can share an image, which then lists every run's name.
        let own = format!("{name}@");
        digests
            .into_iter()
            .find(|d| d.starts_with(&own))
            .unwrap_or_else(|| done(daemon, &["image", "inspect", "--format", "{{.Id}}", name]))
    }

    #[test_id(tx8dll8)]
    #[test]
    fn an_image_two_runs_share_is_named_by_each_runs_own_name() {
        let _env = testkit::env_read();
        let daemon = &need();
        let run = run_name();
        let shared = Shared::new(&run);
        let first = Tag(daemon, format!("localhost/{run}-first"));
        let second = Tag(daemon, format!("localhost/{run}-second"));
        image(daemon, &shared.0, &first.1);
        // What two loads of one tar at the same instant leave: one image under both names.
        done(daemon, &["tag", &first.1, &second.1]);
        let under = under_digest(daemon, &second.1);
        // A store that keeps no manifest digest answers with the content ID, which names no run.
        assert!(
            under.starts_with(&format!("{}@", second.1)) || under.starts_with("sha256:"),
            "{under}"
        );
        drop(first);
        done(daemon, &["image", "inspect", "--format", "{{.Id}}", &under]);
    }

    pub(super) struct Unrelated<'a>(pub(super) &'a Daemon, pub(super) String);

    impl Drop for Unrelated<'_> {
        fn drop(&mut self) {
            docker(self.0, &["kill", &self.1]);
            docker(self.0, &["rm", "--force", &self.1]);
        }
    }

    pub(super) fn running(daemon: &Daemon, id: &str) -> bool {
        done(daemon, &["inspect", "--format", "{{.State.Running}}", id]) == "true"
    }

    pub(super) fn held(daemon: &Daemon, id: &str) -> bool {
        let o = docker(daemon, &["container", "inspect", "--format", "{{.Id}}", id]);
        let said = String::from_utf8_lossy(&o.stderr).to_lowercase();
        assert!(
            o.status.success() || said.contains("no such"),
            "the daemon cannot say whether it holds {id}: {o:?}"
        );
        o.status.success()
    }

    enum Said {
        Started(String),
        Ended(String),
    }

    /// A pass, with every container start the daemon reports from its launch on, and its end.
    struct Pass {
        entry: testkit::ChildGuard,
        said: std::sync::mpsc::Receiver<Said>,
        _events: testkit::ChildGuard,
    }

    impl Pass {
        /// The check's container, once the daemon reports it starting. It is known by the ID
        /// the pass records for it, so it need not still exist when the report is read. A start
        /// reported before its record is read is kept and looked for again. The cap only bounds
        /// a pass that neither starts its check nor ends; two waits of it stay inside the 360 s
        /// the runner gives a test.
        fn started(&self, home: &Home) -> String {
            let waiting = std::time::Instant::now();
            let mut unrecorded: Vec<String> = Vec::new();
            loop {
                let recorded = recorded_containers(&home.dir);
                if let Some(id) = unrecorded
                    .iter()
                    .find(|id| recorded.iter().any(|(_, check)| check == *id))
                {
                    return id.clone();
                }
                match self
                    .said
                    .recv_timeout(std::time::Duration::from_millis(200))
                {
                    Ok(Said::Started(id)) => unrecorded.push(id),
                    Ok(Said::Ended(said)) => {
                        home.never_started(&format!("the pass ended: {}", last_line(&said)))
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                        if waiting.elapsed() < std::time::Duration::from_secs(100) => {}
                    Err(e) => home.never_started(&format!("no start reported: {e}")),
                }
            }
        }
    }

    fn policy(run_name: &str, image: &str, timeout: &str) -> RoundRun {
        let pinned = format!("img@sha256:{}", "1".repeat(64));
        let check = serde_json::to_string(&format!(
            ": {run_name}; trap '' TERM; while :; do sleep 1; done"
        ))
        .unwrap();
        let mut run = CheckPolicy::parse(
            "r",
            &format!(
                "isolation = \"offline\"\n[[check]]\nname = \"fast\"\nargv = [\"true\"]\nimage = \"{pinned}\"\n[[round_check]]\nname = \"slow\"\nargv = [\"sh\", \"-c\", {check}]\nimage = \"{pinned}\"\n{timeout}"
            ),
        )
        .unwrap()
        .round_run();
        run.checks[0].image = image.into();
        run
    }

    struct Home<'a> {
        daemon: &'a Daemon,
        dir: PathBuf,
    }

    impl Home<'_> {
        fn new<'a>(daemon: &'a Daemon, shared: &Path, name: &str) -> Home<'a> {
            let dir = shared.join(name);
            let tree = dir.join("round-work");
            std::fs::create_dir_all(tree.join(".runtime/spira/batch-results")).unwrap();
            // Host load must not decide when the check is cut: its `timeout -k` starts with a
            // long backstop clock, which `expire` ends. The start is held past the policy's
            // own duration, so a clock running from the launch would cut it first.
            let timeout = on_path("timeout");
            std::fs::create_dir_all(dir.join("bin")).unwrap();
            testkit::write_exe(
                dir.join("bin/timeout"),
                &format!(
                    "#!/bin/sh\n[ \"$1\" = -k ] || exec {timeout} \"$@\"\necho \"$$ $1 $2 $3\" > \"$HOME/cut-clock\"\nshift 3\nexec {timeout} -k 5 600 \"$@\"\n",
                    timeout = timeout.display()
                ),
            );
            testkit::write_exe(
                dir.join("bin/docker"),
                &format!(
                    "#!/bin/sh\ncase \"$*\" in *' --cidfile '*) sleep 2 ;; esac\nexec {} \"$@\"\n",
                    on_path("docker").display()
                ),
            );
            testkit::git(&tree, &["init", "-q"]);
            std::fs::write(tree.join("committed"), "yes").unwrap();
            testkit::git(&tree, &["add", "committed"]);
            testkit::git(&tree, &["commit", "-qm", "tree"]);
            Home { daemon, dir }
        }

        fn command(&self, program: &std::ffi::OsStr) -> Command {
            let mut c = Command::new(program);
            c.current_dir(self.dir.join("round-work"))
                .env_clear()
                .envs(self.env());
            c
        }

        fn env(&self) -> [(&str, std::ffi::OsString); 5] {
            [
                ("HOME", self.dir.clone().into()),
                ("PATH", std::env::var_os("PATH").unwrap()),
                (BACKEND_KEY, "docker".into()),
                (DOCKER_HOST_KEY, self.daemon.endpoint.clone().into()),
                ("pids_limit", "100".into()),
            ]
        }

        fn pass(&self, run: &RoundRun) -> Pass {
            let since = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            let mut path = self.dir.join("bin").into_os_string();
            path.push(":");
            path.push(std::env::var_os("PATH").unwrap());
            let mut c = self.command("bash".as_ref());
            // A daemon of another user's sees the pass's files as nobody's, and the check runs as their owner.
            c.args(["-c", &format!("umask 000\n{}", executor_entry(run))])
                .env("PATH", path)
                .stdout(Stdio::null())
                .stderr(Stdio::piped());
            let mut entry = testkit::ChildGuard::spawn(&mut c);
            let mut c = self.daemon.command();
            c.args(["events", "--since", &since.to_string()])
                .args(["--filter", "event=start", "--format", "{{.Actor.ID}}"])
                .stdout(Stdio::piped());
            let mut events = testkit::ChildGuard::spawn(&mut c);
            let (tx, said) = std::sync::mpsc::channel();
            let starts = std::io::BufReader::new(events.pipes().0.unwrap()).lines();
            let started = tx.clone();
            std::thread::spawn(move || {
                for id in starts.map_while(Result::ok) {
                    if started.send(Said::Started(id)).is_err() {
                        break;
                    }
                }
            });
            let mut errors = entry.pipes().1.unwrap();
            std::thread::spawn(move || {
                let mut all = String::new();
                let _ = errors.read_to_string(&mut all);
                let _ = tx.send(Said::Ended(all));
            });
            Pass {
                entry,
                said,
                _events: events,
            }
        }

        /// The pid and words of the check's `timeout`, while its clock is still held.
        fn clock(&self) -> Option<(i32, String)> {
            let clock = std::fs::read_to_string(self.dir.join("cut-clock")).ok()?;
            let (pid, words) = clock.trim().split_once(' ')?;
            Some((pid.parse().ok()?, words.to_string()))
        }

        /// Runs out the check's cut clock and returns the words the entry gave `timeout`.
        fn expire(&self) -> String {
            let (pid, words) = self.clock().expect("the check ran under `timeout -k`");
            std::fs::remove_file(self.dir.join("cut-clock")).unwrap();
            // SAFETY: a plain signal(2) by pid; `timeout` takes SIGALRM as its expiry.
            assert_eq!(unsafe { libc::kill(pid, libc::SIGALRM) }, 0);
            words
        }

        /// Two short lines, the cause first: a tail keeps few lines and clips each.
        fn never_started(&self, why: &str) -> ! {
            let refused = self.result("isolation.refused");
            let cause = match last_line(&refused) {
                "" => why,
                line => line,
            };
            panic!(
                "the check never started: {cause}\nout: {}",
                last_line(&self.result("check.slow.out"))
            )
        }

        fn result(&self, file: &str) -> String {
            std::fs::read_to_string(
                self.dir
                    .join("round-work/.runtime/spira/batch-results")
                    .join(file),
            )
            .unwrap_or_default()
        }
    }

    /// A test that panics leaves no client and no check container on the daemon. `timeout`
    /// leads its own process group, which ending the pass's group does not reach.
    impl Drop for Home<'_> {
        fn drop(&mut self) {
            if let Some((pid, _)) = self.clock() {
                // SAFETY: a plain signal(2) to a process group by its leader's pid.
                unsafe { libc::kill(-pid, libc::SIGKILL) };
            }
            for (_, id) in recorded_containers(&self.dir) {
                docker(self.daemon, &["kill", &id]);
                docker(self.daemon, &["rm", "--force", &id]);
            }
        }
    }

    /// The foreign script's own entry phase, run in `home` against `endpoint`. Its `timeout`
    /// is replaced so the client stays in the group the test kills. The entry writes what it makes
    /// here as the daemon's user, who may be another.
    fn foreign_entry(home: &Path, endpoint: &str, image: &str) -> testkit::ChildGuard {
        let from = FOREIGN_SCRIPT.find("round_copy() (").unwrap();
        let to = FOREIGN_SCRIPT.find("exec 2> >(round_copy").unwrap();
        let entry = FOREIGN_SCRIPT.find("\nphase entry\n").unwrap();
        let script = format!(
            "set -euo pipefail\numask 000\n{}phase() {{ :; }}\ntimeout() {{ shift 3; \"$@\"; }}\nres=\"$HOME/round-work/.runtime/spira/batch-results\"; mkdir -p \"$res\"\nctr_backend=docker ctr_endpoint={}\nset -- 1 2 3 4 5 6 7 8 600\nimage={} workdir=/work pids_limit=64 on_host=- entry='echo up; sleep 600' cache=() deny=() sccache_endpoint= check_sccache_endpoint=\nctr_init\n{}",
            &FOREIGN_SCRIPT[from..to],
            shell_quote(endpoint),
            shell_quote(image),
            &FOREIGN_SCRIPT[entry..]
        );
        let mut c = Command::new("bash");
        c.args(["-c", &script])
            .env_clear()
            .env("HOME", home)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        testkit::ChildGuard::spawn(&mut c)
    }

    /// The id files of the foreign entries recorded under `home`.
    fn entry_cids(home: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(home)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "cid"))
            .collect()
    }

    /// The containers recorded by a foreign entry, removed however the test ends.
    struct Recorded<'a>(&'a Daemon, PathBuf);

    impl Drop for Recorded<'_> {
        fn drop(&mut self) {
            for cid_file in entry_cids(&self.1) {
                if let Ok(id) = std::fs::read_to_string(cid_file) {
                    docker(self.0, &["kill", id.trim()]);
                    docker(self.0, &["rm", "--force", id.trim()]);
                }
            }
        }
    }

    #[test_id(tvmm9iv)]
    #[test]
    fn a_stopped_foreign_entrys_container_is_recorded_until_its_own_daemon_drops_it() {
        let _env = testkit::env_read();
        let daemon = &need();
        let run = run_name();
        let shared = Shared::new(&run);
        let tag = Tag(daemon, format!("localhost/{run}"));
        let bin = shared.0.join("rootfs/bin");
        std::fs::create_dir_all(&bin).unwrap();
        testkit::write_exe(bin.join("bash"), "#!/bin/sh\nexec sh \"$@\"\n");
        let image = image(daemon, &shared.0, &tag.1);
        let unrelated = Unrelated(
            daemon,
            done(
                daemon,
                &[
                    "run",
                    "--detach",
                    "--network",
                    "none",
                    &image,
                    "sleep",
                    "600",
                ],
            ),
        );
        let home = shared.0.join("foreign");
        std::fs::create_dir_all(home.join("round-work")).unwrap();
        // The recorded endpoint is a link to the daemon's socket, so it can be made unreachable.
        let links = testkit::TempDir::new("entry-daemon");
        let link = links.path().join("d.sock");
        let socket = daemon
            .endpoint
            .strip_prefix("unix://")
            .expect("a unix socket");
        std::os::unix::fs::symlink(socket, &link).unwrap();
        let endpoint = format!("unix://{}", link.display());

        let _recorded = Recorded(daemon, home.clone());
        let mut pass = foreign_entry(&home, &endpoint, &image);
        let mut up = String::new();
        let mut lines = std::io::BufReader::new(pass.pipes().0.unwrap());
        while up.trim() != "up" {
            up.clear();
            assert_ne!(lines.read_line(&mut up).unwrap(), 0, "the entry never ran");
        }
        pass.kill();
        let cids = entry_cids(&home);
        let [cid_file] = &cids[..] else {
            panic!("one record: {cids:?}");
        };
        let id = std::fs::read_to_string(cid_file)
            .unwrap()
            .trim()
            .to_string();
        assert!(running(daemon, &id), "the container outlives its client");

        let reap = || {
            let mut c = daemon.bounded(testkit::bin_exe("round-vm"));
            c.arg("reap-checks")
                .env_clear()
                .env("HOME", &home)
                .env("PATH", std::env::var_os("PATH").unwrap());
            daemon.answer(c)
        };
        std::fs::remove_file(&link).unwrap();
        let blind = reap();
        assert!(!blind.status.success(), "{blind:?}");
        assert!(
            String::from_utf8_lossy(&blind.stderr).contains(&id),
            "{blind:?}"
        );
        assert_eq!(std::fs::read_to_string(cid_file).unwrap().trim(), id);

        std::os::unix::fs::symlink(socket, &link).unwrap();
        let reaped = reap();
        assert!(reaped.status.success(), "{reaped:?}");
        assert!(!held(daemon, &id), "the entry's container {id} is left");
        assert!(entry_cids(&home).is_empty());
        assert!(running(daemon, &unrelated.1));
    }

    #[test_id(tfoktvy)]
    #[test]
    fn a_cut_or_cancelled_check_leaves_no_container_on_the_daemon_and_keeps_any_other() {
        let _env = testkit::env_read();
        cut_and_cancel(&need(), &|| (), &|| ());
    }

    #[test_id(t538y1p)]
    #[test]
    fn two_runs_of_the_cut_and_cancel_body_on_one_daemon_do_not_touch_each_other() {
        let _env = testkit::env_read();
        let daemon = need();
        let (first_up, after_first) = std::sync::mpsc::channel();
        let (second_up, after_second) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            let daemon = &daemon;
            // The second run loads its image after the first has its own in use, and before
            // either launches a check: the order in which a shared name is untagged.
            s.spawn(move || {
                cut_and_cancel(daemon, &|| (), &|| {
                    first_up.send(()).unwrap();
                    after_second.recv().expect("the other run set up");
                })
            });
            s.spawn(move || {
                cut_and_cancel(
                    daemon,
                    &|| after_first.recv().expect("the other run set up"),
                    &|| second_up.send(()).unwrap(),
                )
            });
        });
    }

    fn cut_and_cancel(daemon: &Daemon, loading: &dyn Fn(), ready: &dyn Fn()) {
        let run = run_name();
        let shared = Shared::new(&run);
        let tag = Tag(daemon, format!("localhost/{run}"));
        loading();
        let image = image(daemon, &shared.0, &tag.1);
        let unrelated = Unrelated(
            daemon,
            done(
                daemon,
                &[
                    "run",
                    "--detach",
                    "--network",
                    "none",
                    &image,
                    "sleep",
                    "600",
                ],
            ),
        );

        ready();

        let cut = Home::new(daemon, &shared.0, "cut");
        let mut pass = cut.pass(&policy(&run, &image, "timeout = 1\n"));
        let id = pass.started(&cut);
        assert_eq!(cut.expire(), "-k 5 1");
        pass.entry.wait();
        let result = cut.result("check.slow.result");
        let words: Vec<&str> = result.split_whitespace().collect();
        assert!(
            matches!(words[..], ["fault", _, "124" | "137"]),
            "{result} / {} / {}",
            cut.result("check.slow.out"),
            cut.result("isolation.refused")
        );
        assert!(!held(daemon, &id), "the cut check's container {id} is left");
        assert_eq!(cut.result("check.slow.unremoved"), "");
        assert!(running(daemon, &unrelated.1));

        let cancelled = Home::new(daemon, &shared.0, "cancelled");
        let mut pass = cancelled.pass(&policy(&run, &image, ""));
        let id = pass.started(&cancelled);
        // What an executor's `stop` does: end the pass's processes, then remove what they left.
        pass.entry.kill();
        assert!(running(daemon, &id), "the container outlives its client");
        let mut reap = daemon.bounded(testkit::bin_exe("round-vm"));
        reap.arg("reap-checks")
            .current_dir(cancelled.dir.join("round-work"))
            .env_clear()
            .envs(cancelled.env());
        let reaped = daemon.answer(reap);
        let left = held(daemon, &id);
        if left {
            docker(daemon, &["rm", "--force", &id]);
        }
        assert!(!left, "the cancelled check's container is left: {reaped:?}");
        // The daemon's own answer for an ID it no longer holds is what confirms a removal.
        assert!(reaped.status.success(), "{reaped:?}");
        assert!(running(daemon, &unrelated.1));
    }
}

/// What a pass test spawns and makes, ended and removed however the test process ends.
pub mod pass_support {
    use std::fs::File;
    use std::io::{BufRead, BufReader, PipeWriter, Write};
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};

    /// Its stdin closes when the test process is gone and the pass it spawned has said which
    /// group it leads. It names only what it was told of, and what testenv recorded under the
    /// run's own home before starting it.
    const REMOVE: &str = r#"
dir=$1 records=$2 log=$3 secs=$4
shift 4
client=("$@")
group= returned= containers=() images=()
while read -r what name; do
  case $what in
    group) group=$name ;;
    container) containers+=("$name") ;;
    image) images+=("$name") ;;
    returned) returned=1 ;;
  esac
done
[ -z "$group" ] || kill -KILL -- "-$group" 2>/dev/null
[ -n "$returned" ] || { [ ! -e "$log" ] || { echo "the pass's testenv.log:"; cat "$log"; } >&2; }
for record in "$records"/*; do
  [ -e "$record" ] && [ "${record%.cid}" = "$record" ] || continue
  record=${record##*/}
  containers+=("${record%.*}")
done
ask() {
  timeout "$secs" "${client[@]}" "$@" >/dev/null
  [ $? -ne 124 ] || {
    echo "FAULT: need docker-rootless: \`${client[*]} $*\` was killed at its ${secs}s deadline" >&2
    rm -rf "$dir"
    exit 124
  }
}
for c in "${containers[@]}"; do ask rm --force --volumes "$c"; done
for i in "${images[@]}"; do ask rmi "$i"; done
rm -rf "$dir"
"#;

    /// Armed before a run makes anything, in a process group of its own, so that the SIGKILL
    /// of the test's group leaves it to do the removing.
    pub struct Cleanup {
        remover: Child,
        lifeline: Option<PipeWriter>,
        home: PathBuf,
    }

    impl Cleanup {
        /// `client` is the daemon's client, each call of it bounded by `call_secs`; `dir` is
        /// the run's directory, not yet made.
        pub fn arm(client: &Command, dir: &Path, call_secs: &str) -> Cleanup {
            let home = dir.join("home");
            let (reads, lifeline) = std::io::pipe().unwrap();
            let mut c = Command::new("bash");
            c.args(["-c", REMOVE, "pass-cleanup"])
                .arg(dir)
                .arg(spira_config::pass_fixtures::dir(&home))
                .arg(home.join("testenv.log"))
                .arg(call_secs)
                .arg(client.get_program())
                .args(client.get_args())
                .stdin(reads)
                .stdout(Stdio::null())
                .process_group(0);
            for (key, value) in client.get_envs() {
                if value.is_none() {
                    c.env_remove(key);
                }
            }
            Cleanup {
                remover: c.spawn().unwrap(),
                lifeline: Some(lifeline),
                home,
            }
        }

        /// The pass's `HOME`, under the run's directory.
        pub fn home(&self) -> &Path {
            &self.home
        }

        fn tell(&mut self, line: &str) {
            let lifeline = self.lifeline.as_mut().expect("armed");
            writeln!(lifeline, "{line}").unwrap();
        }

        /// Named before it is asked for.
        pub fn container(&mut self, name: &str) {
            self.tell(&format!("container {name}"));
        }

        /// Named before it is made.
        pub fn image(&mut self, name: &str) {
            self.tell(&format!("image {name}"));
        }

        /// A shell that leads the pass's group, announces it and then runs `then`.
        pub fn shell(then: &str) -> Command {
            let mut c = Command::new("bash");
            c.args([
                "-c",
                &format!("echo \"group $$\" >&0; exec </dev/null; {then}"),
            ]);
            c
        }

        /// Spawns a [`Cleanup::shell`], its output in the home's `testenv.log`. Its stdin holds
        /// the lifeline until the group is announced, so no kill can fall between the two.
        pub fn spawn(&mut self, mut shell: Command) -> Group {
            let log = File::create(self.home.join("testenv.log")).unwrap();
            let lifeline = self.lifeline.as_ref().expect("armed");
            shell
                .stdin(lifeline.try_clone().unwrap())
                .stdout(log.try_clone().unwrap())
                .stderr(log)
                .process_group(0);
            Group(shell.spawn().unwrap())
        }

        /// The name the pass writes to the fifo `up` once it holds its fixture. A pass that
        /// exits first fails the test; one that does neither is left to the test's deadline.
        pub fn held(&self, group: &mut Group, up: &Path) -> String {
            match line_or_exit(group.0.id(), up) {
                Some((name, _)) => name,
                None => {
                    group.kill();
                    panic!(
                        "the pass never held its fixture\n{}",
                        std::fs::read_to_string(self.home.join("testenv.log")).unwrap_or_default()
                    )
                }
            }
        }
    }

    pub fn fifo(path: PathBuf) -> PathBuf {
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a NUL-terminated path, read only during the call.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        path
    }

    /// Waits for whichever comes first: a line in the fifo at `path`, returned with its reader,
    /// or the exit of the child `pid`, which is left to be reaped.
    pub fn line_or_exit(pid: u32, path: &Path) -> Option<(String, BufReader<File>)> {
        let (tx, said) = std::sync::mpsc::channel();
        let read = tx.clone();
        let path = path.to_path_buf();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(File::open(path).unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap() > 0 {
                let _ = read.send(Some((line.trim().to_string(), reader)));
            }
        });
        std::thread::spawn(move || {
            // SAFETY: waitid with WNOWAIT leaves the child for its owner to reap.
            unsafe {
                let mut info: libc::siginfo_t = std::mem::zeroed();
                libc::waitid(libc::P_PID, pid, &mut info, libc::WEXITED | libc::WNOWAIT);
            }
            let _ = tx.send(None);
        });
        said.recv().unwrap()
    }

    /// A test that returns or unwinds waits for the removal.
    impl Drop for Cleanup {
        fn drop(&mut self) {
            if let Some(mut lifeline) = self.lifeline.take() {
                let _ = writeln!(lifeline, "returned");
            }
            let status = self.remover.wait().expect("the remover");
            let timed_out = status.code() == Some(super::EXIT_DEADLINE);
            assert!(
                !timed_out || std::thread::panicking(),
                "the pass's removal stopped at its deadline"
            );
        }
    }

    /// The pass's process group, killed with the test.
    pub struct Group(pub Child);

    impl Group {
        /// SIGKILL to the whole group, as an executor's `stop` ends a pass.
        pub fn kill(&mut self) {
            // SAFETY: a plain signal(2) to the group this test's child leads.
            unsafe { libc::kill(-(self.0.id() as i32), libc::SIGKILL) };
            let _ = self.0.wait();
        }
    }

    impl Drop for Group {
        fn drop(&mut self) {
            self.kill();
        }
    }
}

/// An ordinary pass stopped while its testenv fixture is up.
#[cfg(feature = "docker-rootless")]
mod pass_fixture {
    use super::check_containers::{done, held, image, on_path, run_name, running, Shared};
    use super::fixture_up::{checkout, import};
    use super::pass_support::{fifo, Cleanup, Group};
    use super::{need, Daemon, CALL_SECS};
    use round_vm::host::{LocalRemote, PASS_GROUP_FILE};
    use round_vm::run::PASS_HOME_EXPORT;
    use spira_config::admission::{Procs, RealProcs};
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// `testenv` as the ordinary round script runs it, under `home`, held inside its setup exec
    /// with the fixture up: the client on its `PATH` never answers that exec. The group and the
    /// fixture's name.
    fn pass(daemon: &Daemon, cleanup: &mut Cleanup, shared: &Path, run: &str) -> (Group, String) {
        let home = cleanup.home().to_path_buf();
        let home = home.as_path();
        let tree = home.join("round-work");
        checkout(&tree, run);
        std::fs::create_dir_all(tree.join("spira")).unwrap();
        // The imported image cannot run testenv's setup, so the pass is held in that exec and
        // this suite only has to be selectable.
        std::fs::write(
            tree.join("spira/test-hold.sh"),
            "#!/usr/bin/env bash\nset -uo pipefail\n",
        )
        .unwrap();
        std::fs::write(tree.join(".gitignore"), "target/\n").unwrap();
        testkit::git(&tree, &["init", "-q", "-b", "main"]);
        testkit::git(&tree, &["add", "."]);
        testkit::git(&tree, &["commit", "-qm", "base"]);
        testkit::git(&tree, &["checkout", "-qb", "round"]);
        std::fs::write(tree.join("member"), "x").unwrap();
        testkit::git(&tree, &["add", "member"]);
        testkit::git(&tree, &["commit", "-qm", "round"]);

        let bins = shared.join("bins");
        std::fs::create_dir_all(&bins).unwrap();
        for name in ["spira-config", "test-plan", "testenv"] {
            testkit::write_exe(bins.join(name), "#!/bin/sh\nexit 0\n");
        }

        let up = fifo(home.join("held"));
        let shim = home.join("shim");
        std::fs::create_dir_all(&shim).unwrap();
        testkit::write_exe(
            shim.join("docker"),
            &format!(
                "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = plan ]; then echo \"$two\" > \"$HOME/held\"; exec sleep 600; fi\n  two=$one one=$a\ndone\nexec {} \"$@\"\n",
                on_path("docker").display()
            ),
        );
        let at = |leaf: &str| shared.join(leaf).display().to_string();
        let config = testkit::config_fixture::fixture(
            &testkit::manifest_dir().join("../spira"),
            home,
            &[
                ("SPIRA_CONTAINER_BACKEND", "docker"),
                ("SPIRA_DOCKER_HOST", &daemon.endpoint),
                ("SPIRA_TESTENV_PIDS_LIMIT", "256"),
                ("SPIRA_TESTENV_SCRATCH_ROOT", &at("scratch")),
                ("SPIRA_RUN", &at("run")),
                ("SPIRA_TESTENV_RUN_SCOPE", "false"),
            ],
        );
        let tagged = Command::new(testkit::bin_exe("testenv"))
            .args(["container", "tag", "--tree", tree.to_str().unwrap()])
            .env("SPIRA_TOML", &config)
            .env("SPIRA_TESTENV_HARNESS", &tree)
            .output()
            .unwrap();
        assert!(tagged.status.success(), "{tagged:?}");
        let tag = String::from_utf8_lossy(&tagged.stdout).trim().to_string();
        let image = format!("localhost/spira-testenv:{tag}");
        cleanup.image(&image);
        import(daemon, shared, &image);

        let mut path = shim.into_os_string();
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap());
        let mut script = Cleanup::shell(&format!(
            "{PASS_HOME_EXPORT}exec \"$0\" --mode parallel --artifacts \"$1\" --suites test-hold.sh round"
        ));
        script
            .arg(testkit::bin_exe("testenv"))
            .arg(&bins)
            .current_dir(&tree)
            .env_clear()
            .env("HOME", home)
            .env("PATH", path)
            .env("SPIRA_HOME", testkit::manifest_dir().join("../spira"))
            .env("SPIRA_TESTENV_HARNESS", &tree)
            .env("SPIRA_TOML", &config)
            .env("SPIRA_TESTENV_WARM_SLOTS", "0")
            .env("SPIRA_TESTENV_SCRATCH_MIN_FREE_MIB", "0")
            .env("SPIRA_TESTENV_SCRATCH_MIN_MEM_MIB", "0");
        let mut group = cleanup.spawn(script);
        let name = cleanup.held(&mut group, &up);
        (group, name)
    }

    /// One stopped pass beside an unrelated container: `stop` must remove the fixture alone.
    fn stopped_pass(stop: impl FnOnce(&Daemon, &Path, &mut Group, &dyn Fn() -> bool)) {
        let daemon = need();
        let run = run_name();
        let shared = Shared::path(&run);
        let mut cleanup = Cleanup::arm(&daemon.command(), &shared, CALL_SECS);
        let home: PathBuf = cleanup.home().to_path_buf();
        std::fs::create_dir(&shared).unwrap();
        std::fs::create_dir(&home).unwrap();
        let tag = format!("localhost/{run}");
        cleanup.image(&tag);
        let other = image(&daemon, &shared.join("other"), &tag);
        let beside = format!("{run}-unrelated");
        cleanup.container(&beside);
        let unrelated = done(
            &daemon,
            &[
                "run",
                "--detach",
                "--name",
                &beside,
                // As PID 1 `sleep` ignores SIGTERM, so its removal would wait out the stop timeout.
                "--stop-timeout",
                "0",
                "--network",
                "none",
                &other,
                "sleep",
                "600",
            ],
        );
        let (mut group, name) = pass(&daemon, &mut cleanup, &shared, &run);
        cleanup.container(&name);
        let fixture = done(&daemon, &["inspect", "--format", "{{.Id}}", &name]);

        stop(&daemon, &home, &mut group, &|| running(&daemon, &fixture));

        assert!(
            !held(&daemon, &fixture),
            "the stopped pass's fixture {name} is left"
        );
        assert!(running(&daemon, &unrelated));
    }

    #[test_id(tu1vss0)]
    #[test]
    fn reap_checks_removes_the_fixture_a_stopped_pass_left_and_nothing_else() {
        let _env = testkit::env_read();
        stopped_pass(|daemon, home, group, fixture_up| {
            group.kill();
            assert!(fixture_up(), "the fixture outlives the pass");
            let mut reap = daemon.bounded(testkit::bin_exe("round-vm"));
            reap.arg("reap-checks")
                .env_clear()
                .env("HOME", home)
                .env("PATH", std::env::var_os("PATH").unwrap());
            let reaped = daemon.answer(reap);
            assert!(reaped.status.success(), "{reaped:?}");
        });
    }

    #[test_id(t2k42sy)]
    #[test]
    fn stopping_a_host_pass_removes_its_fixture_and_nothing_else() {
        let _env = testkit::env_read();
        stopped_pass(|_, home, group, _| {
            let pid = group.0.id();
            let start = RealProcs.start_of(pid).unwrap();
            let me = std::process::id();
            std::fs::write(home.join(PASS_GROUP_FILE), format!("{pid} {start} {me}\n")).unwrap();
            LocalRemote {
                home: home.to_path_buf(),
            }
            .stop_pass_of(Some(me));
            let _ = group.0.wait();
        });
    }
}

use std::path::Path;

/// Packs `list`'s paths under `source`, then `overlay`, into `archive`: one entry for each
/// path, the overlay's where both supply it (the daemon refuses an import with a path twice).
fn pack_rootfs(source: &Path, list: &Path, overlay: &Path, archive: &Path) {
    let tar_as_root = |args: &[&std::ffi::OsStr]| {
        let packed = Command::new("tar")
            .args(["--owner=0", "--group=0", "--numeric-owner"])
            .arg("-f")
            .arg(archive)
            .args(args)
            .status()
            .unwrap();
        assert!(packed.success(), "tar {args:?}");
    };
    let mut supplied = std::collections::BTreeSet::new();
    let mut pending = vec![overlay.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            supplied.insert(path.strip_prefix(overlay).unwrap().to_path_buf());
            if path.is_dir() && !path.is_symlink() {
                pending.push(path);
            }
        }
    }
    let kept: Vec<String> = std::fs::read_to_string(list)
        .unwrap()
        .lines()
        .filter(|line| !supplied.contains(Path::new(line.trim_start_matches("./"))))
        .map(str::to_string)
        .collect();
    let kept_list = archive.with_extension("list");
    std::fs::write(&kept_list, kept.join("\n")).unwrap();
    tar_as_root(&[
        "-c".as_ref(),
        "-C".as_ref(),
        source.as_os_str(),
        "--no-recursion".as_ref(),
        "-T".as_ref(),
        kept_list.as_os_str(),
    ]);
    tar_as_root(&[
        "-r".as_ref(),
        "-C".as_ref(),
        overlay.as_os_str(),
        ".".as_ref(),
    ]);
}

/// The fixture's network as `testenv container up` really launches it.
#[cfg(feature = "docker-rootless")]
mod fixture_network {
    use super::check_containers::{docker, done, on_path, run_name, Shared, Tag};
    use super::pack_rootfs;
    use super::{need, Daemon};
    use round_vm::run::{remote_command, BatchJob, REMOTE_SCRIPT};
    use spira_config::container_backend::Backend;
    use spira_config::testenv_network::Network;
    use std::path::Path;
    use std::process::Command;

    /// A checkout whose image tag no other run shares, so importing it replaces nothing.
    fn checkout(tree: &Path, run: &str) {
        let root = testkit::manifest_dir().join("..");
        for rel in spira_config::recipe::TAG_INPUTS {
            let to = tree.join(rel);
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::copy(root.join(rel), to).unwrap();
        }
        let file = tree.join("spira/testenv/Containerfile");
        let mut text = std::fs::read_to_string(&file).unwrap();
        text.push_str(&format!("\nLABEL spira.fixture-network-test={run}\n"));
        std::fs::write(file, text).unwrap();
    }

    /// Busybox that idles, with an init and a login manager that answer yes to `up`.
    fn import(daemon: &Daemon, dir: &Path, name: &str) {
        let bin = dir.join("rootfs/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::copy(on_path("busybox"), bin.join("busybox")).unwrap();
        for applet in ["sh", "sleep", "ls", "cat"] {
            std::os::unix::fs::symlink("busybox", bin.join(applet)).unwrap();
        }
        for yes in ["systemctl", "loginctl", "git", "bash"] {
            testkit::write_exe(bin.join(yes), "#!/bin/sh\nexit 0\n");
        }
        let tar = dir.join("rootfs.tar");
        let packed = Command::new("tar")
            .arg("-C")
            .arg(dir.join("rootfs"))
            .arg("-cf")
            .arg(&tar)
            .arg(".")
            .status()
            .unwrap();
        assert!(packed.success());
        let cmd = r#"CMD ["/bin/sleep","600"]"#;
        let path = "ENV PATH=/bin";
        // Podman's API stops a `rm --force` container with this signal and waits 10 s on one
        // that its init ignores.
        let stop = "STOPSIGNAL SIGKILL";
        let tar = tar.to_str().unwrap();
        done(
            daemon,
            &[
                "import", "--change", cmd, "--change", path, "--change", stop, tar, name,
            ],
        );
    }

    struct Fixture<'a> {
        daemon: &'a Daemon,
        config: std::path::PathBuf,
        dir: std::path::PathBuf,
        name: String,
    }

    impl Fixture<'_> {
        fn testenv(&self, args: &[&str]) -> std::process::Output {
            let mut c = self.daemon.bounded(testkit::bin_exe("testenv"));
            c.arg("container")
                .args(args)
                .env_clear()
                .env("HOME", &self.dir)
                .env("PATH", std::env::var_os("PATH").unwrap())
                .env("SPIRA_HOME", testkit::manifest_dir().join("../spira"))
                .env("SPIRA_TOML", &self.config);
            self.daemon.answer(c)
        }

        fn inside(&self, argv: &[&str]) -> String {
            let mut args = vec!["exec", &self.name];
            args.extend_from_slice(argv);
            done(self.daemon, &args)
        }
    }

    impl Drop for Fixture<'_> {
        fn drop(&mut self) {
            self.testenv(&["down", "--name", &self.name, "--volumes", "--no-grace"]);
            docker(self.daemon, &["rm", "--force", &self.name]);
        }
    }

    /// An ordinary host pass's round config, frozen by the script's own lines over a base
    /// fixture declaring Podman, for a job naming this daemon and the offline profile.
    fn frozen_host_pass_config(daemon: &Daemon, home: &Path) -> String {
        let repo_spira = testkit::manifest_dir().join("../spira");
        let base = std::fs::read_to_string(repo_spira.join("testlib/complete.toml")).unwrap();
        assert!(
            base.contains("\ncontainer_backend = \"podman\"\n"),
            "positive control"
        );
        std::fs::write(home.join("round-base-complete.toml"), base).unwrap();
        let bin = home.join("round-work/target/release");
        std::fs::create_dir_all(&bin).unwrap();
        std::os::unix::fs::symlink(&repo_spira, home.join("round-work/spira")).unwrap();
        std::os::unix::fs::symlink(testkit::bin_exe("spira-config"), bin.join("spira-config"))
            .unwrap();
        testkit::write_exe(
            bin.join("release"),
            "#!/bin/sh\nprintf '%s' \"$SPIRA_TOML\"\n",
        );
        let job = BatchJob {
            host_addr: "mirror".into(),
            mirror_port: 1,
            suites: None,
            maxpar: 1,
            toolchain: None,
            components: vec![],
            cache_home: None,
            testenv_registry: None,
            resume_url: None,
            resume_pass: None,
            setup_alarm_secs: 0,
            cap_secs: 600,
            testenv_limits: "testenv_pids_limit = \"256\"".into(),
            pids_limit: 256,
            testenv_network: Network::Offline,
            testenv_security: spira_config::testenv_security::FixtureSecurity::Builtin,
            tailscale: false,
            post_guard_secs: 0,
            ctr_fit_secs: 5,
            lint: false,
            image_tag: None,
            ssh_log: home.join("ssh.log"),
            round_ref: "refs/rounds/1".into(),
            round_sha: "abc".into(),
            ci_entry: None,
            ci_image: None,
            ci_workdir: None,
            fences: String::new(),
            deny_list: String::new(),
            only: String::new(),
            round_batch: String::new(),
            members: Vec::new(),
            upgrade_members: Vec::new(),
            sccache_endpoint: String::new(),
            check_sccache_endpoint: String::new(),
            container: Backend::parse("docker", &daemon.endpoint).unwrap(),
            cancel: Default::default(),
        };
        let command = remote_command(&job);
        let (_, args) = command.split_once(" launcher ").unwrap();
        let header_from = REMOTE_SCRIPT.find("host_addr=\"$1\"").unwrap();
        let header_to = header_from + REMOTE_SCRIPT[header_from..].find("\nrm -rf").unwrap();
        let from = REMOTE_SCRIPT
            .find("cat > \"$HOME/round-config.toml\"")
            .unwrap();
        let to = REMOTE_SCRIPT.find("\nrelease_red() {").unwrap();
        let check_from = REMOTE_SCRIPT.find("check_round_owned() {").unwrap();
        let check_to = check_from + REMOTE_SCRIPT[check_from..].find("\n}\n").unwrap() + 3;
        let script = format!(
            "set -Eeuo pipefail\nset -- {args}\n{}\nCARGO_HOME=cargo\ncd \"$HOME/round-work\"\nexport SPIRA_TOML=\"$HOME/round-base-complete.toml:$HOME/round-config.toml\"\n{}\nexport SPIRA_TOML SPIRA_HOME=\"$HOME/round-work/spira\" PATH=\"$HOME/round-work/target/release:$PATH\"\n{}check_round_owned\nprintf %s \"$SPIRA_TOML\"",
            &REMOTE_SCRIPT[header_from..header_to],
            &REMOTE_SCRIPT[from..to],
            &REMOTE_SCRIPT[check_from..check_to]
        );
        let out = Command::new("bash")
            .args(["-c", &script])
            .env_clear()
            .env("HOME", home)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    #[test_id(tnyzhe4)]
    #[test]
    fn a_host_passs_fixture_is_on_the_selected_daemon_and_offline_over_a_podman_fixture() {
        let _env = testkit::env_read();
        let daemon = need();
        let run = run_name();
        let shared = Shared::new(&run);
        let tree = shared.0.join("tree");
        checkout(&tree, &run);
        let home = shared.0.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let spec = frozen_host_pass_config(&daemon, &home);

        let reader = |key: &str| {
            let out = Command::new(testkit::bin_exe("spira-config"))
                .args(["get", key])
                .env_clear()
                .env("SPIRA_HOME", testkit::manifest_dir().join("../spira"))
                .env("SPIRA_TOML", &spec)
                .output()
                .unwrap();
            assert!(out.status.success(), "{key}: {out:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        assert_eq!(reader("spira.docker_host"), daemon.endpoint);
        assert_eq!(reader("spira.container_backend"), "docker");
        assert_eq!(reader("spira.testenv_network"), "offline");
        assert_eq!(reader("spira.tailscale"), "false");

        // Podman stands as a recorder ahead of the real one: a pass that chose it shows here.
        let shim = shared.0.join("shim");
        std::fs::create_dir_all(&shim).unwrap();
        let asked = shared.0.join("podman-calls");
        testkit::write_exe(
            shim.join("podman"),
            &format!("#!/bin/sh\necho \"$*\" >> '{}'\nexit 1\n", asked.display()),
        );
        let mut path = shim.clone().into_os_string();
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap());
        let testenv = |args: &[&str]| {
            let mut c = daemon.bounded(testkit::bin_exe("testenv"));
            c.arg("container")
                .args(args)
                .env_clear()
                .env("HOME", &home)
                .env("PATH", &path)
                .env("SPIRA_HOME", testkit::manifest_dir().join("../spira"))
                .env("SPIRA_TOML", &spec);
            daemon.answer(c)
        };
        let tagged = testenv(&["tag", "--tree", tree.to_str().unwrap()]);
        assert!(tagged.status.success(), "{tagged:?}");
        let tag = String::from_utf8_lossy(&tagged.stdout).trim().to_string();
        let image = Tag(&daemon, format!("localhost/spira-testenv:{tag}"));
        import(&daemon, &shared.0, &image.1);

        let fixture = Fixture {
            daemon: &daemon,
            config: spec.clone().into(),
            dir: home.clone(),
            name: run.clone(),
        };
        let up = testenv(&[
            "up",
            "--no-build",
            "--name",
            &fixture.name,
            "--checkout",
            tree.to_str().unwrap(),
        ]);
        assert!(up.status.success(), "{up:?}");
        let listed = done(&daemon, &["ps", "--format", "{{.Names}}"]);
        assert!(listed.lines().any(|n| n == fixture.name), "{listed}");
        assert!(!asked.exists(), "{:?}", std::fs::read_to_string(&asked));
        assert_eq!(
            fixture.inside(&["ls", &format!("{}/class/net", system_paths::SYS)]),
            "lo"
        );
        let _ = Command::new(shim.join("podman")).arg("control").status();
        assert!(asked.exists(), "positive control: the recorder records");
    }

    /// Packages whose files make a userland that boots systemd, a user session and bubblewrap.
    /// The libraries named are those systemd opens at run time, which no linker lists.
    const PACKAGES: &[&str] = &[
        "systemd",
        "libpam-systemd",
        "dbus",
        "dbus-bin",
        "dbus-daemon",
        "dbus-user-session",
        "dbus-system-bus-common",
        "dbus-session-bus-common",
        "bash",
        "coreutils",
        "coreutils-from-uutils",
        "rust-coreutils",
        "gnu-coreutils",
        "bubblewrap",
        "git",
        "libpam-modules",
        "libpam0g",
        "libc-bin",
        "libmount1",
        "libblkid1",
        "libseccomp2",
        "libapparmor1",
        "libaudit1",
        "libkmod2",
        "libcap2",
        "libacl1",
    ];

    /// The words a system program prints; a package or file it does not know adds none.
    fn system(program: &str, args: &[&str]) -> Vec<String> {
        let out = Command::new(program)
            .args(args)
            .env_clear()
            .env("PATH", system_paths::SYSTEM_PATH_MIN)
            .output()
            .unwrap_or_else(|e| panic!("FAULT: need {program} on the system path: {e}"));
        String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .map(str::to_string)
            .collect()
    }

    /// `path` with the merged-/usr links above it resolved, so it lands inside the copy.
    fn real_place(path: &Path) -> Option<std::path::PathBuf> {
        let parent = path.parent()?.canonicalize().ok()?;
        Some(parent.join(path.file_name()?))
    }

    /// Imports this machine's own systemd userland as `name`: a test builds no image.
    fn import_systemd(daemon: &Daemon, name: &str) {
        let top = Path::new(std::path::Component::RootDir.as_os_str());
        let scratch = testkit::TempDir::new("systemd-rootfs");
        // What the machine's files do not carry: the merged-/usr links and a few files of /etc.
        let root = scratch.path().join("overlay");
        let mut wanted = std::collections::BTreeSet::new();
        for package in PACKAGES {
            for file in system("dpkg", &["-L", package]) {
                wanted.insert(std::path::PathBuf::from(file));
            }
        }
        assert!(!wanted.is_empty(), "FAULT: need dpkg's file lists");
        // Of the shared data only the bus's own configuration is read while booting.
        let share = top.join("usr").join("share");
        wanted.retain(|p| {
            (p.is_symlink() || p.is_file())
                && (!p.starts_with(&share) || p.starts_with(share.join("dbus-1")))
        });
        let targets: Vec<_> = wanted
            .iter()
            .filter_map(|p| p.canonicalize().ok())
            .collect();
        wanted.extend(targets);
        let elf = |p: &std::path::PathBuf| {
            let mut magic = [0; 4];
            std::fs::File::open(p)
                .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut magic))
                .is_ok()
                && magic == *b"\x7fELF"
        };
        let elves: Vec<String> = wanted
            .iter()
            .filter(|p| elf(p))
            .map(|p| p.display().to_string())
            .collect();
        for chunk in elves.chunks(200) {
            let args: Vec<&str> = chunk.iter().map(String::as_str).collect();
            for word in system("ldd", &args) {
                let library = std::path::PathBuf::from(word.trim_end_matches(':'));
                if library.is_absolute() && library.is_file() {
                    wanted.extend(library.canonicalize().ok());
                    wanted.insert(library);
                }
            }
        }
        std::fs::create_dir_all(&root).unwrap();
        for link in ["bin", "sbin", "lib", "lib64"] {
            if let Ok(to) = std::fs::read_link(top.join(link)) {
                std::os::unix::fs::symlink(to, root.join(link)).unwrap();
            }
        }
        let listed: std::collections::BTreeSet<String> = wanted
            .iter()
            .filter_map(|p| real_place(p))
            .filter(|p| p.is_symlink() || p.is_file())
            .map(|p| p.strip_prefix(top).unwrap().display().to_string())
            .collect();
        let list = scratch.path().join("files");
        std::fs::write(&list, listed.into_iter().collect::<Vec<_>>().join("\n")).unwrap();
        for made in [
            "etc/pam.d",
            "etc/systemd/system",
            "proc",
            "sys",
            "dev",
            "run",
            "tmp",
            "var/lib",
            "var/log",
            "root",
            "home/spirauser",
            "workspace",
        ] {
            std::fs::create_dir_all(root.join(made)).unwrap();
        }
        let pam = "account required pam_permit.so\nsession required pam_permit.so\nsession optional pam_systemd.so\n";
        for (file, text) in [
            ("etc/passwd", "root:x:0:0:root:/root:/usr/bin/bash\nspirauser:x:1001:1001::/home/spirauser:/usr/bin/bash\nmessagebus:x:101:101::/nonexistent:/usr/sbin/nologin\n"),
            ("etc/group", "root:x:0:\nspirauser:x:1001:\nmessagebus:x:101:\ntty:x:5:\nutmp:x:43:\nshadow:x:42:\n"),
            ("etc/shadow", "root:*:1::::::\nspirauser:*:1::::::\nmessagebus:*:1::::::\n"),
            ("etc/nsswitch.conf", "passwd: files\ngroup: files\nshadow: files\n"),
            ("etc/pam.d/systemd-user", pam),
            ("etc/pam.d/other", pam),
        ] {
            std::fs::write(root.join(file), text).unwrap();
        }
        let tar = scratch.path().join("rootfs.tar");
        pack_rootfs(top, &list, &root, &tar);
        let init = r#"CMD ["/usr/lib/systemd/systemd"]"#;
        let path = "ENV PATH=/usr/sbin:/usr/bin:/sbin:/bin";
        let tar = tar.to_str().unwrap();
        // systemd ignores SIGTERM: without its own signal a removal waits out the stop timeout.
        let stop = "STOPSIGNAL SIGRTMIN+3";
        done(
            daemon,
            &[
                "import", "--change", init, "--change", path, "--change", stop, tar, name,
            ],
        );
    }

    #[test_id(tyxodln)]
    #[test]
    fn a_fixture_under_a_privileged_site_value_boots_a_user_session_in_which_bwrap_runs() {
        let _env = testkit::env_read();
        let daemon = need();
        let run = run_name();
        let shared = Shared::new(&run);
        let tree = shared.0.join("tree");
        checkout(&tree, &run);
        let home = shared.0.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let at = |leaf: &str| home.join(leaf).display().to_string();
        let Backend::Docker { endpoint } =
            Backend::parse("docker", &daemon.endpoint).expect("the daemon's own endpoint")
        else {
            unreachable!()
        };
        let config = testkit::config_fixture::fixture(
            &testkit::manifest_dir().join("../spira"),
            &home,
            &[
                ("SPIRA_CONTAINER_BACKEND", "docker"),
                ("SPIRA_DOCKER_HOST", &endpoint),
                ("SPIRA_TESTENV_FIXTURE_SECURITY", r#"["--privileged"]"#),
                ("SPIRA_TESTENV_PIDS_LIMIT", "4096"),
                ("SPIRA_TESTENV_SCRATCH_ROOT", &at("scratch")),
                ("SPIRA_RUN", &at("run")),
            ],
        );
        // Dropped after the fixture: an image still in use is not removed.
        let image;
        let fixture = Fixture {
            daemon: &daemon,
            config,
            dir: home.clone(),
            name: run.clone(),
        };
        let tagged = fixture.testenv(&["tag", "--tree", tree.to_str().unwrap()]);
        assert!(tagged.status.success(), "{tagged:?}");
        let tag = String::from_utf8_lossy(&tagged.stdout).trim().to_string();
        image = Tag(&daemon, format!("localhost/spira-testenv:{tag}"));
        import_systemd(&daemon, &image.1);

        let up = fixture.testenv(&[
            "up",
            "--no-build",
            "--name",
            &fixture.name,
            "--checkout",
            tree.to_str().unwrap(),
        ]);
        assert!(up.status.success(), "{up:?}");
        let privileged = done(
            &daemon,
            &["inspect", "--format", "{{.HostConfig.Privileged}}", &run],
        );
        assert_eq!(privileged, "true");
        let inside = |argv: &[&str]| {
            let mut args = vec!["exec", "--name", &fixture.name, "--user", "spirauser"];
            args.extend_from_slice(argv);
            fixture.testenv(&args)
        };
        let session = inside(&["systemctl", "--user", "is-system-running", "--wait"]);
        let state = String::from_utf8_lossy(&session.stdout).trim().to_string();
        assert!(["running", "degraded"].contains(&&*state), "{session:?}");
        let bwrap = inside(&[
            "bwrap",
            "--unshare-user",
            "--unshare-pid",
            "--ro-bind",
            "/",
            "/",
            "--proc",
            system_paths::PROC,
            "true",
        ]);
        assert!(bwrap.status.success(), "{bwrap:?}");
    }

    /// The interfaces and the default routes a fixture brought up under `profile` sees.
    fn network_under(daemon: &Daemon, dir: &Path, run: &str, profile: &str) -> (String, usize) {
        let home = dir.join(profile);
        std::fs::create_dir_all(&home).unwrap();
        let at = |leaf: &str| home.join(leaf).display().to_string();
        let Backend::Docker { endpoint } =
            Backend::parse("docker", &daemon.endpoint).expect("the daemon's own endpoint")
        else {
            unreachable!()
        };
        let config = testkit::config_fixture::fixture(
            &testkit::manifest_dir().join("../spira"),
            &home,
            &[
                ("SPIRA_CONTAINER_BACKEND", "docker"),
                ("SPIRA_DOCKER_HOST", &endpoint),
                ("SPIRA_TESTENV_NETWORK", profile),
                ("SPIRA_TESTENV_PIDS_LIMIT", "256"),
                ("SPIRA_TESTENV_SCRATCH_ROOT", &at("scratch")),
                ("SPIRA_RUN", &at("run")),
            ],
        );
        let fixture = Fixture {
            daemon,
            config,
            dir: home.clone(),
            name: format!("{run}-{profile}"),
        };
        let tree = dir.join("tree");
        let up = fixture.testenv(&[
            "up",
            "--no-build",
            "--name",
            &fixture.name,
            "--checkout",
            tree.to_str().unwrap(),
        ]);
        assert!(up.status.success(), "{profile}: {up:?}");
        let interfaces = fixture.inside(&["ls", &format!("{}/class/net", system_paths::SYS)]);
        let routes = fixture.inside(&["cat", &format!("{}/net/route", system_paths::PROC)]);
        let defaults = routes
            .lines()
            .skip(1)
            .filter(|l| l.split_whitespace().nth(1) == Some("00000000"))
            .count();
        (interfaces, defaults)
    }

    #[test_id(ttwl0fa)]
    #[test]
    fn an_offline_fixture_has_only_loopback_and_no_default_route() {
        let _env = testkit::env_read();
        let daemon = need();
        let run = run_name();
        let shared = Shared::new(&run);
        let tree = shared.0.join("tree");
        checkout(&tree, &run);
        let tagger = Command::new(testkit::bin_exe("testenv"))
            .args(["container", "tag", "--tree"])
            .arg(&tree)
            .env_clear()
            .env("HOME", &shared.0)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("SPIRA_TOML", {
                testkit::config_fixture::fixture(
                    &testkit::manifest_dir().join("../spira"),
                    &shared.0,
                    &[],
                )
            })
            .env("SPIRA_HOME", testkit::manifest_dir().join("../spira"))
            .output()
            .unwrap();
        assert!(tagger.status.success(), "{tagger:?}");
        let tag = String::from_utf8_lossy(&tagger.stdout).trim().to_string();
        let image = Tag(&daemon, format!("localhost/spira-testenv:{tag}"));
        import(&daemon, &shared.0, &image.1);

        let (interfaces, defaults) = network_under(&daemon, &shared.0, &run, "default");
        assert!(
            interfaces.lines().any(|i| i != "lo"),
            "positive control: {interfaces}"
        );
        assert_eq!(defaults, 1, "positive control");

        let (interfaces, defaults) = network_under(&daemon, &shared.0, &run, "offline");
        assert_eq!(interfaces, "lo");
        assert_eq!(defaults, 0);
    }
}

mod rootfs_packing {
    use super::pack_rootfs;
    use std::path::Path;
    use std::process::Command;

    fn write(root: &Path, file: &str, text: &str) {
        let at = root.join(file);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(at, text).unwrap();
    }

    #[test_id(taifezp)]
    #[test]
    fn a_path_both_the_host_and_the_overlay_supply_is_packed_once_with_the_overlays_bytes() {
        let scratch = testkit::TempDir::new("rootfs-packing");
        let (host, overlay) = (scratch.path().join("host"), scratch.path().join("overlay"));
        write(&host, "etc/pam.d/systemd-user", "host pam\n");
        write(&host, "etc/host-only", "host only\n");
        write(&overlay, "etc/pam.d/systemd-user", "overlay pam\n");
        write(&overlay, "etc/overlay-only", "overlay only\n");
        write(&host, "lib", "host file where the overlay has a link\n");
        std::os::unix::fs::symlink("usr/lib", overlay.join("lib")).unwrap();
        std::fs::create_dir_all(host.join("etc/systemd/system")).unwrap();
        std::fs::create_dir_all(overlay.join("etc/systemd/system")).unwrap();
        let list = scratch.path().join("files");
        std::fs::write(
            &list,
            "etc/pam.d/systemd-user\netc/host-only\nlib\netc/systemd/system",
        )
        .unwrap();
        let archive = scratch.path().join("rootfs.tar");
        pack_rootfs(&host, &list, &overlay, &archive);

        let listed = Command::new("tar")
            .arg("-tf")
            .arg(&archive)
            .output()
            .unwrap();
        assert!(listed.status.success(), "{listed:?}");
        let mut seen = std::collections::BTreeMap::<String, Vec<String>>::new();
        for name in String::from_utf8_lossy(&listed.stdout).lines() {
            let path = name.trim_start_matches("./").trim_end_matches('/');
            seen.entry(path.to_string())
                .or_default()
                .push(name.to_string());
        }
        for (path, names) in &seen {
            assert_eq!(
                names.len(),
                1,
                "{path} is present {} times: {names:?}",
                names.len()
            );
        }
        let out = scratch.path().join("out");
        std::fs::create_dir(&out).unwrap();
        let unpacked = Command::new("tar")
            .arg("-xf")
            .arg(&archive)
            .arg("-C")
            .arg(&out)
            .status()
            .unwrap();
        assert!(unpacked.success());
        assert_eq!(
            std::fs::read_link(out.join("lib")).unwrap(),
            Path::new("usr/lib"),
            "lib"
        );
        for (file, text) in [
            ("etc/pam.d/systemd-user", "overlay pam\n"),
            ("etc/host-only", "host only\n"),
            ("etc/overlay-only", "overlay only\n"),
        ] {
            assert_eq!(
                std::fs::read_to_string(out.join(file)).unwrap(),
                text,
                "{file}"
            );
        }
    }
}
