//! The dedicated test daemon of a Docker-backend host: the operator's own rootless daemon at
//! `SPIRA_TEST_DOCKER_SOCKET`, which Spira never starts. Installing or switching a host under
//! that backend first proves the endpoint answers as a rootless daemon other than the one that
//! starts ordinary fixtures; only then is the Podman unit dropped.

use spira_config::container_backend::{test_docker_socket, DOCKER_HOST_KEY, TEST_SOCKET_KEY};

const PROBE_SECS: &str = "15";
const CPU_PROBE_CPUS: &str = "0.5";
const CPU_PROBE_QUOTA: &str = "50000 100000";

/// The endpoints a Docker-backend host declares, as data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockerTest {
    /// `SPIRA_TEST_DOCKER_SOCKET` as declared, possibly empty.
    pub declared_socket: String,
    pub run: String,
    /// `SPIRA_DOCKER_HOST`, a `unix://` endpoint.
    pub fixture_endpoint: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonInfo {
    pub id: String,
    pub root_dir: String,
    pub security_options: String,
}

pub trait DaemonProbe {
    /// `docker info` of the daemon at `endpoint` (a `unix://` URL).
    fn info(&self, endpoint: &str) -> Result<DaemonInfo, String>;
    /// The `cpu.max` a container started with `--cpus 0.5` on an image already on the daemon
    /// reads; never pulls.
    fn cpu_max(&self, endpoint: &str) -> Result<String, String>;
}

/// The probe of a context that never checks the endpoint; reaching it is a bug.
pub struct Unprobed;

impl DaemonProbe for Unprobed {
    fn info(&self, endpoint: &str) -> Result<DaemonInfo, String> {
        Err(format!("no probe was supplied for {endpoint}"))
    }

    fn cpu_max(&self, endpoint: &str) -> Result<String, String> {
        Err(format!("no probe was supplied for {endpoint}"))
    }
}

pub struct DockerCli;

impl DockerCli {
    fn run(endpoint: &str, args: &[&str]) -> Result<String, String> {
        let mut c = spira_config::bounded::bounded_for("docker", PROBE_SECS);
        for k in spira_config::container_backend::CLIENT_ENV {
            c.env_remove(k);
        }
        let o = c
            .arg("-H")
            .arg(endpoint)
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("the docker client is not runnable: {e}"))?;
        if !o.status.success() {
            let err = String::from_utf8_lossy(&o.stderr);
            let last = err.lines().last().unwrap_or("").trim();
            return Err(format!("{}: {last}", o.status));
        }
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    }
}

impl DaemonProbe for DockerCli {
    fn cpu_max(&self, endpoint: &str) -> Result<String, String> {
        let images = Self::run(endpoint, &["image", "ls", "--format", "{{.ID}}"])?;
        let ids: Vec<&str> = images
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if ids.is_empty() {
            return Err(
                "the daemon holds no image to probe with, and the probe never pulls".into(),
            );
        }
        let name = format!("spira-cpu-probe-{}", std::process::id());
        let cpu_max = format!("{}/cpu.max", system_paths::SYS_FS_CGROUP);
        let mut last = String::new();
        for image in ids {
            match Self::run(
                endpoint,
                &[
                    "run",
                    "--rm",
                    "--name",
                    &name,
                    "--pull",
                    "never",
                    "--network",
                    "none",
                    "--cpus",
                    CPU_PROBE_CPUS,
                    "--entrypoint",
                    "cat",
                    image,
                    &cpu_max,
                ],
            ) {
                Ok(m) => return Ok(m),
                Err(e) => {
                    let _ = Self::run(endpoint, &["rm", "-f", &name]);
                    last = e;
                }
            }
        }
        Err(last)
    }

    fn info(&self, endpoint: &str) -> Result<DaemonInfo, String> {
        let mut c = spira_config::bounded::bounded_for("docker", PROBE_SECS);
        for k in spira_config::container_backend::CLIENT_ENV {
            c.env_remove(k);
        }
        let o = c
            .arg("-H")
            .arg(endpoint)
            .args([
                "info",
                "--format",
                "{{.ID}}|{{.DockerRootDir}}|{{.SecurityOptions}}",
            ])
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("the docker client is not runnable: {e}"))?;
        if !o.status.success() {
            let err = String::from_utf8_lossy(&o.stderr);
            let last = err.lines().last().unwrap_or("").trim();
            return Err(format!("no answer ({}: {last})", o.status));
        }
        parse_info(&String::from_utf8_lossy(&o.stdout))
    }
}

fn parse_info(out: &str) -> Result<DaemonInfo, String> {
    let mut parts = out.trim().splitn(3, '|');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(id), Some(root_dir), Some(security_options)) => Ok(DaemonInfo {
            id: id.into(),
            root_dir: root_dir.into(),
            security_options: security_options.into(),
        }),
        _ => Err(format!(
            "an answer that is not docker info: {:?}",
            out.trim()
        )),
    }
}

fn unix_path(endpoint: &str) -> &str {
    endpoint.strip_prefix("unix://").unwrap_or(endpoint)
}

fn way_through(socket: &str) -> String {
    format!("start a dedicated rootless daemon at {socket}, or declare one in {TEST_SOCKET_KEY}, then re-run")
}

/// `Ok` when the declared test endpoint is a rootless daemon distinct from the fixture daemon.
pub fn validate(t: &DockerTest, probe: &dyn DaemonProbe) -> Result<(), String> {
    if t.declared_socket.trim().is_empty() {
        return Err(format!(
            "{TEST_SOCKET_KEY} is empty: a docker backend has no Spira-run test daemon, so it needs the path of your dedicated rootless daemon's spira-test-docker.sock; declare it, then re-run"
        ));
    }
    let socket = test_docker_socket(&t.declared_socket, &t.run)?;
    if socket == unix_path(&t.fixture_endpoint) {
        return Err(format!(
            "{TEST_SOCKET_KEY} = {socket} is the endpoint {DOCKER_HOST_KEY} names: the test daemon must be a different daemon; {}",
            way_through(&socket)
        ));
    }
    let endpoint = format!("unix://{socket}");
    let test = probe.info(&endpoint).map_err(|e| {
        format!(
            "{TEST_SOCKET_KEY} = {socket}: docker info got {e}; {}",
            way_through(&socket)
        )
    })?;
    if !test.security_options.contains("name=rootless") {
        return Err(format!(
            "{TEST_SOCKET_KEY} = {socket}: docker info answered SecurityOptions {} without name=rootless; {}",
            test.security_options,
            way_through(&socket)
        ));
    }
    let fixture = probe.info(&t.fixture_endpoint).map_err(|e| {
        format!(
            "{DOCKER_HOST_KEY} = {}: docker info got {e}, so {TEST_SOCKET_KEY} cannot be shown to be a different daemon; start it, then re-run",
            t.fixture_endpoint
        )
    })?;
    if test.id == fixture.id || test.root_dir == fixture.root_dir {
        return Err(format!(
            "{TEST_SOCKET_KEY} = {socket} answers as the daemon at {DOCKER_HOST_KEY} = {} (ID {}, DockerRootDir {}): the test daemon needs its own ID and data root; {}",
            t.fixture_endpoint,
            test.id,
            test.root_dir,
            way_through(&socket)
        ));
    }
    let fix = "delegate cpu to the daemon user's systemd manager (Delegate=cpu in a user@.service drop-in), restart the daemon, then re-run";
    match probe.cpu_max(&endpoint) {
        Ok(m) if m.trim() == CPU_PROBE_QUOTA => Ok(()),
        Ok(m) => Err(format!(
            "{TEST_SOCKET_KEY} = {socket}: a container started with --cpus {CPU_PROBE_CPUS} read cpu.max {:?}, not {CPU_PROBE_QUOTA:?}: the cpu controller is not delegated to this daemon; {fix}",
            m.trim()
        )),
        Err(e) => Err(format!(
            "{TEST_SOCKET_KEY} = {socket}: the --cpus {CPU_PROBE_CPUS} probe container could not run, so the cpu controller cannot be shown present (last error: {e}); {fix}, with an image loaded on the daemon"
        )),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    /// The endpoints of one fixture host, under a scratch directory.
    pub struct Paths {
        _dir: testkit::TempDir,
        pub test_sock: String,
        pub podman_sock: String,
        pub fixture: String,
    }

    impl Paths {
        pub fn new() -> Paths {
            let dir = testkit::TempDir::new("test-daemon-paths");
            let root = dir.path().display().to_string();
            Paths {
                test_sock: format!(
                    "{root}/{}",
                    spira_config::container_backend::TEST_SOCKET_NAME
                ),
                podman_sock: format!("{root}/podman.sock"),
                fixture: format!("unix://{root}/docker.sock"),
                _dir: dir,
            }
        }

        pub fn test_endpoint(&self) -> String {
            format!("unix://{}", self.test_sock)
        }

        pub fn declared(&self, socket: &str) -> DockerTest {
            DockerTest {
                declared_socket: socket.into(),
                run: "run".into(),
                fixture_endpoint: self.fixture.clone(),
            }
        }

        pub fn healthy(&self) -> Stub {
            let mut s = Stub::default();
            s.answers.insert(
                self.test_endpoint(),
                Ok(info("T", "data/test", "[name=seccomp name=rootless]")),
            );
            s.answers.insert(
                self.fixture.clone(),
                Ok(info("F", "data/fixture", "[name=rootless]")),
            );
            s.cpu
                .insert(self.test_endpoint(), Ok("50000 100000\n".into()));
            s
        }
    }

    #[derive(Default)]
    pub struct Stub {
        pub answers: BTreeMap<String, Result<DaemonInfo, String>>,
        pub cpu: BTreeMap<String, Result<String, String>>,
        pub calls: RefCell<Vec<String>>,
    }

    impl DaemonProbe for Stub {
        fn info(&self, endpoint: &str) -> Result<DaemonInfo, String> {
            self.calls.borrow_mut().push(endpoint.into());
            self.answers
                .get(endpoint)
                .cloned()
                .unwrap_or_else(|| Err("no answer".into()))
        }

        fn cpu_max(&self, endpoint: &str) -> Result<String, String> {
            self.cpu
                .get(endpoint)
                .cloned()
                .unwrap_or_else(|| Err("no answer".into()))
        }
    }

    pub fn info(id: &str, root: &str, sec: &str) -> DaemonInfo {
        DaemonInfo {
            id: id.into(),
            root_dir: root.into(),
            security_options: sec.into(),
        }
    }

    #[test_id(thyhuuv)]
    #[test]
    fn a_rootless_daemon_of_its_own_passes() {
        let p = Paths::new();
        assert_eq!(validate(&p.declared(&p.test_sock), &p.healthy()), Ok(()));
    }

    #[test_id(t9ekuhs)]
    #[test]
    fn an_empty_declaration_is_refused_without_probing() {
        let p = Paths::new();
        let s = p.healthy();
        let e = validate(&p.declared(""), &s).unwrap_err();
        assert!(e.contains(TEST_SOCKET_KEY) && e.contains("empty"), "{e}");
        assert!(s.calls.borrow().is_empty());
    }

    #[test_id(tercvpv)]
    #[test]
    fn a_socket_the_config_refuses_is_refused_naming_the_key() {
        let p = Paths::new();
        let e = validate(&p.declared(&p.podman_sock), &p.healthy()).unwrap_err();
        assert!(e.contains(TEST_SOCKET_KEY), "{e}");
    }

    #[test_id(trtf2cy)]
    #[test]
    fn the_fixture_daemons_own_path_is_refused_naming_both_keys() {
        let p = Paths::new();
        let mut t = p.declared(&p.test_sock);
        t.fixture_endpoint = p.test_endpoint();
        let e = validate(&t, &p.healthy()).unwrap_err();
        assert!(
            e.contains(TEST_SOCKET_KEY) && e.contains(DOCKER_HOST_KEY),
            "{e}"
        );
    }

    #[test_id(tav13rf)]
    #[test]
    fn a_silent_or_non_rootless_endpoint_is_refused_with_what_it_answered() {
        let p = Paths::new();
        let mut s = p.healthy();
        s.answers
            .insert(p.test_endpoint(), Err("no answer (exit 1: refused)".into()));
        let e = validate(&p.declared(&p.test_sock), &s).unwrap_err();
        assert!(e.contains(TEST_SOCKET_KEY) && e.contains("refused"), "{e}");
        s.answers.insert(
            p.test_endpoint(),
            Ok(info("T", "data/test", "[name=seccomp]")),
        );
        let e = validate(&p.declared(&p.test_sock), &s).unwrap_err();
        assert!(e.contains("name=seccomp") && e.contains("rootless"), "{e}");
    }

    #[test_id(tuxmeee)]
    #[test]
    fn the_same_id_or_the_same_data_root_as_the_fixture_daemon_is_refused() {
        for (id, root) in [("F", "data/test"), ("T", "data/fixture")] {
            let p = Paths::new();
            let mut s = p.healthy();
            s.answers
                .insert(p.test_endpoint(), Ok(info(id, root, "[name=rootless]")));
            let e = validate(&p.declared(&p.test_sock), &s).unwrap_err();
            assert!(
                e.contains(TEST_SOCKET_KEY) && e.contains(DOCKER_HOST_KEY),
                "{e}"
            );
        }
    }

    #[test_id(tnlpmig)]
    #[test]
    fn a_fixture_daemon_that_cannot_be_read_refuses_rather_than_passes() {
        let p = Paths::new();
        let mut s = p.healthy();
        s.answers.remove(&p.fixture);
        let e = validate(&p.declared(&p.test_sock), &s).unwrap_err();
        assert!(e.contains(DOCKER_HOST_KEY), "{e}");
    }

    #[test_id(to0zup1)]
    #[test]
    fn a_daemon_that_cannot_apply_a_cpu_quota_or_be_probed_for_one_is_refused() {
        let p = Paths::new();
        for got in [
            Ok("max 100000\n".to_string()),
            Err("exit status: 125: cpu controller missing".to_string()),
        ] {
            let mut s = p.healthy();
            s.cpu.insert(p.test_endpoint(), got);
            let e = validate(&p.declared(&p.test_sock), &s).unwrap_err();
            assert!(
                e.contains(TEST_SOCKET_KEY) && e.contains(&p.test_sock) && e.contains("cpu"),
                "{e}"
            );
            assert!(e.contains("Delegate=") && e.contains("re-run"), "{e}");
        }
        let mut s = p.healthy();
        s.cpu.clear();
        assert!(validate(&p.declared(&p.test_sock), &s).is_err());
    }

    #[test_id(t1w06zi)]
    #[test]
    fn docker_info_output_parses_into_its_three_fields() {
        assert_eq!(
            parse_info("abc|data/docker|[name=seccomp name=rootless]\n"),
            Ok(info("abc", "data/docker", "[name=seccomp name=rootless]"))
        );
        assert!(parse_info("garbage").is_err());
    }
}
