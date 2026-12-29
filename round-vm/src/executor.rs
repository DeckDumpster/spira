//! A repository's round executor: the deployment's adapter program that places, runs and
//! returns a pass on another host. `round-vm` judges and records; the adapter owns placement
//! and transport. The contract is in the README.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use spira_config::bounded::Counted as _;

use crate::job::{AttrSpec, BatchSpec};
use crate::procs::{command, command_within, FileLock};
use crate::run::{BatchJob, Host, PullError, Remote};
use crate::spool::{write_atomic, AttrJob};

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
    /// The name the executor knows this run's checkouts and pass by: the pass identifier of a
    /// recoverable pass, else this process's.
    pub round: String,
    /// Set for a pass the controller's round record names: it outlives this process.
    pub recoverable: bool,
    /// Whether the executor already held this pass when asked, read once.
    known: Arc<OnceLock<bool>>,
    /// Set when any call found the executor unreachable.
    unreachable_seen: Arc<AtomicBool>,
}

/// What an executor says of a pass identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PassState {
    Unknown,
    Running,
    Finished(i32),
}

/// The file beside a pass's results that says the executor could not be reached: no verdict.
/// A pass run under `--pass-id` is still open under that identifier.
pub const UNAVAILABLE_FILE: &str = "runner.unavailable";

/// How long a poll of a pass's status waits between asks.
const STATUS_EVERY: Duration = Duration::from_millis(500);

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
        &crate::policy_run::verification_steps(),
        &crate::policy_run::isolation_steps(),
    )
}

fn contract_of(
    harness: &str,
    foreign: &str,
    attr: &str,
    fixtures: &str,
    isolation: &str,
) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for (name, script) in [
        ("harness", harness),
        ("foreign", foreign),
        ("attr", attr),
        ("fixtures", fixtures),
        ("isolation", isolation),
    ] {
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
            recoverable: false,
            known: Arc::default(),
            unreachable_seen: Arc::default(),
        }
    }

    /// An executor for the pass `pass`, which a restarted controller finds again by that name.
    pub fn for_pass(program: PathBuf, pass: &str) -> Executor {
        Executor {
            round: pass.to_string(),
            recoverable: true,
            ..Executor::new(program)
        }
    }

    pub fn was_unreachable(&self) -> bool {
        self.unreachable_seen.load(Ordering::SeqCst)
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
            Some(UNREACHABLE) => {
                self.unreachable_seen.store(true, Ordering::SeqCst);
                Err(Fail::Unreachable)
            }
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

    /// Delivers the fixtures staged at `staged`, one entry per fixture name, to the place this
    /// pass's checks read them; the pass checks each against its registered digest.
    pub fn fixtures(&self, staged: &Path) -> Result<(), String> {
        let dir = staged.to_string_lossy();
        self.call("fixtures", &["--dir", &dir], None, None)
            .map(drop)
            .map_err(|f| {
                format!(
                    "{}; the adapter must implement the fixtures verb of the round executor contract (round-vm/README.md)",
                    self.said("fixtures", f)
                )
            })
    }

    pub fn clear(&self) -> Result<(), String> {
        self.call("clear", &[], None, None)
            .map(drop)
            .map_err(|f| self.said("clear", f))
    }

    /// `unknown`, `running` or `finished <exit>`: what the executor says of this pass identifier.
    pub fn status(&self) -> Result<PassState, String> {
        let said = self
            .call("status", &[], None, None)
            .map_err(|f| self.said("status", f))?;
        let mut words = said.split_whitespace();
        match (words.next(), words.next().map(str::parse::<i32>)) {
            (Some("unknown"), None) => Ok(PassState::Unknown),
            (Some("running"), None) => Ok(PassState::Running),
            (Some("finished"), Some(Ok(rc))) => Ok(PassState::Finished(rc)),
            _ => Err(format!(
                "executor {} status answered {:?}, not unknown, running or finished <exit>",
                self.label(),
                said.trim()
            )),
        }
    }

    /// Whether the executor already holds this pass; asked once, so the answer stays the one the
    /// pass's first step saw.
    pub fn holds_pass(&self) -> Result<bool, String> {
        if let Some(known) = self.known.get() {
            return Ok(*known);
        }
        let known = self.status()? != PassState::Unknown;
        Ok(*self.known.get_or_init(|| known))
    }

    /// Starts the pass under its identifier; asking again for a known one runs nothing twice.
    pub fn start(&self, job: &str) -> Result<(), String> {
        self.call("start", &[], Some(job.as_bytes()), None)
            .map(drop)
            .map_err(|f| self.said("start", f))
    }

    /// Releases what the executor kept for the pass: its results and checkouts.
    pub fn ack(&self) -> Result<(), String> {
        self.call("ack", &[], None, None)
            .map(drop)
            .map_err(|f| self.said("ack", f))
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

pub(crate) fn job_json(job: &BatchJob, pass: &str) -> String {
    crate::job::to_json(&BatchSpec::of(job, pass))
}

fn attr_json(job: &AttrJob) -> String {
    crate::job::to_json(&AttrSpec::of(job))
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
        if ex.recoverable {
            return self.run_pass(job);
        }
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
            let _ = si.write_all(job_json(job, &ex.round).as_bytes());
        }
        loop {
            if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
                return match st.code() {
                    Some(UNREACHABLE) => {
                        ex.unreachable_seen.store(true, Ordering::SeqCst);
                        Err(ex.unreachable())
                    }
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

    fn deliver_fixtures(&self, _addr: &str, staged: &Path) -> Result<(), String> {
        self.0.fixtures(staged)
    }

    fn pass_held(&self) -> Result<bool, String> {
        Ok(self.0.recoverable && self.0.holds_pass()?)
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
        let body = attr_json(job);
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
        if self.0.recoverable && self.0.holds_pass()? {
            return Ok(());
        }
        self.0.clear()
    }
}

impl ExecutorRemote {
    /// The pass runs on the executor under its identifier and this process only watches it: a
    /// pass the executor already holds is attached or collected, never started again.
    fn run_pass(&self, job: &BatchJob) -> Result<i32, String> {
        let ex = &self.0;
        if !ex.holds_pass()? {
            ex.start(&job_json(job, &ex.round))?;
        }
        let wait = job.cap_secs + job.post_guard_secs + job.setup_alarm_secs;
        let deadline = std::time::Instant::now() + Duration::from_secs(wait);
        let rc = loop {
            match ex.status()? {
                PassState::Finished(rc) => break rc,
                PassState::Unknown => {
                    return Err(format!(
                    "executor {} lost pass {}: it answers unknown for a pass it was started with",
                    ex.label(),
                    ex.round
                ))
                }
                PassState::Running => {}
            }
            if job.cancel.is_raised() {
                ex.stop();
                return Err(format!("executor {} run was stopped", ex.label()));
            }
            if std::time::Instant::now() >= deadline {
                ex.stop();
                return Err(format!(
                    "executor {} pass {} still running after {wait}s: stopped",
                    ex.label(),
                    ex.round
                ));
            }
            std::thread::sleep(STATUS_EVERY);
        };
        self.show_log(job);
        match rc {
            255 => Err(ex.said("start", Fail::Exited(255, "not a pass's exit code".into()))),
            rc => Ok(rc),
        }
    }

    fn show_log(&self, job: &BatchJob) {
        let scratch = job
            .ssh_log
            .with_file_name(format!(".pass-log.{}", std::process::id()));
        if self.0.fetch(PASS_LOG, &scratch, None).is_ok() {
            if let Ok(log) = std::fs::read_to_string(scratch.join(PASS_LOG)) {
                eprint!("{log}");
            }
        }
        let _ = std::fs::remove_dir_all(&scratch);
    }
}

/// What the adapter keeps of a started pass's own output.
pub const PASS_LOG: &str = "round-pass.log";

/// Ends a pass on purpose, from any process: the executor stops it and releases what it kept.
/// An executor that cannot be reached is asked again when it next answers.
pub fn end_pass(state_dir: &Path, program: &Path, pass: &str, stop: bool) -> Result<(), String> {
    let ex = Executor::for_pass(program.to_path_buf(), pass);
    let done = (|| {
        if stop {
            ex.call("stop", &[], None, None)
                .map_err(|f| ex.said("stop", f))?;
        }
        ex.ack()
    })();
    match done {
        Ok(()) => Ok(()),
        Err(_) if ex.was_unreachable() => owe(state_dir, program, pass, stop).map_err(|e| {
            format!(
                "{}; and the release owed could not be recorded: {e}",
                ex.unreachable()
            )
        }),
        Err(e) => Err(e),
    }
}

fn owed_file(state_dir: &Path) -> PathBuf {
    state_dir.join("executor-owed")
}

fn owe(state_dir: &Path, program: &Path, pass: &str, stop: bool) -> Result<(), String> {
    use std::io::Write;
    let _held = lock_owed(state_dir)?;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(owed_file(state_dir))
        .map_err(|e| e.to_string())?;
    writeln!(f, "{}\t{pass}\t{}", program.display(), u8::from(stop)).map_err(|e| e.to_string())
}

/// The executors a release is still owed to.
pub fn owed_programs(state_dir: &Path) -> std::collections::BTreeSet<PathBuf> {
    std::fs::read_to_string(owed_file(state_dir))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split('\t').next())
        .map(PathBuf::from)
        .collect()
}

/// Held only around reading and writing the file, never across an adapter call.
fn lock_owed(state_dir: &Path) -> Result<FileLock, String> {
    FileLock::exclusive(&state_dir.join("executor-owed.lock"))
}

fn read_owed(state_dir: &Path) -> Result<String, String> {
    let _held = lock_owed(state_dir)?;
    std::fs::read_to_string(owed_file(state_dir)).map_err(|e| e.to_string())
}

/// Removes the first `copies` lines equal to `line`; any appended since they were counted stay.
fn strike(state_dir: &Path, line: &str, mut copies: usize) -> Result<(), String> {
    let _held = lock_owed(state_dir)?;
    let file = owed_file(state_dir);
    let text = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
    let rest: String = text
        .lines()
        .filter(|l| {
            let struck = *l == line && copies > 0;
            copies -= usize::from(struck);
            !struck
        })
        .map(|l| format!("{l}\n"))
        .collect();
    if rest.is_empty() {
        return std::fs::remove_file(file).map_err(|e| e.to_string());
    }
    write_atomic(&file, &rest)
}

/// Non-blocking, so one settle at a time makes a given release and no other waits for it:
/// two would each strike a copy, the second one a copy recorded after its call.
fn claim(state_dir: &Path, line: &str) -> Result<Option<FileLock>, String> {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(line.as_bytes());
    let at = digest[..4].iter().fold(0, |at, b| at << 8 | u32::from(*b));
    FileLock::try_byte(&state_dir.join("executor-owed.claims"), at.into())
}

/// Makes the releases an unreachable executor was owed, now that it answers; what is still
/// owed stays listed.
pub fn settle_owed(state_dir: &Path, program: &Path) {
    let Ok(text) = read_owed(state_dir) else {
        return;
    };
    for line in text.lines().collect::<BTreeSet<_>>() {
        let mut f = line.split('\t');
        let (Some(p), Some(pass), Some(stop)) = (f.next(), f.next(), f.next()) else {
            continue;
        };
        if Path::new(p) != program {
            continue;
        }
        let Ok(Some(_claimed)) = claim(state_dir, line) else {
            continue;
        };
        // Counted again under the claim: another settle may have made it since the read above.
        let copies = read_owed(state_dir).map_or(0, |t| t.lines().filter(|l| *l == line).count());
        if copies == 0 {
            continue;
        }
        let ex = Executor::for_pass(program.to_path_buf(), pass);
        let stopped = if stop == "1" {
            ex.call("stop", &[], None, None).map(drop)
        } else {
            Ok(())
        };
        if stopped
            .and_then(|()| ex.call("ack", &[], None, None).map(drop))
            .is_ok()
        {
            let _ = strike(state_dir, line, copies);
        }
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
        if self.executor.recoverable && self.executor.holds_pass()? {
            return Ok(());
        }
        let (commit, _) = self.inner.head(tree)?;
        self.executor.prepare("round", tree, &commit)
    }
    fn drop_round_ref(&self, _round_ref: &str) {
        if !self.executor.recoverable {
            self.executor.release();
        }
    }
    fn image_tag(&self, tree: &Path, commit: &str) -> Result<String, String> {
        self.inner.image_tag(tree, commit)
    }
    fn image_present(&self, _tag: &str) -> Result<bool, String> {
        unreachable!("a pass on an executor asks the executor, never this host's store")
    }
    fn backend_fit(&self) -> Result<(), String> {
        unreachable!("a pass on an executor asks the executor, never this host's backend")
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
        if !(self.executor.recoverable && self.executor.holds_pass()?) {
            self.executor.prepare(as_ref, tree, &commit)?;
        }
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
        let (script, fx) = (
            crate::run::REMOTE_SCRIPT,
            crate::policy_run::verification_steps(),
        );
        let fx = fx.as_str();
        let iso = crate::policy_run::isolation_steps();
        let iso = iso.as_str();
        assert!(script.contains("--workspace --bins"));
        let without = script.replace("--workspace --bins", "");
        assert_ne!(
            contract_of(script, foreign, attr, fx, iso),
            contract_of(&without, foreign, attr, fx, iso)
        );
        assert_eq!(
            contract_of(script, foreign, attr, fx, iso),
            build_contract()
        );
    }

    #[test_id(tytssm2)]
    #[test]
    fn changing_a_profiled_launch_step_changes_the_contract() {
        let iso = crate::policy_run::isolation_steps();
        let fx = crate::policy_run::verification_steps();
        for step in [
            "--network none",
            "--cap-drop ALL",
            "ctr image inspect",
            "git clone",
        ] {
            assert!(iso.contains(step), "{step}: {iso}");
            assert_ne!(
                contract_of(
                    crate::run::REMOTE_SCRIPT,
                    crate::run::FOREIGN_SCRIPT,
                    crate::spool::REMOTE_ATTR_SCRIPT,
                    &fx,
                    &iso.replace(step, ""),
                ),
                build_contract(),
                "{step}"
            );
        }
    }

    #[test_id(tcn8r3m)]
    #[test]
    fn a_report_without_a_contract_is_not_a_driver() {
        assert_eq!(read_driver("release=1\n"), None);
        assert_eq!(read_driver("release=1\ncontract=\n"), None);
        let d = read_driver(&driver_report()).unwrap();
        assert_eq!(d.contract, build_contract());
    }

    fn batch_job() -> BatchJob {
        BatchJob {
            host_addr: "192.0.2.7".into(),
            mirror_port: 9430,
            suites: Some("a,b".into()),
            maxpar: 3,
            toolchain: Some("1.2.3".into()),
            components: vec!["clippy".into(), "rustfmt".into()],
            cache_home: Some("ctl/cargo".into()),
            testenv_registry: Some("registry.example/spira".into()),
            resume_url: None,
            resume_pass: None,
            setup_alarm_secs: 45,
            cap_secs: 900,
            testenv_limits: "testenv_suite_cap = 600\n".into(),
            pids_limit: 77,
            testenv_network: spira_config::testenv_network::Network::Offline,
            testenv_security: spira_config::testenv_security::FixtureSecurity::Site(vec![
                "--cap-add".into(),
                "AUDIT_CONTROL".into(),
            ]),
            tailscale: false,
            post_guard_secs: 60,
            ctr_fit_secs: 12,
            lint: true,
            image_tag: Some("abc123".into()),
            ssh_log: PathBuf::from("ssh.log"),
            round_ref: "refs/rounds/1-abc".into(),
            round_sha: "abc".into(),
            ci_entry: Some("deploy/ci.sh all".into()),
            ci_image: Some("img:1".into()),
            ci_workdir: Some("work".into()),
            fences: "f\ttrue\n".into(),
            deny_list: "disabled\ttest:t0aaaaa\tsp-1\t-\n".into(),
            only: "unit-tests".into(),
            round_batch: "b7".into(),
            members: vec!["m1".into(), "m2".into()],
            upgrade_members: Vec::new(),
            sccache_endpoint: "http://entry:1".into(),
            check_sccache_endpoint: "http://check:2".into(),
            container: spira_config::container_backend::Backend::Podman,
            cancel: Default::default(),
        }
    }

    #[test_id(thkrvgn)]
    #[test]
    fn the_job_json_decodes_to_every_field_the_controller_sent_and_its_contract() {
        let job = batch_job();
        let got: BatchSpec = crate::job::decode(&job_json(&job, "p7")).unwrap();
        assert_eq!(
            got,
            BatchSpec {
                commit: "abc".into(),
                suites: Some("a,b".into()),
                maxpar: 3,
                toolchain: Some("1.2.3".into()),
                components: vec!["clippy".into(), "rustfmt".into()],
                cache_home: Some("ctl/cargo".into()),
                testenv_registry: Some("registry.example/spira".into()),
                setup_alarm_secs: 45,
                cap_secs: 900,
                testenv_limits: "testenv_suite_cap = 600\n".into(),
                pids_limit: 77,
                testenv_network: "offline".into(),
                testenv_fixture_security: vec!["--cap-add".into(), "AUDIT_CONTROL".into()],
                tailscale: false,
                post_guard_secs: 60,
                lint: true,
                image_tag: Some("abc123".into()),
                ci_entry: Some("deploy/ci.sh all".into()),
                ci_image: Some("img:1".into()),
                ci_workdir: Some("work".into()),
                fences: "f\ttrue\n".into(),
                deny_list: "disabled\ttest:t0aaaaa\tsp-1\t-\n".into(),
                only: "unit-tests".into(),
                round_batch: "b7".into(),
                members: vec!["m1".into(), "m2".into()],
                upgrade_members: Vec::new(),
                sccache_endpoint: "http://entry:1".into(),
                check_sccache_endpoint: "http://check:2".into(),
                resume_pass: None,
                contract: build_contract(),
            }
        );
    }

    #[test_id(tf8my6r)]
    #[test]
    fn the_attr_body_decodes_to_every_field_the_controller_sent_and_its_contract() {
        let job = AttrJob {
            host_addr: "192.0.2.7".into(),
            mirror_port: 9430,
            job: "j1".into(),
            mirror_ref: "attr-j1".into(),
            suites: "a".into(),
            build: crate::spool::Build::Unit,
            toolchain: None,
        };
        let got: AttrSpec = crate::job::decode(&attr_json(&job)).unwrap();
        assert_eq!(
            got,
            AttrSpec {
                job: "j1".into(),
                name: "attr-j1".into(),
                suites: "a".into(),
                build: "unit".into(),
                toolchain: None,
                contract: build_contract(),
            }
        );
    }

    #[test_id(trqpwav)]
    #[test]
    fn a_job_of_another_contract_or_none_is_refused_naming_both_and_the_release() {
        let sent = job_json(&batch_job(), "p7");
        for (body, theirs) in [
            (sent.replace(&build_contract(), "0ld"), "contract 0ld"),
            (
                sent.replace("\"contract\"", "\"was\""),
                "no driver contract",
            ),
        ] {
            let said = crate::job::decode::<BatchSpec>(&body).unwrap_err();
            for part in [
                theirs,
                &build_contract(),
                env!("CARGO_PKG_VERSION"),
                "install",
            ] {
                assert!(said.contains(part), "{part}: {said}");
            }
        }
    }

    #[test_id(ts5psbg)]
    #[test]
    fn a_job_of_this_contract_that_lacks_or_adds_a_key_is_refused_naming_it() {
        let sent = job_json(&batch_job(), "p7");
        let missing = sent.replace("\"ci_image\":\"img:1\",", "");
        let said = crate::job::decode::<BatchSpec>(&missing).unwrap_err();
        for part in [
            "ci_image",
            env!("CARGO_PKG_VERSION"),
            "install a round driver",
        ] {
            assert!(said.contains(part), "{part}: {said}");
        }
        let extra = sent.replacen('{', "{\"novel\":1,", 1);
        let said = crate::job::decode::<BatchSpec>(&extra).unwrap_err();
        for part in ["novel", env!("CARGO_PKG_VERSION"), "install a round driver"] {
            assert!(said.contains(part), "{part}: {said}");
        }
    }

    #[test_id(txqvmto)]
    #[test]
    fn an_ordinary_job_names_its_pass_and_a_policy_or_ci_entry_job_names_none() {
        let mut ordinary = batch_job();
        ordinary.ci_entry = None;
        ordinary.resume_url = Some("s3://ctl-bucket/ctl-prefix".into());
        let sent = job_json(&ordinary, "b.p2");
        let json: serde_json::Value = serde_json::from_str(&sent).unwrap();
        assert_eq!(json["resume_pass"], "b.p2");
        assert!(!sent.contains("ctl-bucket"), "{sent}");
        let policy = job_json(&batch_job(), "b.p2");
        let json: serde_json::Value = serde_json::from_str(&policy).unwrap();
        assert!(json["resume_pass"].is_null());
    }
}
