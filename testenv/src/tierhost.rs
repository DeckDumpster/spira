//! Where a tier runs that needs more than its image carries (`needs` in `.spira/testenv.toml`):
//! a round VM, a full isolated host like the CI runner the tier mirrors. No container is ever
//! handed the spira host's own podman.

use crate::runtime::{run_bounded, ExecOutcome, RunRequest, RC_DEADLINE};
use std::path::Path;
use std::process::Command;

/// podman's own failure rc: the host, not the tier, failed.
pub const RC_HOST: i32 = 125;

/// What a round VM carries, from its image recipe (`round-vm/ami-setup.sh`).
const VM_PROVIDES: [&str; 3] = ["git", "podman", "systemd"];

pub trait TierHost: Send + Sync {
    /// Each of `needs` this host cannot give, with why.
    fn missing(&self, needs: &[String]) -> Vec<(String, String)>;
    /// Runs `req.argv` for `repo` on the host to completion; output to `req.output`.
    fn run_once(&self, req: &RunRequest, repo: &str) -> ExecOutcome;
}

pub struct RoundVm;

fn shell_word(w: &str) -> String {
    format!("'{}'", w.replace('\'', r"'\''"))
}

impl TierHost for RoundVm {
    fn missing(&self, needs: &[String]) -> Vec<(String, String)> {
        let vm = spira_config::release_env::tool("round-vm");
        needs
            .iter()
            .filter_map(|n| match &vm {
                Err(e) => Some((n.clone(), format!("round-vm, which provides it, cannot be run here: {e}"))),
                Ok(_) if !VM_PROVIDES.contains(&n.as_str()) => Some((n.clone(), format!("a round VM carries only {}", VM_PROVIDES.join(", ")))),
                Ok(_) => None,
            })
            .collect()
    }

    fn run_once(&self, req: &RunRequest, repo: &str) -> ExecOutcome {
        let Ok(round_vm) = spira_config::release_env::tool("round-vm") else {
            return ExecOutcome { rc: RC_HOST, output: "round-vm is not installed".into() };
        };
        let results = req.output.with_extension("vm");
        let _ = std::fs::remove_dir_all(&results);
        let entry = req.argv.iter().map(|a| shell_word(a)).collect::<Vec<_>>().join(" ");
        // batch-job: bounded below by the tier's timeout and the run's deadline
        let mut cmd = Command::new(round_vm);
        cmd.arg("run").arg(&req.mount).args(["--ci-entry", &entry, "--ci-image", &req.image, "--ci-workdir", &req.workdir, "--round-repo", repo]).arg("--results-dir").arg(&results);
        let rc = run_bounded(cmd, &req.output.with_extension("vm.out"), req.timeout, req.deadline);
        let ci_out = std::fs::read_to_string(results.join("ci.out")).unwrap_or_default();
        let _ = std::fs::write(&req.output, ci_out);
        let rc = if rc == RC_DEADLINE { rc } else { entry_rc(&results).unwrap_or(RC_HOST) };
        ExecOutcome { rc, output: String::new() }
    }
}

/// The entry's own exit status, as the VM recorded it in `ci.result`: `<status> 1 <secs> - - - <rc>`.
fn entry_rc(results: &Path) -> Option<i32> {
    std::fs::read_to_string(results.join("ci.result")).ok()?.split_whitespace().last()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(ticfz4g)]
    #[test]
    fn the_entrys_exit_is_read_from_the_vms_result_not_its_output() {
        let dir = testkit::TempDir::new("tierhost-entry-rc");
        assert_eq!(entry_rc(dir.path()), None);
        std::fs::write(dir.join("ci.result"), "red 1 12 - - - 3\n").unwrap();
        assert_eq!(entry_rc(dir.path()), Some(3));
        std::fs::write(dir.join("ci.result"), "ok 1 12 - - - 0\n").unwrap();
        assert_eq!(entry_rc(dir.path()), Some(0));
    }

    #[test_id(t9h9kju)]
    #[test]
    fn a_word_with_a_quote_reaches_the_vm_as_one_word() {
        assert_eq!(shell_word("it's"), r"'it'\''s'");
    }
}
