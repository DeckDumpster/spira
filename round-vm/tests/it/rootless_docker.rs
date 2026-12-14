//! A real rootless Docker daemon. A test that needs one is gated
//! `#[cfg(feature = "docker-rootless")]`, which only a round's run enables, and takes it from
//! [`need`]; with no such daemon it faults, never skips.

use round_vm::host::{reply, Client};
use spira_config::container_backend::{Backend, BACKEND_KEY, CLIENT_ENV, DOCKER_HOST_KEY};
use std::process::Command;

const NEED: &str = "docker-rootless";

#[derive(Debug)]
pub struct Daemon {
    pub endpoint: String,
    /// No other client uses the daemon while this lives.
    _held: Option<Held>,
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
    let info = daemon
        .command()
        .args(["info", "--format", "{{json .SecurityOptions}}"])
        .output()
        .unwrap();
    let options = String::from_utf8_lossy(&info.stdout);
    assert!(options.contains("name=rootless"), "{options} {info:?}");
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

#[test_id(togrycq)]
#[test]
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

/// The entry against the daemon itself: what a cut and a cancelled check leave on it.
#[cfg(feature = "docker-rootless")]
mod check_containers {
    use super::{need, Daemon};
    use round_vm::policy_run::executor_entry;
    use spira_config::check_policy::{CheckPolicy, RoundRun};
    use spira_config::container_backend::{BACKEND_KEY, DOCKER_HOST_KEY};
    use std::io::BufRead;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    const MARKER: &str = "round-vm-cut-check";

    fn docker(daemon: &Daemon, args: &[&str]) -> std::process::Output {
        daemon.command().args(args).output().unwrap()
    }

    fn done(daemon: &Daemon, args: &[&str]) -> String {
        let o = docker(daemon, args);
        assert!(o.status.success(), "docker {args:?}: {o:?}");
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    /// A directory the daemon, outside the test sandbox, can mount: the sandbox's `/tmp` is its
    /// own, the build directory is not.
    struct Shared(PathBuf);

    impl Shared {
        fn new() -> Shared {
            let target = std::env::current_exe().unwrap();
            let dir = target
                .ancestors()
                .nth(3)
                .unwrap()
                .join(format!("round-vm-cut-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Shared(dir)
        }
    }

    impl Drop for Shared {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// An image of the host's static busybox, loaded into the daemon, under its digest.
    fn image(daemon: &Daemon, dir: &Path) -> String {
        let busybox = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|d| d.join("busybox"))
            .find(|p| p.is_file())
            .unwrap_or_else(|| panic!("FAULT: need a static busybox to make a test image from"));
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
        let name = "localhost/round-vm-cut-check";
        done(daemon, &["import", tar.to_str().unwrap(), name]);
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
        digests
            .into_iter()
            .next()
            .unwrap_or_else(|| done(daemon, &["image", "inspect", "--format", "{{.Id}}", name]))
    }

    struct Unrelated<'a>(&'a Daemon, String);

    impl Drop for Unrelated<'_> {
        fn drop(&mut self) {
            docker(self.0, &["kill", &self.1]);
            docker(self.0, &["rm", "--force", &self.1]);
        }
    }

    fn running(daemon: &Daemon, id: &str) -> bool {
        done(daemon, &["inspect", "--format", "{{.State.Running}}", id]) == "true"
    }

    fn held(daemon: &Daemon, id: &str) -> bool {
        let o = docker(daemon, &["container", "inspect", "--format", "{{.Id}}", id]);
        let said = String::from_utf8_lossy(&o.stderr).to_lowercase();
        assert!(
            o.status.success() || said.contains("no such"),
            "the daemon cannot say whether it holds {id}: {o:?}"
        );
        o.status.success()
    }

    /// The check's container, as the daemon reports it starting; `None` when no such start
    /// comes within the cap, which only bounds a pass that never launched its check.
    fn started(daemon: &Daemon, since: u64) -> Option<String> {
        let mut events = daemon
            .command()
            .args(["events", "--since", &since.to_string()])
            .args(["--filter", "event=start", "--format", "{{.Actor.ID}}"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = std::io::BufReader::new(events.stdout.take().unwrap()).lines();
        let (tx, rx) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            for id in lines.map_while(Result::ok) {
                if tx.send(id).is_err() {
                    break;
                }
            }
        });
        let id = std::iter::from_fn(|| rx.recv_timeout(std::time::Duration::from_secs(60)).ok())
            .find(|id| {
                let o = docker(daemon, &["inspect", "--format", "{{json .Config.Cmd}}", id]);
                String::from_utf8_lossy(&o.stdout).contains(MARKER)
            });
        let _ = events.kill();
        let _ = events.wait();
        drop(rx);
        let _ = reader.join();
        id
    }

    fn policy(image: &str, timeout: &str) -> RoundRun {
        let pinned = format!("img@sha256:{}", "1".repeat(64));
        let check = serde_json::to_string(&format!(
            ": {MARKER}; trap '' TERM; while :; do sleep 1; done"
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
                .env("HOME", &self.dir)
                .env("PATH", std::env::var_os("PATH").unwrap())
                .env(BACKEND_KEY, "docker")
                .env(DOCKER_HOST_KEY, &self.daemon.endpoint)
                .env("pids_limit", "100");
            c
        }

        fn pass(&self, run: &RoundRun) -> (testkit::ChildGuard, u64) {
            let since = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            let mut c = self.command("bash".as_ref());
            c.args(["-c", &format!("umask 022\n{}", executor_entry(run))])
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            (testkit::ChildGuard::spawn(&mut c), since)
        }

        fn never_started(&self) -> String {
            panic!(
                "the check never started: {} / {}",
                self.result("check.slow.out"),
                self.result("isolation.refused")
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

    #[test_id(tfoktvy)]
    #[test]
    fn a_cut_or_cancelled_check_leaves_no_container_on_the_daemon_and_keeps_any_other() {
        let _env = testkit::env_read();
        let daemon = need();
        let shared = Shared::new();
        let image = image(&daemon, &shared.0);
        let unrelated = Unrelated(
            &daemon,
            done(
                &daemon,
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

        let cut = Home::new(&daemon, &shared.0, "cut");
        let (mut pass, since) = cut.pass(&policy(&image, "timeout = 1\n"));
        let id = started(&daemon, since).unwrap_or_else(|| cut.never_started());
        pass.wait();
        let result = cut.result("check.slow.result");
        let words: Vec<&str> = result.split_whitespace().collect();
        assert!(
            matches!(words[..], ["fault", _, "124" | "137"]),
            "{result} / {} / {}",
            cut.result("check.slow.out"),
            cut.result("isolation.refused")
        );
        assert!(
            !held(&daemon, &id),
            "the cut check's container {id} is left"
        );
        assert_eq!(cut.result("check.slow.unremoved"), "");
        assert!(running(&daemon, &unrelated.1));

        let cancelled = Home::new(&daemon, &shared.0, "cancelled");
        let (mut pass, since) = cancelled.pass(&policy(&image, ""));
        let id = started(&daemon, since).unwrap_or_else(|| cancelled.never_started());
        // What an executor's `stop` does: end the pass's processes, then remove what they left.
        pass.kill();
        assert!(running(&daemon, &id), "the container outlives its client");
        let reaped = cancelled
            .command(testkit::bin_exe("round-vm").as_os_str())
            .arg("reap-checks")
            .output()
            .unwrap();
        let left = held(&daemon, &id);
        if left {
            docker(&daemon, &["rm", "--force", &id]);
        }
        assert!(!left, "the cancelled check's container is left: {reaped:?}");
        // The daemon's own answer for an ID it no longer holds is what confirms a removal.
        assert!(reaped.status.success(), "{reaped:?}");
        assert!(running(&daemon, &unrelated.1));
    }
}
