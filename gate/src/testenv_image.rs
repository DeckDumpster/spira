//! `gate testenv-image --tree <dir> --base <rev>`: a branch whose merged tree changes an input of
//! the testenv image tag gets that image while its own gate runs. The image is taken from the
//! host, else pulled, else built, as testenv does for a round; a build that fails on the tree is
//! the gate's red `image-build`, one that cannot run is no verdict, and a tree that changes no
//! input pays the diff.
//!
//! Under a gate (`GATE_IMAGE_RECORD` names a file) a cold build is started apart, to run
//! alongside the tests, and the engine settles its record once they end ([`settle`]): a build
//! still running then is left to the batcher. Under `work checks`' fence run ([`LEFT_TO_GATE_ENV`])
//! no build is started and it is deferred to the round. Where the check runner can start no container,
//! a backend that does not answer leaves the step to the gate. Otherwise the step waits.

use serde::{Deserialize, Serialize};
use spira_config::bounded::Counted as _;
use spira_config::recipe::{failing_step, is_step_header, touches_tag_input, HAND_BUILD};
use std::path::{Path, PathBuf};
use std::time::Duration;
use system_paths::boxed::NO_CONTAINERS_ENV;

pub const FENCE: &str = "testenv-image";
pub const RECORD_ENV: &str = "GATE_IMAGE_RECORD";
/// Set to `1` by `gate fence-run --left-to-gate` on the steps it runs.
pub const LEFT_TO_GATE_ENV: &str = "GATE_LEFT_TO_GATE";
/// The reason a gate red for a build that failed on the tree carries.
pub const RED_REASON: &str = "image-build";
const EVIDENCE_LINES: usize = 60;
use spira_config::recipe::{
    IMAGE_ABSENT_RC as RC_ABSENT, IMAGE_BACKEND_UNREACHABLE_RC as RC_UNREACHABLE,
};

/// What the build left, as the supervisor writes it and the engine settles it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum Record {
    Building { image: String },
    Ready { image: String },
    Red { evidence: String },
    Fault { cause: String },
}

/// What the host holds for the tree's tag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Probe {
    Ready(String),
    Absent,
    Unreachable(String),
    Unhashable(String),
    Unknown(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    Built,
    Red(String),
    Fault(String),
}

pub trait Running {
    /// The build's exit status once it has ended, within `d`.
    fn wait(&mut self, d: Duration) -> Option<i32>;
    fn stderr(&self) -> String;
}

pub trait Host {
    fn changed(&self, tree: &Path, base: &str) -> Result<Vec<String>, String>;
    fn probe(&self, tree: &Path) -> Probe;
    fn build(&self, tree: &Path, log: &Path) -> Result<Box<dyn Running + '_>, String>;
    /// Starts the supervisor ([`supervise`]) as a process of its own.
    fn detach(&self, tree: &Path, record: &Path, log: &Path) -> Result<(), String>;
    fn read(&self, p: &Path) -> Option<String>;
    fn save(&self, record: &Path, r: &Record) -> Result<(), String>;
}

pub struct Ask<'a> {
    pub tree: &'a Path,
    pub base: &'a str,
    /// Set under a gate: where the engine reads what the build left.
    pub record: Option<&'a Path>,
    /// Set under `work checks`, whose budget is shorter than a cold build.
    pub left_to_gate: bool,
    /// Set in a check runner that can start no container ([`NO_CONTAINERS_ENV`]).
    pub no_containers: bool,
    pub log: &'a Path,
}

/// The exit status and what to print.
#[derive(Debug, PartialEq, Eq)]
pub struct Verdict {
    pub rc: i32,
    pub lines: Vec<String>,
}

fn said(rc: i32, lines: &[String]) -> Verdict {
    Verdict {
        rc,
        lines: lines.to_vec(),
    }
}

fn could_not_run(cause: &str) -> Verdict {
    said(75, &[format!("{FENCE}: could not run: {cause}")])
}

fn red_lines(evidence: &str) -> Vec<String> {
    let mut l = vec![format!(
        "{FENCE}: RED {RED_REASON} — the tree's testenv image does not build"
    )];
    l.extend(evidence.lines().map(str::to_string));
    l
}

pub fn run(host: &dyn Host, ask: &Ask) -> Verdict {
    let changed = match host.changed(ask.tree, ask.base) {
        Ok(c) => c,
        Err(e) => return could_not_run(&format!("cannot read the diff against {}: {e}", ask.base)),
    };
    if !touches_tag_input(&changed) {
        let n = changed.len().max(1);
        let unit = if changed.is_empty() {
            "tree"
        } else {
            "changed-files"
        };
        return said(
            0,
            &[
                format!("{FENCE}: skipped; no testenv image input in the diff"),
                format!("fence: {FENCE} checked {n} {unit}"),
            ],
        );
    }
    match host.probe(ask.tree) {
        Probe::Ready(img) => said(
            0,
            &[
                format!("{FENCE}: {img} is in the container store"),
                format!("fence: {FENCE} checked 1 image (present)"),
            ],
        ),
        Probe::Unreachable(_) if ask.no_containers => left_for_the_gate(),
        Probe::Unreachable(why) => could_not_run(&why),
        Probe::Unknown(why) => could_not_run(&why),
        Probe::Unhashable(why) => unbuildable(host, ask, why),
        Probe::Absent if ask.left_to_gate => deferred(),
        Probe::Absent => match ask.record {
            Some(record) => start_apart(host, ask, record),
            None => wait_for_build(host, ask),
        },
    }
}

fn unbuildable(host: &dyn Host, ask: &Ask, evidence: String) -> Verdict {
    let Some(record) = ask.record else {
        return said(1, &red_lines(&evidence));
    };
    match host.save(record, &Record::Red { evidence }) {
        Ok(()) => said(
            0,
            &[
                format!("{FENCE}: the tree's image tag cannot be hashed; the gate reports it"),
                format!("fence: {FENCE} checked 1 image (unbuildable)"),
            ],
        ),
        Err(e) => could_not_run(&format!("cannot record the unbuildable image: {e}")),
    }
}

fn deferred() -> Verdict {
    said(
        0,
        &[
            format!("{FENCE}: the image is absent; its build is deferred to the round"),
            format!("fence: {FENCE} checked 1 image (build deferred)"),
        ],
    )
}

fn left_for_the_gate() -> Verdict {
    said(
        0,
        &[format!("{FENCE}: not run here, left to the gate: this check runner cannot start a container; the gate runs it before the branch lands")],
    )
}

fn start_apart(host: &dyn Host, ask: &Ask, record: &Path) -> Verdict {
    let started = host
        .save(
            record,
            &Record::Building {
                image: String::new(),
            },
        )
        .and_then(|()| host.detach(ask.tree, record, ask.log));
    if let Err(e) = started {
        return could_not_run(&format!("cannot start the image build: {e}"));
    }
    said(
        0,
        &[
            format!("{FENCE}: the image is absent; building it alongside the tests"),
            format!("fence: {FENCE} checked 1 image (build started)"),
        ],
    )
}

fn wait_for_build(host: &dyn Host, ask: &Ask) -> Verdict {
    match build(host, ask.tree, ask.log) {
        End::Built => said(
            0,
            &[
                format!("{FENCE}: the image built"),
                format!("fence: {FENCE} checked 1 image (built)"),
            ],
        ),
        End::Red(evidence) => said(1, &red_lines(&evidence)),
        End::Fault(cause) => could_not_run(&cause),
    }
}

/// Runs the build to its end and says what it was.
pub fn build(host: &dyn Host, tree: &Path, log: &Path) -> End {
    let mut running = match host.build(tree, log) {
        Ok(r) => r,
        Err(e) => return End::Fault(format!("cannot start the image build: {e}")),
    };
    let rc = loop {
        if let Some(rc) = running.wait(Duration::from_secs(5)) {
            break rc;
        }
    };
    classify(rc, &host.read(log).unwrap_or_default(), &running.stderr())
}

/// A build that ran its steps and failed is the tree's; one that never reached a step, or ran
/// out of disk, is the host's.
pub fn classify(rc: i32, log: &str, stderr: &str) -> End {
    if rc == 0 {
        return End::Built;
    }
    let lower = log.to_lowercase();
    if lower.contains("no space left on device") || log.contains("ENOSPC") {
        return End::Fault("the host is out of disk space for the image build".into());
    }
    if !log.lines().any(is_step_header) {
        let tail: Vec<&str> = stderr.lines().rev().take(8).collect();
        let tail = tail.into_iter().rev().collect::<Vec<_>>().join("\n");
        return End::Fault(format!(
            "the image build ended {rc} before any step ran: {}",
            if tail.is_empty() { "no output" } else { &tail }
        ));
    }
    End::Red(evidence(log))
}

/// The failing step, capped, and how to build it by hand.
fn evidence(log: &str) -> String {
    let lines: Vec<&str> = failing_step(log).lines().collect();
    let kept = &lines[lines.len().saturating_sub(EVIDENCE_LINES)..];
    format!(
        "{}\nBuild the image by hand from a checkout of this tree with `{HAND_BUILD}`",
        kept.join("\n")
    )
}

/// What the supervisor does: build, then leave the record the engine settles.
pub fn supervise(host: &dyn Host, tree: &Path, record: &Path, log: &Path) -> i32 {
    let end = build(host, tree, log);
    let r = match end {
        End::Built => Record::Ready {
            image: String::new(),
        },
        End::Red(evidence) => Record::Red { evidence },
        End::Fault(cause) => Record::Fault { cause },
    };
    match host.save(record, &r) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{FENCE}: cannot write {}: {e}", record.display());
            1
        }
    }
}

/// How the engine reads the record once the tests have ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Settle {
    Pass(Option<String>),
    Red(String),
    Fault(String),
}

pub fn settle(record: Option<&str>) -> Settle {
    let Some(text) = record else {
        return Settle::Pass(None);
    };
    match serde_json::from_str::<Record>(text) {
        Ok(Record::Ready { .. }) => Settle::Pass(None),
        Ok(Record::Building { .. }) => Settle::Pass(Some(
            "the testenv image was still building when the tests ended; it is left to the batcher"
                .into(),
        )),
        Ok(Record::Red { evidence }) => Settle::Red(evidence),
        Ok(Record::Fault { cause }) => Settle::Fault(cause),
        Err(e) => Settle::Fault(format!("the image build's record does not read: {e}")),
    }
}

pub struct Real;

fn testenv_command(
    args: &[&str],
    tree: &Path,
    secs: &str,
) -> Result<spira_config::bounded::Bounded, String> {
    let testenv = spira_config::release_env::tool("testenv")?;
    let mut c = spira_config::bounded::bounded_for(testenv, secs);
    c.args(["container", "image", "--tree"])
        .arg(tree)
        .args(args);
    Ok(c)
}

struct Child {
    child: spira_config::bounded::BoundedChild,
    err: PathBuf,
}

impl Running for Child {
    fn wait(&mut self, d: Duration) -> Option<i32> {
        let until = std::time::Instant::now() + d;
        loop {
            match self.child.try_wait() {
                Ok(Some(s)) => return Some(s.code().unwrap_or(1)),
                Ok(None) => {}
                Err(_) => return Some(1),
            }
            if std::time::Instant::now() >= until {
                return None;
            }
            std::thread::sleep(Duration::from_millis(200)); // clock-safe: polls a child for its exit
        }
    }
    fn stderr(&self) -> String {
        std::fs::read_to_string(&self.err).unwrap_or_default()
    }
}

impl Host for Real {
    fn changed(&self, tree: &Path, base: &str) -> Result<Vec<String>, String> {
        // batch-job: one local diff
        let out = spira_config::bounded::bounded_for("git", "60")
            .arg("-C")
            .arg(tree)
            .args(["diff", "--name-only", "-z"])
            .arg(format!("{base}...HEAD"))
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .map_err(|e| format!("git: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        Ok(String::from_utf8_lossy(&out.stdout)
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect())
    }

    fn probe(&self, tree: &Path) -> Probe {
        let mut c = match testenv_command(&["--no-build"], tree, "900") {
            Ok(c) => c,
            Err(e) => return Probe::Unknown(e),
        };
        // batch-job: a registry pull of the image
        let out = match c.output() {
            Ok(o) => o,
            Err(e) => return Probe::Unknown(format!("testenv: {e}")),
        };
        let said = String::from_utf8_lossy(&out.stderr);
        let last = said
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .to_string();
        match out.status.code() {
            Some(0) => Probe::Ready(String::from_utf8_lossy(&out.stdout).trim().to_string()),
            Some(RC_ABSENT) => Probe::Absent,
            Some(RC_UNREACHABLE) => Probe::Unreachable(last),
            Some(1) => Probe::Unhashable(said.trim().to_string()),
            code => Probe::Unknown(format!("testenv ended {code:?}: {last}")),
        }
    }

    fn build(&self, tree: &Path, log: &Path) -> Result<Box<dyn Running + '_>, String> {
        let err = log.with_extension("err");
        let errf = std::fs::File::create(&err).map_err(|e| format!("{}: {e}", err.display()))?;
        let mut c = testenv_command(&["--keep-log", &log.display().to_string()], tree, "0")?;
        // batch-job: the image build, about twenty minutes cold
        let child = c
            .stdout(std::process::Stdio::null())
            .stderr(errf)
            .spawn()
            .map_err(|e| format!("testenv: {e}"))?;
        Ok(Box::new(Child { child, err }))
    }

    fn detach(&self, tree: &Path, record: &Path, log: &Path) -> Result<(), String> {
        use std::os::unix::process::CommandExt as _;
        let me = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
        // batch-job: the supervisor outlives this step, by design
        let mut c = std::process::Command::new(me);
        c.args(["testenv-image", "--supervise", "--tree"])
            .arg(tree)
            .arg("--record")
            .arg(record)
            .arg("--log")
            .arg(log)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0);
        c.counted().spawn().map(drop).map_err(|e| e.to_string())
    }

    fn read(&self, p: &Path) -> Option<String> {
        std::fs::read_to_string(p).ok()
    }

    fn save(&self, record: &Path, r: &Record) -> Result<(), String> {
        let text = serde_json::to_string(r).map_err(|e| e.to_string())?;
        if let Some(dir) = record.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let tmp = record.with_extension("tmp");
        std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, record).map_err(|e| format!("{}: {e}", record.display()))
    }
}

const USAGE: &str = "usage: gate testenv-image --tree <dir> --base <rev>";

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
}

pub fn main(args: &[String]) -> i32 {
    let Some(tree) = flag(args, "--tree") else {
        eprintln!("{USAGE}");
        return 2;
    };
    let tree = Path::new(tree);
    if args.iter().any(|a| a == "--supervise") {
        let (Some(record), Some(log)) = (flag(args, "--record"), flag(args, "--log")) else {
            eprintln!("{USAGE}");
            return 2;
        };
        return supervise(&Real, tree, Path::new(record), Path::new(log));
    }
    let Some(base) = flag(args, "--base") else {
        eprintln!("{USAGE}");
        return 2;
    };
    let record = std::env::var(RECORD_ENV).ok().filter(|r| !r.is_empty());
    let record = record.as_deref().map(Path::new);
    let log = record.map_or_else(
        || std::env::temp_dir().join(format!("gate-testenv-image-{}.log", std::process::id())),
        |r| r.with_extension("log"),
    );
    let v = run(
        &Real,
        &Ask {
            tree,
            base,
            record,
            left_to_gate: std::env::var_os(LEFT_TO_GATE_ENV).is_some_and(|v| v == "1"),
            no_containers: std::env::var_os(NO_CONTAINERS_ENV).is_some_and(|v| v == "1"),
            log: &log,
        },
    );
    for l in &v.lines {
        if v.rc == 0 {
            println!("{l}");
        } else {
            eprintln!("{l}");
        }
    }
    v.rc
}

#[cfg(test)]
mod tests;
