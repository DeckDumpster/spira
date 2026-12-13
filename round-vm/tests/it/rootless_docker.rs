//! A real rootless Docker daemon. A test that needs one is gated
//! `#[cfg(feature = "docker-rootless")]`, which only a round's run enables, and takes it from
//! [`need`]; with no such daemon it faults, never skips.

use spira_config::container_backend::{Backend, BACKEND_KEY, CLIENT_ENV, DOCKER_HOST_KEY};
use std::process::Command;

const NEED: &str = "docker-rootless";
const PROBE_SECS: &str = "30";

#[derive(Debug)]
pub struct Daemon {
    pub endpoint: String,
}

impl Daemon {
    /// `docker -H <endpoint>`, with the client's own daemon selectors removed.
    #[cfg_attr(not(feature = "docker-rootless"), allow(dead_code))]
    pub fn command(&self) -> Command {
        client(Command::new("docker"), &self.endpoint)
    }
}

fn client(mut c: Command, endpoint: &str) -> Command {
    for k in CLIENT_ENV {
        c.env_remove(k);
    }
    c.args(["-H", endpoint]);
    c
}

/// The daemon's `SecurityOptions`, or why it gave none.
fn security_options(endpoint: &str) -> Result<String, String> {
    let mut c = Command::new("timeout");
    c.args([PROBE_SECS, "docker"]);
    let out = client(c, endpoint)
        .args(["info", "--format", "{{json .SecurityOptions}}"])
        .output()
        .map_err(|e| format!("the client cannot be run: {e}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    Err(format!(
        "the daemon does not answer ({}: {})",
        out.status,
        err.trim().lines().last().unwrap_or("no error text")
    ))
}

/// The rootless daemon the two declared values name, or the line the test faults with.
pub fn find(
    backend: &str,
    docker_host: &str,
    probe: impl FnOnce(&str) -> Result<String, String>,
) -> Result<Daemon, String> {
    let fault = |cause: String| {
        let at = if docker_host.is_empty() {
            "(unset)"
        } else {
            docker_host
        };
        format!("FAULT: need {NEED}: docker at {at}: {cause}")
    };
    let endpoint = match Backend::parse(backend, docker_host) {
        Ok(Backend::Docker { endpoint }) => endpoint,
        Ok(Backend::Podman) => return Err(fault(format!("{BACKEND_KEY} is podman, not docker"))),
        Err(e) => return Err(fault(e)),
    };
    let options = probe(&endpoint).map_err(fault)?;
    if !options.contains("name=rootless") {
        return Err(fault(format!(
            "the daemon is not rootless: {}",
            options.trim()
        )));
    }
    Ok(Daemon { endpoint })
}

#[cfg_attr(not(feature = "docker-rootless"), allow(dead_code))]
pub fn need() -> Daemon {
    let var = |k| std::env::var(k).unwrap_or_default();
    find(&var(BACKEND_KEY), &var(DOCKER_HOST_KEY), security_options)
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

#[test_id(t7gjr2d)]
#[test]
fn a_missing_or_rootful_daemon_faults_naming_the_need_the_endpoint_and_the_cause() {
    let rootless = |_: &str| Ok(r#"["name=rootless"]"#.to_string());
    let rootful = |_: &str| Ok(r#"["name=seccomp,profile=builtin"]"#.to_string());
    let silent = |_: &str| Err("the daemon does not answer".to_string());
    for (line, cause) in [
        (find("", "", rootless), "SPIRA_CONTAINER_BACKEND"),
        (find("podman", "", rootless), "is podman"),
        (find("docker", "", rootless), "SPIRA_DOCKER_HOST is not set"),
        (find("docker", ENDPOINT, silent), "does not answer"),
        (find("docker", ENDPOINT, rootful), "not rootless"),
    ] {
        let line = line.unwrap_err();
        assert!(
            line.starts_with("FAULT: need docker-rootless: docker at "),
            "{line}"
        );
        assert!(line.contains(cause), "{line}");
    }
    let line = find("docker", ENDPOINT, rootful).unwrap_err();
    assert!(line.contains(ENDPOINT), "{line}");
    assert_eq!(
        find("docker", ENDPOINT, rootless).unwrap().endpoint,
        ENDPOINT
    );
}

#[test_id(tvjhrvy)]
#[test]
fn the_real_probe_of_an_endpoint_with_no_daemon_faults_rather_than_passing() {
    let _env = testkit::env_read();
    let line = find("docker", ENDPOINT, security_options).unwrap_err();
    assert!(line.contains(NEED) && line.contains(ENDPOINT), "{line}");
}

/// The environment the test sandbox hands a test, as its own `--print-args` states it.
fn sandboxed_env(vars: &[(&str, &str)]) -> String {
    let runner = testkit::manifest_dir().join("../tools/test-sandbox/runner");
    let out = Command::new("bash")
        .arg(runner)
        .args(["--print-args", "--around", "bash"])
        .env_remove("SPIRA_TEST_DOCKER_HOST")
        .env_remove(DOCKER_HOST_KEY)
        .envs(vars.iter().copied())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test_id(togrycq)]
#[test]
fn the_sandbox_hands_in_the_rounds_daemon_and_never_the_callers_own() {
    let _env = testkit::env_read();
    let host = sandboxed_env(&[(DOCKER_HOST_KEY, "unix:///host/docker.sock")]);
    assert!(!host.contains(DOCKER_HOST_KEY), "{host}");
    let round = sandboxed_env(&[("SPIRA_TEST_DOCKER_HOST", ENDPOINT)]);
    for (k, v) in [(BACKEND_KEY, "docker"), (DOCKER_HOST_KEY, ENDPOINT)] {
        assert!(round.contains(&format!("--setenv\n{k}\n{v}\n")), "{round}");
    }
}

#[test_id(t28pa48)]
#[test]
fn the_round_hands_its_integration_tests_the_daemon_its_image_starts_and_compiles_them_in() {
    let _env = testkit::env_read();
    let endpoint = system_paths::round_docker_host!();
    let recipe = include_str!("../../ami-setup.sh");
    let home = "docker_home=/var/lib/spira-docker";
    assert!(
        recipe.contains(home) && recipe.contains("docker_sock=\"$docker_home/sock/docker.sock\"")
    );
    assert_eq!(endpoint, "unix:///var/lib/spira-docker/sock/docker.sock");
    for script in [
        round_vm::run::REMOTE_SCRIPT,
        round_vm::spool::REMOTE_ATTR_SCRIPT,
    ] {
        assert!(script.contains(&format!("export SPIRA_TEST_DOCKER_HOST={endpoint}")));
        assert!(script.contains("--features round-vm/docker-rootless"));
    }
}
