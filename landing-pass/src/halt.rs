//! `landing-pass halt` — stop a running pass cleanly.
//!
//! halt signals the pass named in landing.run, waits for it (SPIRA_HALT_GRACE, default 30 s)
//! before SIGKILL, tears its containers down by name, removes unpushed batch branches of
//! queue(forge) repositories, and records why. --dry-run touches nothing.

use crate::model::{LandMode, RepoRow, RunRecord};
use crate::ports::Git;
use crate::records::Files;
use crate::util::{atomic_write, iso_utc};
use std::fs;
use std::path::PathBuf;

pub trait HaltPorts {
    fn pid_alive(&self, pid: &str) -> bool;
    fn signal(&self, pid: &str, sig: i32);
    fn sleep1(&self);
    fn now(&self) -> u64;
    /// `testenv container running`: the names the selected container backend lists as running;
    /// Err when it cannot list them.
    fn running_containers(&self) -> Result<Vec<String>, String>;
    /// `testenv container down --name <c> --volumes --force-foreign`.
    fn teardown(&self, name: &str) -> bool;
    /// `queue batch show --repo <repo>`: the repo's open forge batch record, wherever the queue
    /// keeps it; empty when none is open.
    fn batch_show(&self, repo: &str) -> Result<String, String>;
}

pub struct HaltArgs {
    pub reason: String,
    pub dry_run: bool,
}

pub struct HaltCtx<'a> {
    pub files: Files,
    pub grace: u64,
    pub self_pid: u32,
    /// None when the context seam could not run: signal, but skip branch cleanup.
    pub repos: Option<&'a [RepoRow]>,
    /// Where a deleted branch's `ref/` topic is cleared.
    pub refs: &'a spira_pub::refs::RefBus,
}

/// Returns (exit code, stdout lines, stderr lines).
pub fn halt(
    cx: &HaltCtx,
    a: &HaltArgs,
    ports: &dyn HaltPorts,
    git: &dyn Git,
) -> (i32, Vec<String>, Vec<String>) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let run = cx.files.read_run().unwrap_or_default();
    let containers: Vec<String> = fs::read_to_string(cx.files.containers())
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect();
    let running =
        !run.pid.is_empty() && run.pid != cx.self_pid.to_string() && ports.pid_alive(&run.pid);
    let dash = |s: &str| {
        if s.is_empty() {
            "-".to_string()
        } else {
            s.to_string()
        }
    };
    let elapsed = || match run.started.parse::<u64>() {
        Ok(st) => format!("{}s", ports.now().saturating_sub(st)),
        Err(_) => "-".into(),
    };

    if a.dry_run {
        if !running {
            out.push("landing: no pass running".into());
            return (1, out, err);
        }
        out.push(format!(
            "landing: pass running — pid={} elapsed={} repo={} branch={} phase={}",
            run.pid,
            elapsed(),
            dash(&run.repo),
            dash(&run.branch),
            dash(&run.phase)
        ));
        for c in &containers {
            out.push(format!("landing: would tear down container {c}"));
        }
        return (0, out, err);
    }
    if !running {
        err.push("landing: no pass running — nothing to halt".into());
        return (1, out, err);
    }
    let el = elapsed();
    let reason = if a.reason.is_empty() {
        "unstated".to_string()
    } else {
        a.reason.replace('\n', " ")
    };
    let rec = format!(
        "halted={}\nreason={reason}\npid={}\nelapsed={el}\nrepo={}\nbranch={}\nphase={}\n",
        iso_utc(ports.now()),
        dash(&run.pid),
        dash(&run.repo),
        dash(&run.branch),
        dash(&run.phase)
    );
    let _ = atomic_write(&cx.files.interrupted(), &rec);
    out.push(format!(
        "landing: halting pass pid={} elapsed={el} repo={} branch={} phase={} reason={reason}",
        run.pid,
        dash(&run.repo),
        dash(&run.branch),
        dash(&run.phase)
    ));
    ports.signal(&run.pid, libc::SIGTERM);
    let mut waited = 0;
    while waited < cx.grace && ports.pid_alive(&run.pid) {
        ports.sleep1();
        waited += 1;
    }
    if ports.pid_alive(&run.pid) {
        out.push(format!(
            "landing: pass did not stop after {}s — sending SIGKILL",
            cx.grace
        ));
        ports.signal(&run.pid, libc::SIGKILL);
        ports.sleep1();
    }
    // After SIGKILL the pass's own exit path does not run.
    cx.files.clear_run();

    let live = ports.running_containers();
    if let Err(why) = &live {
        out.push(format!(
            "landing: WARNING — cannot list running containers ({why}); tearing down every recorded one"
        ));
    }
    for c in &containers {
        if live
            .as_ref()
            .map_or(true, |live| live.iter().any(|l| l == c))
        {
            out.push(format!("landing: tearing down container {c}"));
            if !ports.teardown(c) {
                out.push(format!(
                    "landing: WARNING — could not tear down container {c}"
                ));
            }
        }
    }
    if let Some(repos) = cx.repos {
        cleanup_orphan_batch_branches(repos, ports, git, cx.refs, &mut out);
    }
    out.push(format!(
        "landing: halted — interrupted at phase={} in {} ({el})",
        dash(&run.phase),
        dash(&run.repo)
    ));
    (0, out, err)
}

/// Unpushed `spira/queue/*` branches other than the open batch's, in queue(forge) repos. A repo
/// whose open batch the queue cannot show keeps every branch: one of them may be the batch's.
fn cleanup_orphan_batch_branches(
    repos: &[RepoRow],
    ports: &dyn HaltPorts,
    git: &dyn Git,
    refs: &spira_pub::refs::RefBus,
    out: &mut Vec<String>,
) {
    for r in repos
        .iter()
        .filter(|r| r.mode == LandMode::Queue && !r.path.as_os_str().is_empty())
    {
        let open_br = match ports.batch_show(&r.name) {
            Ok(text) => text
                .lines()
                .find_map(|l| l.strip_prefix("branch=").map(String::from))
                .unwrap_or_default(),
            Err(e) => {
                out.push(format!("landing halt: WARNING — cannot tell {}'s open batch ({e}); its batch branches are left", r.name));
                continue;
            }
        };
        for br in git.refs_matching(&r.path, "refs/heads/spira/queue/*") {
            if br == open_br {
                continue;
            }
            if !git
                .refs_matching(&r.path, &format!("refs/remotes/*/{br}"))
                .is_empty()
            {
                continue;
            }
            out.push(format!(
                "landing halt: removing orphaned batch branch {br} in {}",
                r.name
            ));
            let refname = format!("refs/heads/{br}");
            if !refs.deleting(&r.name, &refname, || git.delete_branch(&r.path, &br)) {
                out.push(format!("landing halt: WARNING — could not remove {br}"));
            }
        }
    }
}

pub struct RealHalt {
    /// PATH for testenv (see [`child_path`]); None inherits the caller's.
    pub path: Option<String>,
    /// The `queue` whose `batch show` names each forge repo's open batch.
    pub queue: PathBuf,
}

/// The PATH halt's testenv runs under. landing.sh halt sourced conf.sh, which
/// rebuilt PATH with `SPIRA_PATH` first; the binary is exec'd directly (by the queue, by an
/// operator), so it must apply the same seam or a testenv on `SPIRA_PATH` is never found.
/// conf.sh's own answer (the context seam's `path`) wins; without a context, `SPIRA_PATH`
/// is prepended to the inherited PATH; with neither, None (inherit).
pub fn child_path(
    ctx_path: Option<&str>,
    spira_path: Option<&str>,
    inherited: Option<&str>,
) -> Option<String> {
    if let Some(p) = ctx_path.filter(|p| !p.is_empty()) {
        return Some(p.to_string());
    }
    let sp = spira_path.filter(|p| !p.is_empty())?;
    Some(match inherited.filter(|p| !p.is_empty()) {
        Some(i) => format!("{sp}:{i}"),
        None => sp.to_string(),
    })
}

impl HaltPorts for RealHalt {
    fn pid_alive(&self, pid: &str) -> bool {
        crate::real::pid_alive(pid)
    }
    fn signal(&self, pid: &str, sig: i32) {
        if let Ok(n) = pid.trim().parse::<i32>() {
            if n > 0 {
                unsafe {
                    libc::kill(n, sig);
                }
            }
        }
    }
    fn sleep1(&self) {
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    fn now(&self) -> u64 {
        crate::util::unix_now()
    }
    fn running_containers(&self) -> Result<Vec<String>, String> {
        let mut c = crate::util::command("testenv");
        if let Some(p) = &self.path {
            c.env("PATH", p);
        }
        c.args(["container", "running"]);
        let (rc, so, se) = crate::util::run_capture(c);
        if rc != 0 {
            return Err(format!(
                "testenv container running exited {rc}: {}",
                String::from_utf8_lossy(&se).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&so)
            .lines()
            .map(String::from)
            .collect())
    }
    fn teardown(&self, name: &str) -> bool {
        // --force-foreign: the pass that owned this container was just signalled to death,
        // so its owner may be an orphan with no ancestor relation to this process.
        // testenv by name, looked up on the PATH handed to the child (sp-gypjk); its
        // `container` subcommand replaced spira/testenv.sh (sp-s0e1k).
        let mut c = crate::util::command("testenv");
        if let Some(p) = &self.path {
            c.env("PATH", p);
        }
        c.args([
            "container",
            "down",
            "--name",
            name,
            "--volumes",
            "--force-foreign",
        ]);
        crate::util::run_capture(c).0 == 0
    }
    fn batch_show(&self, repo: &str) -> Result<String, String> {
        let mut c = crate::util::command(&self.queue);
        c.args(["batch", "show", "--repo", repo]);
        let (rc, so, se) = crate::util::run_capture(c);
        if rc != 0 {
            return Err(format!(
                "queue batch show --repo {repo} exited {rc}: {}",
                String::from_utf8_lossy(&se).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&so).into_owned())
    }
}

pub fn run_record_for_tests(
    pid: &str,
    started: &str,
    repo: &str,
    branch: &str,
    phase: &str,
) -> RunRecord {
    RunRecord {
        pid: pid.into(),
        started: started.into(),
        repo: repo.into(),
        branch: branch.into(),
        phase: phase.into(),
    }
}
