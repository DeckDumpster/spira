//! A repository's round executor: the deployment's adapter program that places, runs and
//! returns a pass on another host. `round-vm` judges and records; the adapter owns placement
//! and transport. The contract is in the README.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use spira_config::bounded::Counted as _;

use crate::procs::{command, command_within};
use crate::run::{BatchJob, Host, PullError, Remote};
use crate::spool::AttrJob;

/// An adapter verb that exits with this found the executor unreachable; any other failure is
/// the verb's own.
pub const UNREACHABLE: i32 = 69;
/// `fetch` exits with this when the executor has nothing at the path.
pub const NOTHING_THERE: i32 = 66;
pub const HANDLE_PREFIX: &str = "executor:";
pub const INSTANCE_TYPE: &str = "executor";
/// A call that has no run in flight to wait on is cut at this.
const CALL_WITHIN: Duration = Duration::from_secs(300);

#[derive(Clone, Debug)]
pub struct Executor {
    pub program: PathBuf,
    /// The name the executor knows this run's checkouts and pass by.
    pub round: String,
}

/// What a round driver says of itself: its release and the identity of the steps it performs.
#[derive(Clone, Debug, PartialEq)]
pub struct Driver {
    pub release: String,
    pub contract: String,
}

/// The identity of the steps this build sends a pass to perform, for the harness, for a
/// repository's own CI entry and for an attribution rerun: a digest of those scripts, so a
/// changed step changes it with no version to remember.
pub fn build_contract() -> String {
    contract_of(
        crate::run::REMOTE_SCRIPT,
        crate::run::FOREIGN_SCRIPT,
        crate::spool::REMOTE_ATTR_SCRIPT,
    )
}

fn contract_of(harness: &str, foreign: &str, attr: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for (name, script) in [("harness", harness), ("foreign", foreign), ("attr", attr)] {
        h.update(format!("{name}\0{}\0", script.len()));
        h.update(script.as_bytes());
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

impl Driver {
    pub fn to_report(&self) -> String {
        format!("release={}\ncontract={}\n", self.release, self.contract)
    }
}

/// What `round-vm driver` prints, and what an adapter's `driver` verb passes on.
pub fn driver_report() -> String {
    Driver {
        release: env!("CARGO_PKG_VERSION").to_string(),
        contract: build_contract(),
    }
    .to_report()
}

fn read_driver(said: &str) -> Option<Driver> {
    let field = |key: &str| {
        said.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
            .map(|v| v.trim().to_string())
    };
    Some(Driver {
        release: field("release")
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| "unknown".into()),
        contract: field("contract").filter(|c| !c.is_empty())?,
    })
}

pub enum Fail {
    Unreachable,
    Exited(i32, String),
    Spawn(String),
}

impl Executor {
    pub fn new(program: PathBuf) -> Executor {
        Executor {
            round: format!("round-{}", std::process::id()),
            program,
        }
    }

    pub fn label(&self) -> String {
        self.program.display().to_string()
    }

    pub fn handle(&self) -> String {
        format!("{HANDLE_PREFIX}{}", self.label())
    }

    pub fn unreachable(&self) -> String {
        format!("executor {} is unreachable", self.label())
    }

    pub fn said(&self, verb: &str, f: Fail) -> String {
        match f {
            Fail::Unreachable => self.unreachable(),
            Fail::Exited(code, said) => format!(
                "executor {} {verb} exited {code}: {}",
                self.label(),
                said.trim()
            ),
            Fail::Spawn(e) => format!("executor {} {verb}: {e}", self.label()),
        }
    }

    fn call(
        &self,
        verb: &str,
        args: &[&str],
        stdin: Option<&[u8]>,
        within: Option<Duration>,
    ) -> Result<String, Fail> {
        use std::io::Write;
        let program = self.program.to_string_lossy();
        let mut cmd = command_within(&program, within.or(Some(CALL_WITHIN)));
        cmd.arg(verb)
            .args(["--round", &self.round])
            .args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd
            .counted()
            .spawn()
            .map_err(|e| Fail::Spawn(e.to_string()))?;
        if let (Some(body), Some(mut si)) = (stdin, child.stdin.take()) {
            let _ = si.write_all(body);
        }
        let out = child
            .wait_with_output()
            .map_err(|e| Fail::Spawn(e.to_string()))?;
        match out.status.code() {
            Some(0) => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
            Some(UNREACHABLE) => Err(Fail::Unreachable),
            Some(code) => Err(Fail::Exited(
                code,
                String::from_utf8_lossy(&out.stderr).into_owned(),
            )),
            None => Err(Fail::Spawn("ended by a signal".into())),
        }
    }

    /// The round driver installed on the executor, refused when its contract is not the one
    /// this release needs; an unreachable executor is said to be unreachable, not incompatible.
    pub fn driver(&self) -> Result<Driver, String> {
        let required = build_contract();
        let exit =
            format!("install a round driver with build contract {required} on that executor");
        let driver = match self.call("driver", &[], None, None) {
            Ok(said) => read_driver(&said),
            Err(Fail::Unreachable) => return Err(self.unreachable()),
            Err(Fail::Spawn(e)) => return Err(self.said("driver", Fail::Spawn(e))),
            Err(Fail::Exited(..)) => None,
        };
        match driver {
            None => Err(format!(
                "DRIVER-INCOMPATIBLE: executor {} cannot state its round driver's build contract, so no pass is sent; {exit}",
                self.label()
            )),
            Some(d) if d.contract != required => Err(format!(
                "DRIVER-INCOMPATIBLE: executor {} runs round driver release {} with build contract {}, and this release needs build contract {required}; {exit}",
                self.label(),
                d.release,
                d.contract
            )),
            Some(d) => Ok(d),
        }
    }

    /// Whether the executor holds `localhost/spira-testenv:<tag>`.
    pub fn image(&self, tag: &str) -> Result<bool, String> {
        let out = self
            .call("image", &["--tag", tag], None, None)
            .map_err(|f| self.said("image", f))?;
        match out.trim() {
            "present" => Ok(true),
            "absent" => Ok(false),
            other => Err(format!(
                "executor {} image answered {other:?}, not present or absent",
                self.label()
            )),
        }
    }

    /// Makes `commit` of the checkout at `tree` available to the executor as the checkout `name`.
    pub fn prepare(&self, name: &str, tree: &Path, commit: &str) -> Result<(), String> {
        let tree = tree.to_string_lossy();
        self.call(
            "prepare",
            &["--name", name, "--tree", &tree, "--commit", commit],
            None,
            None,
        )
        .map(drop)
        .map_err(|f| self.said("prepare", f))
    }

    pub fn clear(&self) -> Result<(), String> {
        self.call("clear", &[], None, None)
            .map(drop)
            .map_err(|f| self.said("clear", f))
    }

    /// Stops the pass in flight and drops what it prepared; best effort, said on stderr.
    pub fn stop(&self) {
        if let Err(f) = self.call("stop", &[], None, None) {
            eprintln!("round-vm run: {}", self.said("stop", f));
        }
    }

    pub fn release(&self) {
        if let Err(f) = self.call("release", &[], None, None) {
            eprintln!("round-vm run: {}", self.said("release", f));
        }
    }

    fn fetch(&self, path: &str, into: &Path, within: Option<Duration>) -> Result<(), PullError> {
        std::fs::create_dir_all(into).map_err(|e| format!("{}: {e}", into.display()))?;
        match self.call(
            "fetch",
            &["--path", path, "--into", &into.to_string_lossy()],
            None,
            within,
        ) {
            Ok(_) => Ok(()),
            Err(Fail::Exited(NOTHING_THERE, said)) => Err(PullError::Missing(said)),
            Err(f) => Err(PullError::Failed(self.said("fetch", f))),
        }
    }
}

fn job_json(job: &BatchJob) -> String {
    serde_json::json!({
        "commit": job.round_sha,
        "suites": job.suites,
        "maxpar": job.maxpar,
        "toolchain": job.toolchain,
        "cache_home": job.cache_home,
        "testenv_registry": job.testenv_registry,
        "setup_alarm_secs": job.setup_alarm_secs,
        "cap_secs": job.cap_secs,
        "testenv_limits": job.testenv_limits,
        "pids_limit": job.pids_limit,
        "post_guard_secs": job.post_guard_secs,
        "lint": job.lint,
        "image_tag": job.image_tag,
        "ci_entry": job.ci_entry,
        "ci_image": job.ci_image,
        "ci_workdir": job.ci_workdir,
        "fences": job.fences,
        "deny_list": job.deny_list,
        "only": job.only,
        "round_batch": job.round_batch,
        "members": job.members,
    })
    .to_string()
}

pub struct ExecutorRemote(pub Executor);

impl Remote for ExecutorRemote {
    /// The adapter owns the connection: an unreachable executor shows at the first call.
    fn reachable(&self, _addr: &str) -> bool {
        true
    }

    fn run_batch(&self, _addr: &str, job: &BatchJob) -> Result<i32, String> {
        use std::io::Write;
        let ex = &self.0;
        let log = stderr_fd();
        let mut cmd = command(&ex.program);
        cmd.args(["run", "--round", &ex.round])
            .stdin(Stdio::piped())
            .stdout(log.map_or_else(Stdio::null, Stdio::from))
            .stderr(Stdio::inherit());
        let mut child = cmd
            .counted()
            .spawn()
            .map_err(|e| ex.said("run", Fail::Spawn(e.to_string())))?;
        if let Some(mut si) = child.stdin.take() {
            let _ = si.write_all(job_json(job).as_bytes());
        }
        loop {
            if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
                return match st.code() {
                    Some(UNREACHABLE) => Err(ex.unreachable()),
                    Some(255) | None => Err(ex.said(
                        "run",
                        Fail::Exited(st.code().unwrap_or(-1), "not a pass's exit code".into()),
                    )),
                    Some(rc) => Ok(rc),
                };
            }
            if job.cancel.is_raised() {
                ex.stop();
                let _ = child.wait();
                return Err(format!("executor {} run was stopped", ex.label()));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn round_started(&self, _addr: &str) -> bool {
        true
    }

    fn boot_log_tail(&self, _addr: &str) -> Result<String, String> {
        Ok(String::new())
    }

    fn pull(&self, _addr: &str, remote_path: &str, local: &Path) -> Result<(), PullError> {
        self.0.fetch(remote_path, local, None)
    }

    fn pull_within(
        &self,
        _addr: &str,
        remote_path: &str,
        local: &Path,
        within: Duration,
    ) -> Result<(), PullError> {
        self.0.fetch(remote_path, local, Some(within))
    }

    fn push(&self, _addr: &str, _local: &Path, _remote_path: &str) -> Result<(), String> {
        Err(format!(
            "executor {} takes nothing pushed: its adapter owns transport",
            self.0.label()
        ))
    }

    fn await_exit(&self, _: &str, _: Duration, _: &Path) -> Result<Option<i32>, String> {
        Err(format!(
            "executor {} has no dropped session to recover: its adapter owns transport",
            self.0.label()
        ))
    }

    fn run_attr(&self, _addr: &str, job: &AttrJob) -> Result<i32, String> {
        let ex = &self.0;
        let body = serde_json::json!({
            "job": job.job,
            "name": job.mirror_ref,
            "suites": job.suites,
            "build": job.build.word(),
            "toolchain": job.toolchain,
        })
        .to_string();
        match ex.call(
            "attr",
            &["--name", &job.mirror_ref],
            Some(body.as_bytes()),
            Some(Duration::from_secs(24 * 3600)),
        ) {
            Ok(_) => Ok(0),
            Err(Fail::Exited(255, said)) => Err(ex.said("attr", Fail::Exited(255, said))),
            Err(Fail::Exited(rc, _)) => Ok(rc),
            Err(f) => Err(ex.said("attr", f)),
        }
    }

    fn clear_results(&self, _addr: &str) -> Result<(), String> {
        self.0.clear()
    }
}

/// The controller's host side for a pass on an executor: the tree's identity, image tag and
/// fences are the controller's own; what a mirror holds for a VM is the executor's checkouts.
pub struct ExecutorHost<'a> {
    pub inner: &'a dyn Host,
    pub executor: &'a Executor,
}

impl Host for ExecutorHost<'_> {
    fn is_checkout(&self, tree: &Path) -> bool {
        self.inner.is_checkout(tree)
    }
    fn head(&self, tree: &Path) -> Result<(String, String), String> {
        self.inner.head(tree)
    }
    fn prepare_mirror(&self, tree: &Path, _round_ref: &str) -> Result<(), String> {
        let (commit, _) = self.inner.head(tree)?;
        self.executor.prepare("round", tree, &commit)
    }
    fn drop_round_ref(&self, _round_ref: &str) {
        self.executor.release();
    }
    fn image_tag(&self, tree: &Path, commit: &str) -> Result<String, String> {
        self.inner.image_tag(tree, commit)
    }
    fn image_present(&self, _tag: &str) -> bool {
        unreachable!("a pass on an executor asks the executor, never this host's store")
    }
    fn mirror_ref(&self, tree: &Path, branch: &str, as_ref: &str) -> Result<String, String> {
        let tree_arg = tree.to_string_lossy();
        let rev = |what: &str| {
            crate::run::git(&[
                "-C",
                &tree_arg,
                "rev-parse",
                &format!("{branch}^{{{what}}}"),
            ])
        };
        let commit = rev("commit")?;
        self.executor.prepare(as_ref, tree, &commit)?;
        rev("tree")
    }
    fn fences(&self, tree: &Path) -> Result<String, String> {
        self.inner.fences(tree)
    }
}

/// The adapter's stdout joins its stderr as the pass's log on this process's stderr.
fn stderr_fd() -> Option<std::os::fd::OwnedFd> {
    use std::os::fd::AsFd;
    std::io::stderr().as_fd().try_clone_to_owned().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tcn7q2k)]
    #[test]
    fn removing_the_workspace_binary_build_from_the_round_changes_the_contract() {
        let (foreign, attr) = (crate::run::FOREIGN_SCRIPT, crate::spool::REMOTE_ATTR_SCRIPT);
        let script = crate::run::REMOTE_SCRIPT;
        assert!(script.contains("--workspace --bins"));
        let without = script.replace("--workspace --bins", "");
        assert_ne!(
            contract_of(script, foreign, attr),
            contract_of(&without, foreign, attr)
        );
        assert_eq!(contract_of(script, foreign, attr), build_contract());
    }

    #[test_id(tcn8r3m)]
    #[test]
    fn a_report_without_a_contract_is_not_a_driver() {
        assert_eq!(read_driver("release=1\n"), None);
        assert_eq!(read_driver("release=1\ncontract=\n"), None);
        let d = read_driver(&driver_report()).unwrap();
        assert_eq!(d.contract, build_contract());
    }
}
