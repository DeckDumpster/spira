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
    })
}

#[cfg_attr(not(feature = "docker-rootless"), allow(dead_code))]
pub fn need() -> Daemon {
    let var = |k| std::env::var(k).unwrap_or_default();
    find(&var(BACKEND_KEY), &var(DOCKER_HOST_KEY), Client::of)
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

/// The test sandbox's own `--print-args`, the statement of the environment it hands a test.
fn sandboxed(vars: &[(&str, &str)]) -> std::process::Output {
    let runner = testkit::manifest_dir().join("../tools/test-sandbox/runner");
    Command::new("bash")
        .arg(runner)
        .args(["--print-args", "--around", "bash"])
        .env_remove("SPIRA_TEST_DOCKER_HOST")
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
