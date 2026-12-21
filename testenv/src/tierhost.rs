//! Where a tier runs that needs more than its image carries (`needs` in `.spira/testenv.toml`):
//! on a round VM, a full isolated host like the CI runner the tier mirrors, with what the VM
//! carries. No container is ever handed the spira host's own podman.

use crate::foreign::RC_PODMAN;
use crate::runtime::{run_bounded, ExecOutcome, RunRequest, RC_DEADLINE};
use std::path::{Path, PathBuf};
use std::process::Command;

/// What a round VM carries, from its image recipe (`round-vm/ami-setup.sh`).
const VM_PROVIDES: [&str; 4] = [DOCKER_ROOTLESS, "git", "podman", "systemd"];

const DOCKER_ROOTLESS: &str = "docker-rootless";

/// What the entry is told so it reaches what it needs.
pub fn env_of_needs(needs: &[String]) -> Vec<(String, String)> {
    if !needs.iter().any(|n| n == DOCKER_ROOTLESS) {
        return Vec::new();
    }
    use spira_config::container_backend::{BACKEND_KEY, DOCKER_HOST_KEY};
    vec![
        (BACKEND_KEY.into(), "docker".into()),
        (
            DOCKER_HOST_KEY.into(),
            system_paths::round_docker_host!().into(),
        ),
    ]
}

pub trait TierHost: Send + Sync {
    /// Each of `needs` this host cannot give, with why.
    fn missing(&self, needs: &[String]) -> Vec<(String, String)>;
    /// Runs `req.argv` for `repo` on the host to completion; output to `req.output`.
    fn run_once(&self, req: &RunRequest, repo: &str) -> ExecOutcome;
}

/// The round VM, by the `round-vm` binary it was resolved to.
pub struct RoundVm {
    pub round_vm: Result<PathBuf, String>,
}

fn shell_word(w: &str) -> String {
    format!("'{}'", w.replace('\'', r"'\''"))
}

/// The entry the VM runs: `req.argv` under `req.env`, each word quoted.
fn entry_of(req: &RunRequest) -> String {
    let image_daemon = system_paths::round_docker_host!();
    let env = req.env.iter().map(|(k, v)| match k.as_str() {
        // A pass placed on a host has that host's test daemon, and a VM the image's.
        "SPIRA_DOCKER_HOST" if v == image_daemon => {
            format!("\"{k}=${{ROUND_TEST_DOCKER_HOST:-{v}}}\"")
        }
        _ => shell_word(&format!("{k}={v}")),
    });
    let host_client = req
        .env
        .iter()
        .any(|(k, v)| k == "SPIRA_DOCKER_HOST" && v == image_daemon)
        .then(|| r#""PATH=${ROUND_TEST_DOCKER_BIN:+$ROUND_TEST_DOCKER_BIN:}$PATH""#.to_string());
    let holds_daemon = host_client.is_some();
    let entry = std::iter::once("env".to_string())
        .chain(host_client)
        .chain(env)
        .chain(req.argv.iter().map(|a| shell_word(a)))
        .collect::<Vec<_>>()
        .join(" ");
    if !holds_daemon {
        return entry;
    }
    format!(
        "{}test_daemon_lock \"${{ROUND_TEST_DOCKER_HOST:-{image_daemon}}}\" 'a testenv tier entry' {} || exit\n\
         {entry} 9<&-\nrc=$?\ntest_daemon_unlock\nexit $rc",
        spira_config::test_daemon_lock_fns!(),
        spira_config::test_daemon_wait_secs!(),
    )
}

fn round_vm_args(req: &RunRequest, repo: &str, results: &Path) -> Vec<String> {
    [
        "run".into(),
        req.mount.display().to_string(),
        "--ci-entry".into(),
        entry_of(req),
        "--ci-on-host".into(),
        "--round-repo".into(),
        repo.into(),
        "--results-dir".into(),
        results.display().to_string(),
    ]
    .into()
}

/// The entry's own exit status, as the VM recorded it in `ci.result`: `<status> 1 <secs> - - - <rc>`.
fn entry_rc(results: &Path) -> Option<i32> {
    std::fs::read_to_string(results.join("ci.result"))
        .ok()?
        .split_whitespace()
        .last()?
        .parse()
        .ok()
}

/// Copies the entry's output to `req.output`; the rc is the entry's, else the host's own failure.
fn collect(results: &Path, req: &RunRequest, run_rc: i32) -> i32 {
    let _ = std::fs::write(
        &req.output,
        std::fs::read_to_string(results.join("ci.out")).unwrap_or_default(),
    );
    if run_rc == RC_DEADLINE {
        return run_rc;
    }
    entry_rc(results).unwrap_or(RC_PODMAN)
}

impl TierHost for RoundVm {
    fn missing(&self, needs: &[String]) -> Vec<(String, String)> {
        needs
            .iter()
            .filter_map(|n| match &self.round_vm {
                Err(e) => Some((
                    n.clone(),
                    format!("round-vm, which provides it, cannot be run here: {e}"),
                )),
                Ok(_) if !VM_PROVIDES.contains(&n.as_str()) => Some((
                    n.clone(),
                    format!("a round VM carries only {}", VM_PROVIDES.join(", ")),
                )),
                Ok(_) => None,
            })
            .collect()
    }

    fn run_once(&self, req: &RunRequest, repo: &str) -> ExecOutcome {
        let Ok(round_vm) = &self.round_vm else {
            return ExecOutcome {
                rc: RC_PODMAN,
                output: "round-vm is not installed".into(),
            };
        };
        let results = req.output.with_extension("vm");
        let _ = std::fs::remove_dir_all(&results);
        // batch-job: bounded below by the tier's timeout and the run's deadline
        let mut cmd = Command::new(round_vm);
        cmd.args(round_vm_args(req, repo, &results));
        let rc = run_bounded(
            cmd,
            &req.output.with_extension("vm.out"),
            req.timeout,
            req.deadline,
        );
        ExecOutcome {
            rc: collect(&results, req, rc),
            output: String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(dir: &Path) -> RunRequest {
        RunRequest {
            name: "n".into(),
            image: "i".into(),
            mount: dir.join("tree"),
            workdir: "work".into(),
            env: vec![("K".into(), "it's".into())],
            mounts: vec![],
            ro_mounts: vec![],
            overlays: vec![],
            argv: vec!["deploy/ci.sh".into(), "all".into()],
            timeout: None,
            deadline: None,
            output: dir.join("lake.log"),
            cpus: None,
            pids_limit: None,
            ends_itself: false,
            offline: false,
            rootfs: false,
            tmpfs: Vec::new(),
        }
    }

    #[test_id(ta687j8)]
    #[test]
    fn the_entry_reaches_the_vm_with_its_env_each_word_quoted_and_runs_on_the_vm() {
        let dir = testkit::TempDir::new("tierhost-args");
        let req = request(dir.path());
        assert_eq!(entry_of(&req), r"env 'K=it'\''s' 'deploy/ci.sh' 'all'");
        let args = round_vm_args(&req, "repo", &dir.join("res"));
        assert_eq!(args[0], "run");
        assert!(args.iter().any(|a| a == "--ci-on-host"), "{args:?}");
        assert!(
            !args.iter().any(|a| a == "--ci-image"),
            "the entry is not put in the tier's image: {args:?}"
        );
        assert!(
            args.windows(2).any(|w| w == ["--round-repo", "repo"]),
            "{args:?}"
        );
    }

    #[test_id(tm6qglz)]
    #[test]
    fn the_entrys_exit_and_output_are_read_from_the_vms_results() {
        let dir = testkit::TempDir::new("tierhost-collect");
        let req = request(dir.path());
        let res = dir.join("res");
        std::fs::create_dir_all(&res).unwrap();
        assert_eq!(
            collect(&res, &req, 2),
            RC_PODMAN,
            "no ci.result: the host failed, the tier did not"
        );
        std::fs::write(res.join("ci.out"), "entry said this\n").unwrap();
        std::fs::write(res.join("ci.result"), "red 1 12 - - - 3\n").unwrap();
        assert_eq!(collect(&res, &req, 1), 3);
        assert_eq!(
            std::fs::read_to_string(&req.output).unwrap(),
            "entry said this\n"
        );
        std::fs::write(res.join("ci.result"), "ok 1 12 - - - 0\n").unwrap();
        assert_eq!(collect(&res, &req, 0), 0);
        assert_eq!(collect(&res, &req, RC_DEADLINE), RC_DEADLINE);
    }

    #[test_id(tcv8iba)]
    #[test]
    fn a_tier_needing_docker_rootless_is_given_the_round_images_daemon_and_no_other_tier_is() {
        let needs: Vec<String> = vec!["docker-rootless".into()];
        let vm = RoundVm {
            round_vm: Ok(PathBuf::from("round-vm")),
        };
        assert_eq!(vm.missing(&needs), vec![]);
        assert_eq!(
            env_of_needs(&needs),
            [
                ("SPIRA_CONTAINER_BACKEND".into(), "docker".into()),
                (
                    "SPIRA_DOCKER_HOST".into(),
                    "unix:///var/lib/spira-docker/sock/spira-test-docker.sock".into()
                )
            ]
        );
        assert!(env_of_needs(&["podman".into()]).is_empty());
    }

    #[test_id(ta5dl2e)]
    #[test]
    fn a_needing_tiers_entry_takes_a_host_passs_daemon_and_otherwise_the_images() {
        let dir = testkit::TempDir::new("tierhost-daemon");
        let mut req = request(dir.path());
        req.env = env_of_needs(&["docker-rootless".into()]);
        req.argv = vec!["printenv".into(), "SPIRA_DOCKER_HOST".into()];
        let image_dir = Path::new(system_paths::round_docker_host!().trim_start_matches("unix://"))
            .parent()
            .unwrap();
        for (named, expected) in [
            (None, system_paths::round_docker_host!()),
            (
                Some("unix:///h/spira-test-docker.sock"),
                "unix:///h/spira-test-docker.sock",
            ),
        ] {
            let out = Command::new("bash")
                .args(["-c", &entry_of(&req)])
                .env_remove("ROUND_TEST_DOCKER_HOST")
                // Covered: on a round VM the image's socket directory is real.
                .env("ROUND_TEST_DOCKER_LOCKED", image_dir)
                .envs(named.map(|h| ("ROUND_TEST_DOCKER_HOST", h)))
                .output()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), expected);
        }
        testkit::write_exe(dir.path().join("docker"), "#!/bin/sh\necho handed\n");
        req.argv = vec!["docker".into()];
        let out = Command::new("bash")
            .args(["-c", &entry_of(&req)])
            .env("ROUND_TEST_DOCKER_BIN", dir.path())
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "handed");
    }

    #[test_id(tumotch)]
    #[test]
    fn a_vm_carries_what_its_recipe_names_and_a_missing_round_vm_carries_nothing() {
        let needs: Vec<String> = ["podman", "node"].map(String::from).into();
        let with_vm = RoundVm {
            round_vm: Ok(PathBuf::from("round-vm")),
        };
        let missing = with_vm.missing(&needs);
        assert_eq!(
            missing.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
            ["node"]
        );
        let without = RoundVm {
            round_vm: Err("not in the release".into()),
        }
        .missing(&needs);
        assert_eq!(without.len(), 2);
        assert!(without[0].1.contains("not in the release"), "{without:?}");
    }
}
