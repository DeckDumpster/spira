//! Which container backend a host runs tiers on, from `SPIRA_CONTAINER_BACKEND` and
//! `SPIRA_DOCKER_HOST`. Neither the environment's `DOCKER_HOST` nor a Docker context chooses
//! the daemon: the endpoint is the one declared here.

pub const BACKEND_KEY: &str = "SPIRA_CONTAINER_BACKEND";
pub const DOCKER_HOST_KEY: &str = "SPIRA_DOCKER_HOST";

pub const TEST_SOCKET_KEY: &str = "SPIRA_TEST_DOCKER_SOCKET";
/// The file name of a test-only daemon's socket; the test sandbox hands in no other.
pub const TEST_SOCKET_NAME: &str = "spira-test-docker.sock";

/// Where this host's test-only daemon listens: the declared path, or one under the run directory.
pub fn test_docker_socket(declared: &str, run: &str) -> Result<String, String> {
    let socket = match declared.trim() {
        "" => format!("{run}/test-docker/{TEST_SOCKET_NAME}"),
        s => s.to_string(),
    };
    let p = std::path::Path::new(&socket);
    if p.is_absolute() && p.file_name().is_some_and(|n| n == TEST_SOCKET_NAME) {
        Ok(socket)
    } else {
        Err(format!(
            "{TEST_SOCKET_KEY} = {socket:?} is not an absolute path to a {TEST_SOCKET_NAME}"
        ))
    }
}

/// The Docker client's own selectors of a daemon, removed from the environment of every call.
pub const CLIENT_ENV: [&str; 6] = [
    "DOCKER_HOST",
    "DOCKER_CONTEXT",
    "DOCKER_CERT_PATH",
    "DOCKER_TLS_VERIFY",
    "DOCKER_TLS",
    "DOCKER_API_VERSION",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Backend {
    Podman,
    Docker { endpoint: String },
}

impl Backend {
    pub fn name(&self) -> &'static str {
        match self {
            Backend::Podman => "podman",
            Backend::Docker { .. } => "docker",
        }
    }

    /// The backend the two declared values name. An unknown backend, and `docker` with no
    /// `unix://` endpoint on an absolute path, are refused naming the key.
    pub fn parse(backend: &str, docker_host: &str) -> Result<Backend, String> {
        match backend.trim() {
            "podman" => Ok(Backend::Podman),
            "docker" => {
                let host = docker_host.trim();
                if host.is_empty() {
                    return Err(format!(
                        "{DOCKER_HOST_KEY} is not set: {BACKEND_KEY} = docker needs the rootless daemon's unix:// endpoint"
                    ));
                }
                match host.strip_prefix("unix://") {
                    Some(path) if path.starts_with('/') && path.len() > 1 => Ok(Backend::Docker {
                        endpoint: host.to_string(),
                    }),
                    _ => Err(format!(
                        "{DOCKER_HOST_KEY} = {host:?} is not a unix:// URL with an absolute path"
                    )),
                }
            }
            other => Err(format!(
                "{BACKEND_KEY} = {other:?} is not a container backend: use podman or docker"
            )),
        }
    }

    /// The backend the config file declares for this process.
    pub fn declared() -> Result<Backend, String> {
        Backend::parse(
            &crate::process::cfg(BACKEND_KEY)?,
            &crate::process::cfg(DOCKER_HOST_KEY)?,
        )
    }
}

pub const CLEANUP_KEY: &str = "SPIRA_CONTAINER_CLEANUP";

/// The only volumes disk cleanup removes: those created carrying this label.
pub const THROWAWAY_LABEL: &str = "spira.throwaway=1";

/// Who removes the backend's unused images and volumes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cleanup {
    Spira,
    External,
}

impl Cleanup {
    pub fn parse(value: &str) -> Result<Cleanup, String> {
        match value.trim() {
            "spira" => Ok(Cleanup::Spira),
            "external" => Ok(Cleanup::External),
            other => Err(format!(
                "{CLEANUP_KEY} = {other:?} is not a cleanup owner: use spira or external"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    #[test_id(tz9epnt)]
    #[test]
    fn the_test_daemons_socket_is_under_the_run_directory_unless_declared_and_keeps_its_name() {
        let d = testkit::TempDir::new("test-daemon-socket");
        let run = d.path().display().to_string();
        assert_eq!(
            test_docker_socket("", &run),
            Ok(format!("{run}/test-docker/{TEST_SOCKET_NAME}"))
        );
        let declared = d.path().join(TEST_SOCKET_NAME).display().to_string();
        assert_eq!(test_docker_socket(&declared, &run), Ok(declared.clone()));
        let own = d.path().join("podman.sock").display().to_string();
        for bad in [own, format!("rel/{TEST_SOCKET_NAME}")] {
            let e = test_docker_socket(&bad, &run).unwrap_err();
            assert!(e.contains(TEST_SOCKET_KEY), "{bad}: {e}");
        }
    }

    #[test_id(t9br7xc)]
    #[test]
    fn podman_is_selected_whatever_the_docker_endpoint_holds() {
        for host in ["", "unix:///run/user/1000/docker.sock", "nonsense"] {
            assert_eq!(Backend::parse("podman", host), Ok(Backend::Podman));
        }
    }

    #[test_id(t9xvntb)]
    #[test]
    fn docker_is_selected_with_an_absolute_unix_endpoint() {
        let host = "unix:///run/user/1000/docker.sock";
        assert_eq!(
            Backend::parse("docker", host),
            Ok(Backend::Docker {
                endpoint: host.into()
            })
        );
    }

    #[test_id(tkzbgjk)]
    #[test]
    fn an_unknown_backend_and_docker_without_an_endpoint_are_refused_naming_the_key() {
        let e = Backend::parse("containerd", "").unwrap_err();
        assert!(e.contains(BACKEND_KEY) && e.contains("containerd"), "{e}");
        let e = Backend::parse("docker", "  ").unwrap_err();
        assert!(e.contains(DOCKER_HOST_KEY), "{e}");
        for bad in [
            "tcp://127.0.0.1:2375",
            "unix://rel/sock",
            "unix://",
            "run/docker.sock",
        ] {
            let e = Backend::parse("docker", bad).unwrap_err();
            assert!(e.contains(DOCKER_HOST_KEY), "{bad}: {e}");
        }
    }
}
