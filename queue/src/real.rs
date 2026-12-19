//! The ports against the host: git, bd, the lib.sh seam, the harness scripts, the forge,
//! spira-lc, the config (spira-config library only), the clock, the environment, stdio.

/// round-vm enforces the cap on the tests itself; the outer `timeout` only catches a hang in the
/// unbounded rest (pulls, post-processing).
pub(crate) const ROUND_HANG_GUARD_FACTOR: u64 = 2;

/// The outer bound on a `round-vm run`: the suites' cap times the factor, plus what the image
/// preflight fence is allowed on top of it, because round-vm runs that fence outside the cap.
pub(crate) fn hang_guard_secs(cap: u64, preflight_limit: u64) -> u64 {
    cap.saturating_mul(ROUND_HANG_GUARD_FACTOR)
        .saturating_add(preflight_limit)
        .saturating_add(HANG_GUARD_FENCE_CLEANUP_SECS)
}

/// A fence killed at its own limit still removes its container before it exits.
const HANG_GUARD_FENCE_CLEANUP_SECS: u64 = 30;

use spira_config::bounded::Counted as _;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use crate::model::{BeadRow, LandMode, LcBeadRow, RangeCommit};
use crate::ports::*;
use crate::records::Kv;
use crate::seam::{self, Op};
use spira_config::fact_kind::FactKind;
use spira_store::lc_call::LcClient;
use spira_store::lifecycle_row::{call_idempotent_noting, Retry};

/// Close every fd >= 3 in the child before it execs. This process's own fds are already
/// close-on-exec (Rust's std opens them that way), but a caller's lock fd this process
/// never opened itself — inherited from whatever bash wrapper invoked `queue` (an
/// `exec 9>…` lock with no O_CLOEXEC) — carries none of that protection. `gate.sh` and
/// `testenv` are reached from here (the verdict pass's gate call), and
/// testenv starts podman, whose conmon daemonizes and would hold such a leaked fd forever
/// (sp-ohwg7). close_range is the fast path; a kernel too old for it (< 5.9) falls back to
/// fcntl(F_SETFD) per fd.
fn close_inherited_fds(cmd: &mut Command) {
    unsafe {
        cmd.pre_exec(|| {
            const CLOSE_RANGE_CLOEXEC: libc::c_uint = 1 << 2;
            let r = libc::syscall(
                libc::SYS_close_range,
                3u32,
                libc::c_uint::MAX,
                CLOSE_RANGE_CLOEXEC,
            );
            if r != 0 {
                for fd in 3..4096 {
                    libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                }
            }
            Ok(())
        });
    }
}

/// Run `cmd` with stdout and stderr interleaved into one capture (the `2>&1` of a
/// `$(…)`), through a temp file both descriptors share.
fn run_combined(cmd: &mut Command) -> (i32, String) {
    let path = std::env::temp_dir().join(format!("queue-out-{}-{}", std::process::id(), unique()));
    let Ok(f) = File::create(&path) else {
        return (127, String::new());
    };
    let Ok(f2) = f.try_clone() else {
        return (127, String::new());
    };
    close_inherited_fds(cmd);
    let rc = cmd
        .stdin(Stdio::null())
        .stdout(f)
        .stderr(f2)
        .counted()
        .status()
        .ok()
        .and_then(|s| s.code())
        .unwrap_or(127);
    let out = fs::read_to_string(&path).unwrap_or_default();
    let _ = fs::remove_file(&path);
    (rc, out)
}

fn unique() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::Relaxed)
}

fn ok(cmd: &mut Command) -> bool {
    close_inherited_fds(cmd);
    cmd.stdin(Stdio::null())
        .counted()
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn git_checked(cmd: &mut Command) -> Result<(), String> {
    close_inherited_fds(cmd);
    let o = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .counted()
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if o.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&o.stderr);
    let lines: Vec<&str> = err
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let tail = lines[lines.len().saturating_sub(8)..].join("; ");
    Err(if tail.is_empty() {
        format!("git exited {}", o.status)
    } else {
        tail
    })
}

fn stdout_of(cmd: &mut Command) -> Option<String> {
    close_inherited_fds(cmd);
    let o = cmd
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .counted()
        .output()
        .ok()?;
    o.status
        .success()
        .then(|| String::from_utf8_lossy(&o.stdout).to_string())
}

// ------------------------------------------------------------------------------------ git

/// (exit code, trimmed stdout, or stderr when it did not exit 0); Err when git cannot run.
fn answered(cmd: &mut Command) -> Result<(Option<i32>, String), String> {
    close_inherited_fds(cmd);
    let o = cmd
        .stdin(Stdio::null())
        .counted()
        .output()
        .map_err(|e| format!("git: {e}"))?;
    let said = if o.status.success() {
        &o.stdout
    } else {
        &o.stderr
    };
    Ok((
        o.status.code(),
        String::from_utf8_lossy(said).trim().to_string(),
    ))
}

fn parse_image_check(out: &str) -> ImageCheck {
    match out.trim().split_once(' ') {
        None if out.trim() == "present" => ImageCheck::Present,
        Some(("absent", said)) => match said.trim().split_once(" executor=") {
            Some((tag, executor)) if !tag.is_empty() && !executor.is_empty() => {
                ImageCheck::ExecutorAbsent {
                    tag: tag.to_string(),
                    executor: executor.to_string(),
                }
            }
            None if !said.trim().is_empty() && !said.trim().starts_with("executor=") => {
                ImageCheck::Absent(said.trim().to_string())
            }
            _ => {
                ImageCheck::Unreadable(format!("unrecognised image-check answer {:?}", out.trim()))
            }
        },
        _ => ImageCheck::Unreadable(format!("unrecognised image-check answer {:?}", out.trim())),
    }
}

pub struct RealGit;

fn git(repo: &Path) -> Command {
    let mut c = Command::new("git");
    c.arg("-C").arg(repo);
    c
}

/// The queue's ref writes are the sanctioned ones: they pass the reference-transaction hook's
/// landing-ref refusal from any environment.
fn update_ref_cmd(repo: &Path, refname: &str, new: &str, old: Option<&str>) -> Command {
    let mut c = git(repo);
    c.args(["update-ref", refname, new]);
    if let Some(o) = old {
        c.arg(o);
    }
    c.env("SPIRA_REF_SANCTIONED", "1");
    c
}

/// `build()` run; on a failure naming a stale lock, the lock is removed, the removal logged, and
/// the command run once more. A young lock, or a config that does not resolve, leaves the failure.
fn run_clearing_stale_lock(repo: &Path, build: impl Fn() -> Command) -> Result<(), String> {
    let attempt = || {
        let mut c = build();
        close_inherited_fds(&mut c);
        c.stdin(Stdio::null()).counted().output()
    };
    let why = |o: &std::process::Output| match String::from_utf8_lossy(&o.stderr).trim() {
        "" => o.status.to_string(),
        stderr => stderr.to_string(),
    };
    let first = attempt().map_err(|e| e.to_string())?;
    if first.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&first.stderr);
    if spira_config::git_lock::lock_in(&stderr).is_none() {
        return Err(why(&first));
    }
    let resolved =
        spira_config::process::cfg_parse::<u64>("SPIRA_GIT_LOCK_STALE_SECS").and_then(|secs| {
            spira_config::process::cfg("SPIRA_RUN").map(|run| (secs, PathBuf::from(run)))
        });
    let (secs, run) = match resolved {
        Ok(r) => r,
        Err(e) => {
            eprintln!("queue: a git lock is left in place: {e}");
            return Err(why(&first));
        }
    };
    let Some(line) =
        spira_config::git_lock::recover(&stderr, repo, secs, std::time::SystemTime::now())
    else {
        return Err(why(&first));
    };
    crate::ops::landing_log(&run, &line);
    let second = attempt().map_err(|e| e.to_string())?;
    if second.status.success() {
        Ok(())
    } else {
        Err(why(&second))
    }
}

impl Git for RealGit {
    fn rev_parse(&self, repo: &Path, rev: &str) -> Option<String> {
        stdout_of(git(repo).args(["rev-parse", "--verify", "-q", rev]))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
    fn is_ancestor(&self, repo: &Path, a: &str, b: &str) -> bool {
        ok(git(repo)
            .args(["merge-base", "--is-ancestor", a, b])
            .stderr(Stdio::null()))
    }
    fn merge_base(&self, repo: &Path, a: &str, b: &str) -> Option<String> {
        stdout_of(git(repo).args(["merge-base", a, b]).stderr(Stdio::null()))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
    fn base_conflict_paths(&self, repo: &Path, base: &str, tip: &str) -> Option<Vec<String>> {
        let o = git(repo)
            .args([
                "-c",
                &format!("attr.tree={base}"),
                "merge-tree",
                "--write-tree",
                "--name-only",
                "--no-messages",
                base,
                tip,
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .counted()
            .output()
            .ok()?;
        let so = String::from_utf8_lossy(&o.stdout);
        let tree = so.lines().next().unwrap_or("");
        if o.status.code() != Some(1)
            || tree.len() < 40
            || !tree.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return None;
        }
        let mut paths: Vec<String> = Vec::new();
        for l in so.lines().skip(1).filter(|l| !l.is_empty()) {
            if !paths.iter().any(|p| p == l) {
                paths.push(l.to_string());
            }
        }
        Some(paths)
    }
    fn revert_onto(
        &self,
        repo: &Path,
        onto: &str,
        commit: &str,
        parent: &str,
        message: &str,
        git_name: &str,
        git_email: &str,
    ) -> Result<String, Vec<String>> {
        use std::io::Write;
        let o = git(repo)
            .args(["merge-tree", "--write-tree", "--name-only", "--no-messages"])
            .arg(format!("--merge-base={commit}"))
            .args([onto, parent])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .counted()
            .output()
            .map_err(|_| Vec::new())?;
        let so = String::from_utf8_lossy(&o.stdout);
        let tree = so.lines().next().unwrap_or("").to_string();
        let tree_ok = tree.len() >= 40 && tree.bytes().all(|b| b.is_ascii_hexdigit());
        match o.status.code() {
            Some(0) if tree_ok => {}
            Some(1) if tree_ok => {
                let mut paths: Vec<String> = Vec::new();
                for l in so.lines().skip(1).filter(|l| !l.is_empty()) {
                    if !paths.iter().any(|p| p == l) {
                        paths.push(l.to_string());
                    }
                }
                return Err(paths);
            }
            _ => return Err(Vec::new()),
        }
        let mut child = git(repo)
            .arg("-c")
            .arg(format!("user.name={git_name}"))
            .arg("-c")
            .arg(format!("user.email={git_email}"))
            .args([
                "-c",
                "commit.gpgsign=false",
                "commit-tree",
                &tree,
                "-p",
                onto,
                "-F",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .counted()
            .spawn()
            .map_err(|_| Vec::new())?;
        if let Some(mut stdin) = child.stdin.take() {
            if stdin.write_all(message.as_bytes()).is_err() {
                return Err(Vec::new());
            }
        }
        let out = child.wait_with_output().map_err(|_| Vec::new())?;
        let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if out.status.success() && !sha.is_empty() {
            Ok(sha)
        } else {
            Err(Vec::new())
        }
    }
    fn update_ref(&self, repo: &Path, refname: &str, new: &str, old: Option<&str>) -> bool {
        run_clearing_stale_lock(repo, || update_ref_cmd(repo, refname, new, old)).is_ok()
    }
    fn ref_exists(&self, repo: &Path, refname: &str) -> bool {
        ok(git(repo)
            .args(["show-ref", "--verify", "--quiet", refname])
            .stderr(Stdio::null()))
    }
    fn current_branch(&self, repo: &Path) -> Option<String> {
        stdout_of(git(repo).args(["symbolic-ref", "-q", "--short", "HEAD"]))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
    fn fetch(&self, repo: &Path, remote: &str, branch: &str) -> Result<(), String> {
        run_clearing_stale_lock(repo, || {
            let mut c = git(repo);
            c.args(["fetch", "-q", remote]);
            if !branch.is_empty() {
                c.arg(branch);
            }
            c
        })
    }
    fn remote_tip(
        &self,
        repo: &Path,
        remote: &str,
        branch: &str,
    ) -> Result<Option<String>, String> {
        let o = git(repo)
            .args(["ls-remote", "--exit-code", remote])
            .arg(format!("refs/heads/{branch}"))
            .stdin(Stdio::null())
            .counted()
            .output()
            .map_err(|e| e.to_string())?;
        match o.status.code() {
            Some(0) => Ok(String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .next()
                .map(str::to_string)),
            Some(2) => Ok(None),
            _ => Err(format!(
                "ls-remote {remote} {branch}: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            )),
        }
    }
    fn log_range(&self, repo: &Path, range: &str) -> Result<Vec<RangeCommit>, String> {
        let o = git(repo)
            .args(["log", "-z", "--format=%H%x1f%P%x1f%s", range])
            .stdin(Stdio::null())
            .counted()
            .output()
            .map_err(|e| e.to_string())?;
        if !o.status.success() {
            return Err(String::from_utf8_lossy(&o.stderr).trim().to_string());
        }
        Ok(crate::publish_range::parse_log(&String::from_utf8_lossy(
            &o.stdout,
        )))
    }
    fn commit_exists(&self, repo: &Path, sha: &str) -> bool {
        ok(git(repo)
            .args(["cat-file", "-e", &format!("{sha}^{{commit}}")])
            .stderr(Stdio::null()))
    }
    fn numstat(&self, repo: &Path, a: &str, b: &str) -> Result<Vec<(String, u32, u32)>, String> {
        let o = git(repo)
            .args(["diff", "--numstat", "--no-renames", a, b])
            .stdin(Stdio::null())
            .counted()
            .output()
            .map_err(|e| e.to_string())?;
        if !o.status.success() {
            return Err(String::from_utf8_lossy(&o.stderr).trim().to_string());
        }
        Ok(String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter_map(|l| {
                let mut f = l.splitn(3, '\t');
                let (add, del, path) = (f.next()?, f.next()?, f.next()?);
                Some((
                    path.to_string(),
                    add.parse().unwrap_or(0),
                    del.parse().unwrap_or(0),
                ))
            })
            .collect())
    }
    fn path_exists(&self, repo: &Path, rev: &str, path: &str) -> bool {
        ok(git(repo)
            .args(["cat-file", "-e", &format!("{rev}:{path}")])
            .stderr(Stdio::null()))
    }
    fn file_at(&self, repo: &Path, rev: &str, path: &str) -> Option<String> {
        stdout_of(git(repo).args(["show", &format!("{rev}:{path}")]))
    }
    fn read_at(&self, repo: &Path, rev: &str, path: &str) -> Result<Option<String>, String> {
        let (code, listed) = answered(git(repo).args(["ls-tree", "--name-only", rev, "--", path]))?;
        if code != Some(0) {
            return Err(format!("git ls-tree {rev} -- {path}: {listed}"));
        }
        if listed.is_empty() {
            return Ok(None);
        }
        self.file_at(repo, rev, path)
            .map(Some)
            .ok_or_else(|| format!("{path} on {rev} could not be read"))
    }
    fn ancestry(&self, repo: &Path, a: &str, b: &str) -> Result<bool, String> {
        match answered(git(repo).args(["merge-base", "--is-ancestor", a, b]))? {
            (Some(0), _) => Ok(true),
            (Some(1), _) => Ok(false),
            (_, why) => Err(format!("git merge-base --is-ancestor {a} {b}: {why}")),
        }
    }
    fn fork_point(&self, repo: &Path, a: &str, b: &str) -> Result<String, String> {
        match answered(git(repo).args(["merge-base", a, b]))? {
            (Some(0), base) => Ok(base),
            (_, why) => Err(format!("git merge-base {a} {b}: no merge base {why}")),
        }
    }
    fn grep_files(
        &self,
        repo: &Path,
        rev: &str,
        needle: &str,
        glob: &str,
    ) -> Result<Vec<String>, String> {
        let out = git(repo)
            .args([
                "grep",
                "-l",
                "-F",
                "-e",
                needle,
                rev,
                "--",
                &format!(":(glob){glob}"),
            ])
            .counted()
            .output()
            .map_err(|e| format!("git grep at {rev}: {e}"))?;
        match out.status.code() {
            Some(0 | 1) => Ok(String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter_map(|l| l.strip_prefix(&format!("{rev}:")).map(String::from))
                .collect()),
            _ => Err(format!(
                "git grep at {rev}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )),
        }
    }
    fn branch_set(&self, repo: &Path, name: &str, sha: &str, force: bool) -> bool {
        let mut c = git(repo);
        c.arg("branch");
        if force {
            c.arg("-f");
        }
        ok(c.args([name, sha])
            .stdout(Stdio::null())
            .stderr(Stdio::null()))
    }
    fn branch_delete(&self, repo: &Path, name: &str) -> bool {
        ok(git(repo)
            .args(["branch", "-D", name])
            .stdout(Stdio::null())
            .stderr(Stdio::null()))
    }
    fn branch_delete_sanctioned(&self, repo: &Path, name: &str) -> bool {
        ok(git(repo)
            .args(["branch", "-D", name])
            .env("SPIRA_REF_SANCTIONED", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::null()))
    }
    fn branches(&self, repo: &Path, prefix: &str) -> Vec<(String, String)> {
        if let Some(tips) = spira_config::git_refs::branch_tips(repo, prefix) {
            return tips;
        }
        stdout_of(git(repo).args([
            "for-each-ref",
            "--format=%(refname:short) %(objectname)",
            prefix,
        ]))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            l.split_once(' ')
                .map(|(a, b)| (a.to_string(), b.to_string()))
        })
        .collect()
    }
    fn worktree_prune(&self, repo: &Path) {
        let _ = ok(git(repo).args(["worktree", "prune"]).stderr(Stdio::null()));
    }
    fn worktree_add_detached(&self, repo: &Path, path: &Path, sha: &str) -> bool {
        ok(git(repo)
            .args(["worktree", "add", "-q", "--detach"])
            .arg(path)
            .arg(sha)
            .stdout(Stdio::null())
            .stderr(Stdio::null()))
    }
    fn worktree_remove(&self, repo: &Path, path: &Path) {
        let _ = ok(git(repo)
            .args(["worktree", "remove", "-f"])
            .arg(path)
            .stderr(Stdio::null()));
    }
    fn worktree_reset(&self, repo: &Path, wt: &Path, sha: &str) -> Result<(), String> {
        if wt.join(".git").exists() {
            git_checked(git(wt).args(["reset", "-q", "--hard", sha]))?;
            let _ = ok(git(wt).args(["clean", "-qfd"]).stderr(Stdio::null()));
            return Ok(());
        }
        let _ = ok(git(repo).args(["worktree", "prune"]).stderr(Stdio::null()));
        if let Some(p) = wt.parent() {
            let _ = fs::create_dir_all(p);
        }
        git_checked(
            git(repo)
                .args(["worktree", "add", "-q", "--detach"])
                .arg(wt)
                .arg(sha),
        )
    }
    fn merge_no_ff(
        &self,
        wt: &Path,
        message: &str,
        tip: &str,
        git_name: &str,
        git_email: &str,
    ) -> bool {
        // The subject carries a bead title (free text): a file, never argv.
        let msg = std::env::temp_dir().join(format!(
            "queue-merge-msg-{}-{}",
            std::process::id(),
            unique()
        ));
        if fs::write(&msg, message).is_err() {
            return false;
        }
        let (name, email) = (git_name, git_email);
        let r = ok(git(wt)
            .arg("-c")
            .arg(format!("user.name={name}"))
            .arg("-c")
            .arg(format!("user.email={email}"))
            .args(["merge", "--no-edit", "--no-ff", "-F"])
            .arg(&msg)
            .arg(tip)
            .stdout(Stdio::null())
            .stderr(Stdio::null()));
        let _ = fs::remove_file(&msg);
        r
    }
    fn merge_abort(&self, wt: &Path) {
        let _ = ok(git(wt).args(["merge", "--abort"]).stderr(Stdio::null()));
    }
    fn rebase_onto(
        &self,
        repo: &Path,
        scratch: &Path,
        tip: &str,
        upstream: &str,
        onto: &str,
        git_name: &str,
        git_email: &str,
    ) -> Result<String, Vec<String>> {
        self.worktree_prune(repo);
        self.worktree_remove(repo, scratch);
        if !self.worktree_add_detached(repo, scratch, tip) {
            return Err(Vec::new());
        }
        let done = ok(git(scratch)
            .arg("-c")
            .arg(format!("user.name={git_name}"))
            .arg("-c")
            .arg(format!("user.email={git_email}"))
            .args(["rebase", "--onto", onto, upstream])
            .stdout(Stdio::null())
            .stderr(Stdio::null()));
        let result = if done {
            self.rev_parse(scratch, "HEAD").ok_or_else(Vec::new)
        } else {
            let paths = stdout_of(git(scratch).args(["diff", "--name-only", "--diff-filter=U"]))
                .unwrap_or_default();
            let _ = ok(git(scratch)
                .args(["rebase", "--abort"])
                .stderr(Stdio::null()));
            Err(paths.lines().map(str::to_string).collect())
        };
        self.worktree_remove(repo, scratch);
        result
    }
    fn resolve_into(
        &self,
        repo: &Path,
        scratch: &Path,
        job: &crate::ports::ResolveJob,
        git_name: &str,
        git_email: &str,
    ) -> rebase_stale::merge_into::Outcome {
        let g = rebase_stale::git::Git::new(repo, git_name, git_email);
        let job = rebase_stale::merge_into::Job {
            id: &job.id,
            certified_tip: &job.certified_tip,
            onto: &job.onto,
            onto_label: &job.onto_label,
            batch: &job.batch,
            scratch,
        };
        rebase_stale::merge_into::resolve_into(
            &g,
            &job,
            &rebase_stale::resolve::Rules::standard(None),
        )
    }
    fn move_branch(
        &self,
        repo: &Path,
        run: &Path,
        id: &str,
        from: &str,
        to: &str,
        old_tip: &str,
        status: &dyn Fn(&str) -> rebase_stale::seam::BeadStatus,
    ) -> Result<(), String> {
        let g = rebase_stale::git::Git::new(repo, "queue", "queue@localhost");
        rebase_stale::merge_into::move_branch_past(&g, run, id, from, to, old_tip, status)
    }
    fn prune_superseded(
        &self,
        repo: &Path,
        status: &dyn Fn(&str) -> rebase_stale::seam::BeadStatus,
    ) -> Vec<String> {
        let g = rebase_stale::git::Git::new(repo, "queue", "queue@localhost");
        rebase_stale::merge_into::prune_superseded(&g, status)
    }
    fn is_clean(&self, wt: &Path) -> bool {
        stdout_of(git(wt).args(["status", "--porcelain"]))
            .map(|s| s.trim().is_empty())
            .unwrap_or(false)
    }
}

// ------------------------------------------------------------------------------------- bd

pub struct RealBd {
    /// The store's door; bead content is its `content` verb.
    pub lc: Result<LcClient, String>,
}

impl Bd for RealBd {
    fn show(&self, ids: &[String]) -> Result<Vec<BeadRow>, String> {
        let lc = self.lc.as_ref().map_err(Clone::clone)?;
        let mut out = Vec::new();
        for chunk in ids.chunks(100) {
            let argv: Vec<&str> = ["content", "show"]
                .into_iter()
                .chain(chunk.iter().map(String::as_str))
                .chain(["--json"])
                .collect();
            let r = lc.call(&argv).map_err(String::from)?;
            if r.code != 0 {
                return Err(format!("content show exited {}: {}", r.code, r.why()));
            }
            out.extend(parse_bd_json(&r.out)?);
        }
        Ok(out)
    }
}

/// `bdjson`'s `json_only`: from the first line starting `[` or `{`; one object or a list.
pub fn parse_bd_json(text: &str) -> Result<Vec<BeadRow>, String> {
    let start = text
        .lines()
        .position(|l| l.starts_with('[') || l.starts_with('{'))
        .ok_or("bd answered no JSON")?;
    let body: String = text.lines().skip(start).collect::<Vec<_>>().join("\n");
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let items = match v {
        serde_json::Value::Array(a) => a,
        o => vec![o],
    };
    Ok(items
        .into_iter()
        .filter_map(|i| serde_json::from_value(i).ok())
        .collect())
}

// ------------------------------------------------------------------------------- lib seam

pub struct RealLib {
    pub home: PathBuf,
    /// The store's door, for the beads queue files, notes and comments on.
    pub store: RealLc,
    /// Where a store write that did not apply says why.
    pub warn: Arc<dyn Fn(&str) + Send + Sync>,
    /// How long a filing the store could not answer is resent.
    pub retry: Arc<dyn Fn() -> Result<Retry, String> + Send + Sync>,
}

impl RealLib {
    fn home_str(&self) -> String {
        self.home.display().to_string()
    }

    /// The repo registry, in-process (sp-o88bx, "wave 4.12": family W — `spira_landref`/
    /// `spira_publish_forge` — joins the family-U lookups `context()`/`readback()` no
    /// longer wait on a bash+spira-config round trip for). `Registry::from_env` (sp-k6lku,
    /// following through on sp-z3eyk's `registry_env`) is the one production door onto a
    /// registry: it resolves `SPIRA_REPO_MAP`/`SPIRA_HOME_REPO`/`SPIRA_REPO`/
    /// `SPIRA_REPO_DERIVED` in-process when this process's own (bare, unit-launched)
    /// environment lacks them, which it always does — conf.sh exports none of them.
    fn repo_registry(&self) -> spira_config::repos::Registry {
        spira_config::repos::Registry::from_env(std::env::vars().collect(), &self.home)
    }

    /// Run one seam op. `capture`: stdout is returned (logs before the answer mark are
    /// re-printed); otherwise stdout is inherited, as the bash call's was.
    fn call(&self, op: Op, vals: &[&str], capture: bool) -> (i32, String) {
        let home = self.home_str();
        let mut all = vec![home.as_str()];
        all.extend_from_slice(vals);
        // batch-job: this runs whatever its caller names, as long as that takes
        // FORK-EDGE: needs Rust homes for the lib.sh functions the remaining ops call (bead_reopen, release_claim, rebase_branch, land_subject, repo_format, pf_gate, spira_event)
        let mut cmd = Command::new("bash");
        cmd.stdin(Stdio::piped()).stderr(Stdio::inherit());
        cmd.stdout(if capture {
            Stdio::piped()
        } else {
            Stdio::inherit()
        });
        match spira_config::release_env::child_path_env_for_process() {
            Ok(e) => cmd.envs(e),
            Err(e) => return (127, e),
        };
        let Ok(mut child) = cmd.counted().spawn() else {
            return (127, String::new());
        };
        if let Some(mut si) = child.stdin.take() {
            let _ = si.write_all(&seam::stdin_bytes(op, &all));
        }
        let mut out = String::new();
        if let Some(mut so) = child.stdout.take() {
            let mut buf = Vec::new();
            let _ = so.read_to_end(&mut buf);
            out = String::from_utf8_lossy(&buf).to_string();
        }
        let rc = child.wait().ok().and_then(|s| s.code()).unwrap_or(127);
        (rc, out)
    }

    /// One bead-content write: its stdout, or why it did not apply.
    fn content(&self, args: &[&str], stdin: Option<&str>) -> Result<String, String> {
        let c = self.store.client()?;
        let argv: Vec<&str> = std::iter::once("content")
            .chain(args.iter().copied())
            .collect();
        let r = match stdin {
            Some(body) => c.call_stdin(&argv, body),
            None => c.call(&argv),
        }
        .map_err(String::from)?;
        if r.code != 0 {
            return Err(format!("exit {}: {}", r.code, r.why()));
        }
        Ok(r.out)
    }

    /// A write the filing contract judges, resent under one request id while the store cannot
    /// tell, so a reply lost at its deadline neither files twice nor reads as a refusal.
    fn file(&self, actor: &str, args: &[&str], body: &str) -> Result<String, NotFiled> {
        let client = self.store.client().map_err(NotFiled::Unknown)?;
        let retry = (self.retry)().map_err(NotFiled::Unknown)?;
        let argv: Vec<String> = std::iter::once("content")
            .chain(args.iter().copied())
            .map(str::to_string)
            .collect();
        let request = bead::filing::create_request_id(actor, &argv, Some(body));
        let r = spira_store::lc_call::as_request(&request, || {
            call_idempotent_noting(&client, &argv, Some(body), &retry, &mut || {})
        })
        .map_err(NotFiled::Unknown)?;
        match r.code {
            0 => Ok(r.out),
            _ => Err(NotFiled::Refused(r.text())),
        }
    }

    fn answer(&self, op: Op, vals: &[&str]) -> (i32, String) {
        let (rc, out) = self.call(op, vals, true);
        let (logs, ans) = seam::split_answer(&out);
        if !logs.is_empty() {
            print!("{logs}");
        }
        (rc, ans.to_string())
    }
}

fn pb(s: &str) -> Option<PathBuf> {
    (!s.is_empty()).then(|| PathBuf::from(s))
}

/// `git -C <repo> remote`, space-joined — matching the bash's own `git -C "$__p" remote
/// 2>/dev/null | tr '\n' ' '`, which `real.rs`'s callers already split back apart with
/// `split_whitespace`.
fn git_remotes(repo: &str) -> Vec<String> {
    // batch-job: git history or network operation, as long as the repository is large
    Command::new("git")
        .arg("-C")
        .arg(repo)
        .arg("remote")
        .counted()
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

fn gate_command(branch: &str, repo: &str, bead: &str, lock_wait: &str) -> Command {
    // FORK-EDGE: machine leg gate.sh
    let mut c = Command::new("gate.sh");
    c.arg(branch)
        .arg(repo)
        .env("SPIRA_GATE_BEAD", bead)
        .env("SPIRA_GATE_LOCK_WAIT", lock_wait);
    c
}

/// A key the toml in force gains only at activation, after pre-activate: absent is `None`, so it
/// stays out of `CONFIG_KEYS`, whose check would refuse the release that introduces it.
fn unregistered_is_none<T>(r: Result<T, String>) -> Result<Option<T>, String> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.contains("not a registered config key") => Ok(None),
        Err(e) => Err(e),
    }
}

/// Every key `context` must resolve; `queue check-config` refuses a registry that lacks one.
pub const CONFIG_KEYS: &[&str] = &[
    "SPIRA_GIT_NAME",
    "SPIRA_GIT_EMAIL",
    "SPIRA_MAIL_SESSION_MAILBOX",
    "SPIRA_ROUND_CERTIFY_WALL_SECS",
    "SPIRA_PREFLIGHT_TIMEOUT",
    "SPIRA_QUEUE_ROUNDS_MAX",
    "SPIRA_QUEUE_TEXT_ONLY",
    "SPIRA_PUBLISH_RED_PRIORITY",
    "SPIRA_PUBLISH_RED_ESCALATE_AFTER",
    "SPIRA_PUBLISH_SETTLE_DEFER_MAX",
    "SPIRA_DWARF_BUILD_BASE",
    "SPIRA_DWARF_BUILD_FOLDERS_PER_REPO",
];

/// The settings lib.sh's CONTEXT seam answered, from the config's declared values (`value`):
/// each by its key, the CI wall and idle limits by the repo's own key when it declares one.
pub fn context_kv(
    home: &Path,
    name: &str,
    value: &dyn Fn(&str) -> Option<String>,
) -> Result<BTreeMap<String, String>, String> {
    const KEYS: [(&str, &str); 21] = [
        ("run", "SPIRA_RUN"),
        ("queue_dir", "SPIRA_QUEUE_DIR"),
        ("releases", "SPIRA_RELEASES"),
        ("forge", "SPIRA_FORGE"),
        ("repo_map", "SPIRA_REPO_MAP"),
        ("batcher_enable", "SPIRA_BATCHER_ENABLE"),
        ("submitted_label", "SPIRA_SUBMITTED_LABEL"),
        ("pollsec", "SPIRA_QUEUE_TRANSITION_POLLSEC"),
        ("maxsec", "SPIRA_QUEUE_TRANSITION_MAXSEC"),
        ("preflight", "SPIRA_PREFLIGHT_WALL_SECS"),
        ("db", "SPIRA_DB"),
        ("ci_maxsec", "SPIRA_QUEUE_CI_MAXSEC"),
        ("ci_idle", "SPIRA_QUEUE_CI_IDLE_SEC"),
        ("infra_retries", "SPIRA_QUEUE_INFRA_RETRIES"),
        ("lock_wait", "SPIRA_QUEUE_LOCK_WAIT"),
        ("starve_max", "SPIRA_QUEUE_LOCK_STARVE_MAX"),
        ("capacity_backoff_min", "SPIRA_QUEUE_CAPACITY_BACKOFF_MIN"),
        ("capacity_backoff_max", "SPIRA_QUEUE_CAPACITY_BACKOFF_MAX"),
        ("incident_priority", "SPIRA_INCIDENT_PRIORITY"),
        ("red_tracker_label", "SPIRA_RED_TRACKER_LABEL"),
        ("mender_label", "SPIRA_MENDER_LABEL"),
    ];
    let upper: String = name
        .chars()
        .map(|c| {
            if c == '-' {
                '_'
            } else {
                c.to_ascii_uppercase()
            }
        })
        .collect();
    let suffix = if upper
        .chars()
        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    {
        upper
    } else {
        String::new()
    };
    let mut kv = BTreeMap::new();
    kv.insert("home".to_string(), home.display().to_string());
    for (field, key) in KEYS {
        let own = matches!(field, "ci_maxsec" | "ci_idle")
            .then(|| value(&format!("{key}_{suffix}")))
            .flatten()
            .filter(|v| !v.is_empty());
        let v = match own {
            Some(v) => v,
            None => value(key).ok_or_else(|| {
                format!("{key} is not a registered config key (spira/conf.d) — refusing")
            })?,
        };
        kv.insert(field.to_string(), v);
    }
    Ok(kv)
}

/// `spira_toml_resolve`: the spec, when every layer it names exists.
pub(crate) fn toml_path_of(spec: Option<&str>) -> Option<PathBuf> {
    let spec = spec.filter(|s| !s.is_empty())?;
    spec.split(':')
        .all(|f| Path::new(f).is_file())
        .then(|| PathBuf::from(spec))
}

impl Lib for RealLib {
    fn context(&self, repo: Option<&str>) -> Result<(Settings, RepoCtx), String> {
        // Every field resolves in-process: the repo registry (families U and W, sp-k6lku) and
        // the settings lib.sh's CONTEXT seam once printed, read from the one config door.
        let reg = self.repo_registry();
        let name = repo
            .map(str::to_string)
            .unwrap_or_else(|| reg.home_repo().to_string());
        let resolved = spira_config::process::config()?;
        let kv = context_kv(&self.home, &name, &|k| resolved.values.get(k).cloned())?;
        let g = |k: &str| kv.get(k).cloned().unwrap_or_default();
        let n = |k: &str, d: u64| kv.get(k).and_then(|v| v.trim().parse().ok()).unwrap_or(d);
        if g("run").is_empty() {
            return Err("SPIRA_RUN is unset after sourcing lib.sh".into());
        }
        // law-one-source-of-config: these five are not part of the lib.sh seam's kv
        // answer above (seam R1 predates spira-config) — read straight from $SPIRA_TOML
        // through the one door, never from the process environment.
        let git_name = spira_config::process::cfg("SPIRA_GIT_NAME")?;
        let git_email = spira_config::process::cfg("SPIRA_GIT_EMAIL")?;
        let mailbox = spira_config::process::cfg("SPIRA_MAIL_SESSION_MAILBOX")?;
        let round_wall_secs =
            spira_config::process::cfg_parse::<u64>("SPIRA_ROUND_CERTIFY_WALL_SECS")?;
        let preflight_limit_secs =
            spira_config::process::cfg_parse::<u64>("SPIRA_PREFLIGHT_TIMEOUT")?;
        let results_retention = spira_config::results_retention::Retention::from_config()?;
        let rounds_max = spira_config::process::cfg_parse::<usize>("SPIRA_QUEUE_ROUNDS_MAX")?;
        let text_only =
            crate::text_only::parse_allow(&spira_config::process::cfg("SPIRA_QUEUE_TEXT_ONLY")?);
        let publish_red_priority = spira_config::process::cfg("SPIRA_PUBLISH_RED_PRIORITY")?;
        let publish_red_escalate_after =
            spira_config::process::cfg_parse::<usize>("SPIRA_PUBLISH_RED_ESCALATE_AFTER")?;
        let publish_defer_max =
            match spira_config::process::cfg_parse::<usize>("SPIRA_PUBLISH_SETTLE_DEFER_MAX") {
                Ok(n) => Some(n),
                Err(e) if e.contains("not a registered config key") => None,
                Err(e) => return Err(e),
            };
        let s = Settings {
            home: PathBuf::from(g("home")),
            run: PathBuf::from(g("run")),
            queue_dir: PathBuf::from(g("queue_dir")),
            releases: pb(&g("releases")),
            forge: PathBuf::from(g("forge")),
            repo_map: pb(&g("repo_map")),
            // Every harness tool by name, on the launcher's PATH (sp-gypjk).
            batcher_bin: Some(PathBuf::from(spira_config::release_env::tool("batcher")?)),
            batcher_off: g("batcher_enable").trim() == "0",
            lc_bin: Some(PathBuf::from(spira_store::lifecycle_row::lc_bin()?)),
            submitted_label: g("submitted_label"),
            home_repo: reg.home_repo().to_string(),
            db: g("db"),
            transition_pollsec: n("pollsec", 5),
            transition_maxsec: n("maxsec", 1800),
            preflight_wall_secs: n("preflight", 240),
            verdict: VerdictSettings {
                ci_maxsec: n("ci_maxsec", 3600),
                ci_idle_sec: n("ci_idle", 600),
                infra_retries: n("infra_retries", 2),
                lock_wait: n("lock_wait", 90),
                lock_starve_max: n("starve_max", 5),
                capacity_backoff_min: n("capacity_backoff_min", 300),
                capacity_backoff_max: n("capacity_backoff_max", 3600),
                incident_priority: Some(g("incident_priority"))
                    .filter(|p| !p.trim().is_empty())
                    .unwrap_or_else(|| "1".into()),
                red_tracker_label: g("red_tracker_label"),
                mender_label: g("mender_label"),
            },
            git_name,
            git_email,
            mailbox,
            round_wall_secs,
            preflight_limit_secs,
            results_retention,
            rounds_max,
            text_only,
            publish_red_priority,
            publish_red_escalate_after,
            publish_defer_max,
            publish_no_run_secs: unregistered_is_none(spira_config::process::cfg_parse::<u64>(
                "SPIRA_PUBLISH_NO_RUN_SECS",
            ))?,
            home_ships_release: unregistered_is_none(
                spira_config::process::home_repo_ships_release(),
            )?,
            gate_timeout: unregistered_is_none(spira_config::process::cfg_parse::<u64>(
                "SPIRA_GATE_TIMEOUT",
            ))?,
            gate_lock_wait: unregistered_is_none(spira_config::process::cfg(
                "SPIRA_GATE_LOCK_WAIT",
            ))?,
        };
        let path = reg.root(&name);
        let landref = spira_config::repos::landref(&reg, &name).filter(|s| !s.is_empty());
        let env_map: std::collections::BTreeMap<String, String> = std::env::vars().collect();
        let publish = spira_config::repos::publish_forge(&reg, &name, &env_map);
        let unpublished = spira_config::repos::publishes_nowhere(&reg, &name, &env_map);
        let publish_mode = spira_config::repos::publish_mode(&reg, &name);
        let remotes = path.as_deref().map(git_remotes).unwrap_or_default();
        let path = path.map(PathBuf::from);
        let r = RepoCtx {
            mode: LandMode::parse(&reg.land(&name)).unwrap_or(LandMode::Push),
            map_land: reg
                .field(&name, spira_config::repos::Column::Land)
                .unwrap_or_default(),
            map_base: reg
                .field(&name, spira_config::repos::Column::Base)
                .unwrap_or_default(),
            name,
            path,
            landref,
            publish,
            unpublished,
            publish_mode,
            remotes,
        };
        Ok((s, r))
    }
    fn repos(&self) -> Result<Vec<String>, String> {
        // spira_repos (family U) in-process (sp-k6lku, "wave 4.13"); was `_spira_config_repo
        // all` through a bash seam call. Always non-empty: the home repo is unconditionally
        // first.
        Ok(self.repo_registry().all())
    }
    fn registry(&self) -> spira_config::repos::Registry {
        self.repo_registry()
    }
    fn toml_path(&self) -> Option<PathBuf> {
        toml_path_of(spira_config::process::spec().ok().as_deref())
    }
    fn readback(&self, name: &str) -> (String, String) {
        // repo_land/spira_landref (sp-k6lku, "wave 4.13"; spira_landref since sp-o88bx
        // "wave 4.12") both in-process now — no bash seam call at all for this op.
        let reg = self.repo_registry();
        let land = reg.land(name);
        let landref = spira_config::repos::landref(&reg, name).unwrap_or_default();
        (land, landref)
    }
    fn bead_reopen(&self, id: &str, cause: &str, suites: &str) -> bool {
        self.call(Op::BeadReopen, &[id, cause, suites], false).0 == 0
    }
    fn cause_event(&self, id: &str, cause: &str) {
        self.call(Op::CauseEvent, &[id, cause], false);
    }
    fn release_claim(&self, id: &str) {
        self.call(Op::ReleaseClaim, &[id], false);
    }
    // Through the lifecycle machine (sp-3fue0j), never a raw bd close.
    fn bead_close(&self, id: &str, reason: &str) -> bool {
        spira_store::lifecycle_row::close_landed(id, reason, "queue").is_ok()
    }
    fn bead_retire(&self, id: &str, reason: &str) -> Result<(), String> {
        spira_store::lifecycle_row::close(id, reason, "queue", None)
    }
    fn reap_landed_branch(
        &self,
        id: &str,
        repo: &str,
        branch: &str,
        why: &str,
    ) -> Result<bool, String> {
        let Some(root) = self.repo_registry().root(repo) else {
            return Ok(false);
        };
        if !RealGit.ref_exists(Path::new(&root), &format!("refs/heads/{branch}")) {
            return Ok(false);
        }
        // batch-job: the Hel's verified branch+worktree deletion (a content fence over
        // the branch's diff), bounded by its own SPIRA_REAP_TIMEOUT below.
        let timeout = std::env::var("SPIRA_REAP_TIMEOUT")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "300".into());
        // FORK-EDGE: needs a hel library entry for reap-landed-branch (hel's verified branch+worktree deletion)
        let mut c = Command::new("timeout");
        c.arg(timeout).arg("hel").arg("reap-landed-branch");
        if let Ok(f) = std::env::var("SPIRA_STATUS_FILE") {
            c.arg("--status-from").arg(f);
        }
        c.args([id, branch, &root, why])
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        match c.counted().output() {
            Ok(o) if o.status.success() => Ok(true),
            Ok(o) => {
                let t = String::from_utf8_lossy(&o.stdout).trim().to_string();
                Err(if t.is_empty() { "unknown".into() } else { t })
            }
            Err(e) => Err(e.to_string()),
        }
    }
    /// `gh-intake closeout <id> <sha> <repo>` (sp-j3fim, "wave 4.31"): gh_issue_closeout
    /// moved natively into gh-intake; this crate shells to the compiled binary by bare
    /// name now, like the other compiled tools — no lib.sh snippet
    /// backs this any more. stdout/stderr inherit straight through, exactly as the
    /// dropped seam call's own `capture: false` did.
    fn gh_issue_closeout(&self, id: &str, sha: &str, repo: &Path) {
        // FORK-EDGE: needs a gh_intake library entry for closeout (only its binary has it)
        let _ = spira_config::bounded::bounded("gh-intake")
            .args(["closeout", id, sha, &repo.display().to_string()])
            .status();
    }
    fn comment(&self, id: &str, text: &str) {
        if let Err(why) = self.content(&["comments", "add", id, text], None) {
            (self.warn)(&format!("queue: comment on {id} not recorded: {why}"));
        }
    }
    fn notify(&self, mailbox: &str, repo: &str, subject: &str, body: &str) -> bool {
        // In-process (sp-hwjsq, "wave 4.32"): queue owns this family now, so its own seam
        // call onto queue_notify_concierge is gone — lib.sh's copy is retired outright.
        crate::ops::helpers::notify(mailbox, repo, subject, body)
    }
    fn event(&self, kind: &str, title: &str, detail: &str) {
        self.call(Op::Event, &[kind, title, detail], false);
    }
    fn divergence(
        &self,
        mailbox: &str,
        queue_dir: &Path,
        repo: &str,
        path: &Path,
        forge: &str,
        local: &str,
    ) -> Divergence {
        // In-process (sp-hwjsq, "wave 4.32"); lib.sh's queue_local_check_divergence is
        // retired outright — nothing else ever called it.
        crate::ops::helpers::check_divergence(mailbox, queue_dir, repo, path, forge, local)
    }
    fn push(&self, path: &Path, remote: &str, refspec: &str) -> bool {
        // In-process (sp-hwjsq, "wave 4.32"). Stderr discarded here, as the old seam body
        // (`spira_git_push ... 2>/dev/null`) did for this call site specifically —
        // spira_git_push itself never redirected anything; that stays the caller's choice,
        // which is why the CLI shim for bash callers (below, in main.rs) does not.
        ok(crate::ops::helpers::git_push_cmd(
            path,
            &["-q".to_string(), remote.to_string(), refspec.to_string()],
        )
        .stderr(Stdio::null()))
    }
    fn push_leased(
        &self,
        path: &Path,
        remote: &str,
        refspec: &str,
        branch: &str,
        expect: &str,
    ) -> Result<(), String> {
        let o = crate::ops::helpers::git_push_cmd(
            path,
            &[
                "-q".to_string(),
                format!("--force-with-lease=refs/heads/{branch}:{expect}"),
                remote.to_string(),
                refspec.to_string(),
            ],
        )
        .stdin(Stdio::null())
        .counted()
        .output()
        .map_err(|e| e.to_string())?;
        if o.status.success() {
            return Ok(());
        }
        Err(format!(
            "push {refspec} to {remote}: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ))
    }
    fn rebase(&self, branch: &str, onto: &str, path: &Path, name: &str) -> Result<(), String> {
        let (rc, why) = self.answer(
            Op::Rebase,
            &[branch, onto, &path.display().to_string(), name],
        );
        if rc == 0 {
            Ok(())
        } else {
            Err(why)
        }
    }
    fn land_subject(&self, id: &str) -> String {
        // land_subject prints one line (the title is whitespace-collapsed); anything before
        // it inside the command substitution is not the subject.
        let (_, ans) = self.answer(Op::LandSubject, &[id]);
        let ans = ans
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .to_string();
        if ans.is_empty() {
            format!("spira: land {id}")
        } else {
            ans
        }
    }
    fn sort_rows(
        &self,
        express: &HashSet<String>,
        prio_json: &str,
        rows: &str,
    ) -> Vec<(String, String)> {
        let rows = crate::ops::helpers::parse_rows(rows);
        let (ranked, warning) = crate::ops::helpers::sort_rows(&rows, prio_json, express);
        if let Some(w) = warning {
            eprintln!("{w}");
        }
        ranked.into_iter().map(|r| (r.id, r.tip)).collect()
    }
    fn cancel_runs(&self, forge: &Path, path: &Path, branch: &str) {
        // In-process (sp-hwjsq, "wave 4.32"); lib.sh's queue_cancel_branch_runs is retired
        // outright — nothing else ever called it. Best-effort, as the old seam body
        // (`... || true; exit 0`) was: a failed cancel is logged, never surfaced to the
        // caller, who has no retry path of its own here (the next abandon does).
        crate::ops::helpers::cancel_branch_runs(forge, path, branch, "QUEUE");
    }
    fn format_batch(&self, wt: &Path, base: &str, name: &str) {
        self.call(
            Op::FormatBatch,
            &[&wt.display().to_string(), base, name],
            false,
        );
    }
    fn pf_gate(&self, branch: &str, name: &str, stamp: &str, wall_secs: u64) -> (i32, String) {
        self.answer(Op::PfGate, &[branch, name, stamp, &wall_secs.to_string()])
    }
    fn create_bug(
        &self,
        actor: &str,
        title: &str,
        priority: &str,
        labels: &str,
        body: &str,
    ) -> Result<String, NotFiled> {
        // The store's writer is spira-lc whoever calls, so the actor is recorded in the text.
        let body = format!("Filed by {actor}.\n\n{body}");
        let filed = self.file(
            actor,
            &[
                "create",
                title,
                "--type",
                "bug",
                "--priority",
                priority,
                "--labels",
                labels,
                "--body-file",
                "-",
                "--silent",
            ],
            &body,
        );
        let filed = filed.and_then(|out| match out.trim() {
            "" => Err(NotFiled::Unknown("the store named no id".into())),
            id => Ok(id.to_string()),
        });
        if let Err(NotFiled::Refused(why) | NotFiled::Unknown(why)) = &filed {
            (self.warn)(&format!("queue: bug {title:?} not filed: {why}"));
        }
        filed
    }
    fn file_flip_fix(
        &self,
        run: &Path,
        repo: &str,
        title: &str,
        body: &str,
        test: &str,
    ) -> Result<String, String> {
        gate::flip::file_flip(
            &spira_config::bounded::Bounded::output,
            &run.join("tmp"),
            repo,
            title,
            body,
            None,
            test,
        )
    }
    fn fix_records(&self) -> Box<dyn gate::flip::FixRecords + '_> {
        Box::new(gate::flip::StoreRecords::new(self.home.clone()))
    }
    fn record_origin(&self, actor: &str, id: &str, origin: &str) -> Result<(), NotFiled> {
        let field = format!("{}={origin}", bead::CAME_FROM_KEY);
        self.file(actor, &["update", id, "--set-metadata", &field], "")
            .map(|_| ())
    }
    fn amend_bug(&self, actor: &str, id: &str, note: &str) -> Result<bool, NotFiled> {
        if !self.bead_live(id) {
            return Ok(false);
        }
        let note = format!("Noted by {actor}.\n\n{note}");
        let noted = self.file(actor, &["note", id, "--stdin", "--writer", "queue"], &note);
        if let Err(NotFiled::Refused(why) | NotFiled::Unknown(why)) = &noted {
            (self.warn)(&format!("queue: note on {id} not recorded: {why}"));
        }
        noted.map(|_| true)
    }
    fn bead_live(&self, id: &str) -> bool {
        let shown = self
            .store
            .client()
            .and_then(|c| spira_store::lc_state::row_on(&c, id));
        matches!(shown, Ok(Some(row)) if !row.state.is_empty() && !row.terminal())
    }
}

// -------------------------------------------------------------------------------- scripts

pub const RESUBMIT_CHECK_REASON: &str = "resubmit check of a new tip, not a retry";

/// The first resubmit check of a tip is not a retry of the red that ejected the bead; a second
/// check of the same tip is, and keeps testenv's repeat guard.
fn suite_run_command(
    testenv: &str,
    check: &str,
    tip: &str,
    repo: &str,
    first_check: bool,
    tests: &[String],
    deny_list: &Path,
) -> Command {
    // FORK-EDGE: machine leg testenv (suite run)
    let mut c = Command::new(testenv);
    c.env("SPIRA_TEST_DENY_LIST", deny_list);
    if first_check {
        c.args(["--repeat-reason", RESUBMIT_CHECK_REASON]);
    }
    c.args(["--suites", check]);
    if !tests.is_empty() {
        c.args(["--tests", &tests.join(",")]);
    }
    c.args([tip, repo]);
    c
}

/// czar-fence.sh, in-process: a czar mutation of `class` passes only when
/// `SPIRA_CZAR_STAGE_<CLASS>` (from `env`, the variable the script read) is `act`; unset is
/// shadow, so a new class is contained until the operator enables it (law-guard-binds-the-caller).
pub fn czar_stage(class: &str, env: &dyn Fn(&str) -> Option<String>) -> Result<(), String> {
    if class.is_empty() {
        return Err("czar-fence: class required".into());
    }
    let var = format!(
        "SPIRA_CZAR_STAGE_{}",
        class.to_uppercase().replace('-', "_")
    );
    let stage = env(&var)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "shadow".into());
    match stage.as_str() {
        "act" => Ok(()),
        "shadow" => Err(format!(
            "czar-fence: {class} is shadow — mutation refused ({var}=act to enable)"
        )),
        other => Err(format!(
            "czar-fence: unknown stage {other} in {var} (shadow or act)"
        )),
    }
}

/// `systemctl --user show -p ActiveState --value`'s word for a unit's facts; empty when they
/// could not be read, as the command printed nothing then.
pub fn active_state_of(facts: Option<runtime::units::UnitFacts>) -> String {
    use runtime::units::UnitState::*;
    match facts.map(|f| f.state) {
        None => "",
        Some(Active) => "active",
        Some(Activating) => "activating",
        Some(Deactivating) => "deactivating",
        Some(Inactive | Absent) => "inactive",
        Some(Failed) => "failed",
    }
    .to_string()
}

/// A release build's lease and the item it reports, and the bases it was leased under.
struct HeldBuild(
    Option<(spira_config::build_dir::Lease, String)>,
    Vec<PathBuf>,
);

impl Drop for HeldBuild {
    fn drop(&mut self) {
        use spira_config::build_dir as bd;
        if let Some((l, item)) = self.0.take() {
            let report = l.report(&item);
            let released = l.release();
            eprintln!("{report}");
            bd::meter_report(&report);
            released.deleted.iter().for_each(|d| eprintln!("{d}"));
            bd::meter_evictions(&released.deleted);
            bd::reap_in_background(&self.1);
        }
    }
}

pub struct RealScripts {
    pub home: PathBuf,
}

/// The deny list as of `at`, from the test registry.
pub fn deny_list_snapshot(at: u64) -> Result<String, String> {
    let bin = spira_config::release_env::tool("test-registry")?;
    // FORK-EDGE: machine leg test-registry (deny-list snapshot at the round's first pass)
    let out = spira_config::bounded::bounded(&bin)
        .args(["deny-list", "--at", &at.to_string()])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{bin} deny-list: {e}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    Err(format!(
        "{bin} deny-list --at {at} exited {}: {}{}",
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).trim(),
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

impl Scripts for RealScripts {
    fn lint(&self, tip: &str, repo: &Path, verify: bool) -> (i32, String) {
        match landing_pass::real::lint_command(tip, repo, verify) {
            Ok(mut c) => run_combined(&mut c),
            Err(e) => (2, e),
        }
    }
    fn suite_run(
        &self,
        check: &str,
        tip: &str,
        repo: &str,
        first_check: bool,
        tests: &[String],
        deny_list: &Path,
    ) -> (i32, String) {
        match spira_config::release_env::tool("testenv") {
            Ok(testenv) => run_combined(&mut suite_run_command(
                &testenv,
                check,
                tip,
                repo,
                first_check,
                tests,
                deny_list,
            )),
            Err(e) => (2, e),
        }
    }
    fn gate(&self, branch: &str, repo: &str, bead: &str, lock_wait: &str) -> (i32, String) {
        run_combined(&mut gate_command(branch, repo, bead, lock_wait))
    }
    fn judgement_ci(
        &self,
        bin: &Path,
        s: &Settings,
        repo: &str,
        suites: &str,
        members: &str,
        evidence: &str,
    ) -> RunOut {
        let (rc, out) = run_combined(
            // FORK-EDGE: machine leg queue-judgement-ci
            Command::new(bin)
                .arg("judgement-ci")
                .arg(repo)
                .args([
                    "--suites",
                    suites,
                    "--members",
                    members,
                    "--evidence",
                    evidence,
                ])
                .arg("--home")
                .arg(&s.home)
                .arg("--run")
                .arg(&s.run)
                .arg("--db")
                .arg(&s.db),
        );
        RunOut {
            rc,
            out,
            err: String::new(),
        }
    }
    fn mail_operator(&self, subject: &str, body: &str) {
        // FORK-EDGE: needs a mail library entry that is `mail send` (kind routing, the attempt record); the suites stub `mail` on PATH
        let Ok(mut child) = spira_config::bounded::bounded("mail")
            .args([
                "send",
                "operator",
                "--from",
                "Spira Queue <queue@spira>",
                "--subject",
                subject,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return;
        };
        if let Some(mut si) = child.stdin.take() {
            let _ = si.write_all(body.as_bytes());
        }
        let _ = child.wait();
    }
    fn batcher_cut(&self, bin: &Path, repo: &str, wait_zero: bool) -> i32 {
        // batch-job: this runs whatever its caller names, as long as that takes
        // FORK-EDGE: machine leg batcher-cut
        let mut c = Command::new(bin);
        c.arg("cut").arg(repo).arg("--home").arg(&self.home);
        if wait_zero {
            c.env("SPIRA_QUEUE_BATCH_WAIT", "0");
        }
        c.stdin(Stdio::null())
            .counted()
            .status()
            .ok()
            .and_then(|s| s.code())
            .unwrap_or(127)
    }
    fn path_attribution(
        &self,
        bin: &Path,
        repo: &str,
        members: &str,
        base: &str,
        reds: &Path,
    ) -> String {
        // batch-job: path-attribute reads git diffs only
        // FORK-EDGE: machine leg path-attribution
        let out = Command::new(bin)
            .args(["path-attribute", repo, "--home"])
            .arg(&self.home)
            .args(["--members", members])
            .args(["--base", base].iter().filter(|_| !base.is_empty()))
            .arg("--reds")
            .arg(reds)
            .stdin(Stdio::null())
            .counted()
            .output();
        out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default()
    }
    fn czar_fence(&self, class: &str) -> bool {
        match czar_stage(class, &|k| std::env::var(k).ok()) {
            Ok(()) => true,
            Err(why) => {
                eprintln!("{why}");
                false
            }
        }
    }
    fn release_tool(&self) -> Result<PathBuf, String> {
        spira_config::release_env::tool("release").map(PathBuf::from)
    }
    fn build_release(
        &self,
        wt: &Path,
        who: &str,
        repo: &str,
    ) -> Result<Box<dyn std::any::Any>, String> {
        use spira_config::build_dir as bd;
        let base = spira_config::process::cfg(bd::BASE_ENV)?;
        let bases = bd::parse_bases(&base);
        if bases.is_empty() {
            return Err(format!(
                "{} is not set — set dwarf_build_base in the config document",
                bd::BASE_ENV
            ));
        }
        let ceiling = spira_config::process::cfg_parse(bd::CEILING_ENV)?;
        let mut lease = bd::lease_for_profile(
            &bases,
            who,
            repo,
            ceiling,
            bd::HolderKind::Queue,
            Some("release"),
        )
        .map_err(|e| format!("cannot lease a build directory under {base}: {e}"))?;
        lease.notes.iter().for_each(|n| eprintln!("{n}"));
        eprintln!(
            "build directory {} — {}",
            lease.dir().display(),
            lease.start()
        );
        let built_tree = lease.last_built_tree().map(String::from);
        lease.note_root(wt);
        let dir = lease.dir().to_path_buf();
        let mut held = HeldBuild(Some((lease, who.to_string())), bases);
        let script = spira_config::resolve::locate_home_for_process()?.join(bd::CLEAN_SCRIPT);
        let path = std::env::var("PATH").unwrap_or_default();
        let cleaned = bd::clean(&script, wt, &dir, &path, false, who, Some(repo));
        if let Some((lease, _)) = held.0.as_mut() {
            match (&cleaned, bd::clean_report(&dir)) {
                (Err(e), _) => lease.after_failed_clean(e),
                (Ok(_), Some(report)) => lease.note_cleaned(wt, &report),
                (Ok(_), None) => {}
            }
        }
        if let Err(e) = cleaned {
            let outcome = held
                .0
                .as_ref()
                .map_or_else(String::new, |(lease, who)| lease.report(who).to_string());
            return Err(format!(
                "selective clean of {} failed ({e}) — {outcome}; nothing was built",
                dir.display()
            ));
        }
        if let Some(tree) = built_tree {
            // A tree the repository no longer holds cannot be diffed: cargo then sees every file as new.
            if let Err(e) = gate::warm::normalize(wt, &tree) {
                eprintln!(
                    "build directory {} — not aged ({e}); every crate rebuilds",
                    dir.display()
                );
            }
        }
        let build_from = std::time::Instant::now();
        // FORK-EDGE: machine leg cargo (release build)
        let (rc, out) = run_combined(
            Command::new("cargo")
                .args(["build", "-q", "--profile", "release", "--workspace"])
                .args(spira_config::build::one_shot("release"))
                .envs(spira_config::build::cargo_home_env_from_process())
                .current_dir(wt)
                .env("CARGO_TARGET_DIR", &dir),
        );
        let took = build_from.elapsed();
        if rc != 0 {
            let tail: Vec<&str> = out.lines().rev().take(40).collect();
            return Err(format!(
                "cargo build --profile release failed (rc={rc}): {}",
                tail.into_iter().rev().collect::<Vec<_>>().join("\n")
            ));
        }
        bd::note_first_build(&dir.join("release"), took);
        let target = wt.join("target");
        fs::create_dir_all(&target).map_err(|e| e.to_string())?;
        std::os::unix::fs::symlink(dir.join("release"), target.join("release"))
            .map_err(|e| e.to_string())?;
        Ok(Box::new(held))
    }
    fn release(&self, bin: &Path, args: &[String], db: &str) -> RunOut {
        // batch-job: this runs whatever its caller names, as long as that takes
        // FORK-EDGE: machine leg release
        match Command::new(bin)
            .args(args)
            .env("SPIRA_DB", db)
            .stdin(Stdio::null())
            .counted()
            .output()
        {
            Ok(o) => RunOut {
                rc: o.status.code().unwrap_or(127),
                out: String::from_utf8_lossy(&o.stdout).to_string(),
                err: String::from_utf8_lossy(&o.stderr).to_string(),
            },
            Err(e) => RunOut {
                rc: 127,
                out: String::new(),
                err: format!("cannot run release: {e}"),
            },
        }
    }
    fn own_unit_restarted_by(&self, rel: &Path) -> Option<String> {
        let cgroup = std::fs::read_to_string(format!("{}/cgroup", system_paths::PROC_SELF)).ok()?;
        let unit = unit_of_cgroup(&cgroup)?;
        let instance = spira_config::process::cfg("SPIRA_INSTANCE")
            .ok()
            .filter(|i| !i.is_empty());
        restarted_unit(
            release::deploy::expected_here(),
            rel,
            instance.as_deref(),
            unit,
        )
    }
    /// A unit that is `Absent` was collected on exit: its exit is the one its wrapper recorded,
    /// or `Unread` when it recorded none.
    fn release_detached(
        &self,
        key: &str,
        bin: &Path,
        args: &[String],
        db: &str,
        log: &Path,
        fault_marker: Option<&Path>,
    ) -> Detached {
        use runtime::units::{UnitHandle, UnitProps, UnitSpec, Units};
        let fail = |why: String| Detached::Ended(cannot_run(why));
        let units = match runtime::units::SystemdUnits::connect(std::sync::Arc::new(
            runtime::ports::WallClock,
        )) {
            Ok(u) => u,
            Err(e) => {
                return fail(format!(
                    "cannot reach systemd to start the release in a unit of its own: {}",
                    e.0
                ))
            }
        };
        let _ = fs::remove_file(log);
        let _ = fs::remove_file(exit_record_path(log));
        let mut env: Vec<(String, String)> = std::env::vars().collect();
        env.retain(|(k, _)| k != "SPIRA_DB");
        env.push(("SPIRA_DB".into(), db.into()));
        let argv = detached_argv(bin, args, log, fault_marker);
        let spec = UnitSpec {
            task: "release-activate".into(),
            key: key.into(),
            argv,
            env,
            cwd: std::env::current_dir().ok(),
        };
        let props = UnitProps {
            output_append: Some(log.to_path_buf()),
            ..UnitProps::default()
        };
        let handle: UnitHandle = match units.start_with(&spec, &props) {
            Ok(h) => h,
            Err(e) => {
                return fail(format!(
                    "cannot start release in a unit of its own: {}",
                    e.0
                ))
            }
        };
        let started = std::time::Instant::now();
        await_detached(
            &units,
            &handle,
            log,
            &|| started.elapsed().as_secs(),
            &std::thread::sleep,
        )
    }
    fn stop_round_legs(&self, repo: &str, batch: &str) -> Result<Vec<String>, String> {
        let units =
            runtime::units::SystemdUnits::connect(std::sync::Arc::new(runtime::ports::WallClock))
                .map_err(|e| e.0)?;
        let cgroup = std::fs::read_to_string(format!("{}/cgroup", system_paths::PROC_SELF))
            .unwrap_or_default();
        runtime::units::stop_round_legs(&units, repo, batch, &|name| cgroup.contains(name))
    }
    fn round_legs_live(&self, repo: &str, batch: &str) -> bool {
        runtime::units::SystemdUnits::connect(std::sync::Arc::new(runtime::ports::WallClock))
            .map_err(|e| e.0)
            .and_then(|u| runtime::units::live_round_units(&u, repo, batch, &|_| false))
            .map_or(true, |live| !live.is_empty())
    }
    fn stop_pass_scopes(&self, repo: &str, batch: &str) -> Result<Vec<String>, String> {
        let units =
            runtime::units::SystemdUnits::connect(std::sync::Arc::new(runtime::ports::WallClock))
                .map_err(|e| e.0)?;
        runtime::units::stop_pass_scopes(&units, repo, batch)
    }
    fn unit_active_state(&self, unit: &str) -> String {
        #[cfg(target_os = "linux")]
        {
            let units = runtime::units::SystemdUnits::connect(std::sync::Arc::new(
                runtime::ports::WallClock,
            ));
            active_state_of(
                units
                    .and_then(|u| {
                        runtime::units::Units::facts(&u, &runtime::units::UnitHandle::named(unit))
                    })
                    .ok(),
            )
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = unit;
            active_state_of(None)
        }
    }
    fn round_vm(
        &self,
        tree: &Path,
        results: &Path,
        base: &str,
        round: (&str, &str),
        wall_secs: u64,
        handle: &Path,
        deny_list: Option<&Path>,
        host_only: bool,
        only: Option<&str>,
        lint_batch: Option<&str>,
        pass: Option<&str>,
    ) -> RunOut {
        run_round_vm(
            tree,
            results,
            &judged_against(base, lint_batch),
            round,
            wall_secs,
            handle,
            deny_list,
            host_only,
            only,
            pass,
        )
    }
    fn deny_list(&self, at: u64) -> Result<String, String> {
        deny_list_snapshot(at)
    }
    fn clear_landed(&self, beads: &[String]) -> Result<Vec<String>, String> {
        let bin = spira_config::release_env::tool("test-registry")?;
        // FORK-EDGE: machine leg test-registry (clear-landed: the row delete and its history row are one transaction only the registry's binary makes)
        let mut cmd = spira_config::bounded::bounded(&bin);
        cmd.arg("clear-landed");
        for b in beads {
            cmd.args(["--bead", b]);
        }
        let out = cmd
            .args(["--actor", "queue"])
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("{bin} clear-landed: {e}"))?;
        if out.status.success() {
            return Ok(String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(String::from)
                .collect());
        }
        Err(format!(
            "{bin} clear-landed exited {}: {}{}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).trim(),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
    fn recipe_sha(&self, tree: Option<&Path>) -> Option<String> {
        // FORK-EDGE: machine leg round-vm (recipe-sha)
        let mut cmd = Command::new(spira_config::release_env::tool("round-vm").ok()?);
        cmd.arg("recipe-sha");
        if let Some(t) = tree {
            cmd.arg("--tree").arg(t);
        }
        stdout_of(&mut cmd)
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
    }
    fn image_check(&self, repo: &str, tree: &Path, rev: &str) -> ImageCheck {
        let round_vm = match spira_config::release_env::tool("round-vm") {
            Ok(r) => r,
            Err(e) => return ImageCheck::Unreadable(e),
        };
        // batch-job: git archive and a tag computation, hang-guarded at 60 s
        // FORK-EDGE: machine leg round-vm (image-check)
        match Command::new("timeout")
            .args([
                "60",
                round_vm.as_str(),
                "image-check",
                "--repo",
                repo,
                "--tree",
            ])
            .arg(tree)
            .args(["--rev", rev])
            .stdin(Stdio::null())
            .counted()
            .output()
        {
            Ok(o) if o.status.code() == Some(0) => {
                parse_image_check(&String::from_utf8_lossy(&o.stdout))
            }
            Ok(o) => ImageCheck::Unreadable(String::from_utf8_lossy(&o.stderr).trim().to_string()),
            Err(e) => ImageCheck::Unreadable(format!("cannot run round-vm: {e}")),
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn repo_round_vm(
        &self,
        tree: &Path,
        results: &Path,
        entry: &gate::own::CiEntry,
        round: (&str, &str),
        wall_secs: u64,
        handle: &Path,
        deny_list: &Path,
        pass: Option<&str>,
    ) -> RunOut {
        run_round_vm(
            tree,
            results,
            &[
                "--ci-entry",
                entry.command.as_str(),
                "--ci-image",
                entry.image.as_deref().unwrap_or_default(),
                "--ci-workdir",
                entry.workdir.as_str(),
            ],
            round,
            wall_secs,
            handle,
            Some(deny_list),
            false,
            None,
            pass,
        )
    }
    fn executor_context(&self, repo: &str) -> Result<Option<ExecutorContext>, String> {
        let Some(executor) = spira_config::round_executor::read(repo)? else {
            return Ok(None);
        };
        let executor = executor.to_string_lossy().into_owned();
        let network = match spira_config::testenv_network::Network::declared() {
            Ok(n) => n.name().to_string(),
            Err(e) => format!("unreadable: {}", e.replace('\n', " ")),
        };
        let fixture_security = match spira_config::testenv_security::FixtureSecurity::declared() {
            Ok(s) => serde_json::Value::from(s.words()).to_string(),
            Err(e) => format!("unreadable: {}", e.replace('\n', " ")),
        };
        let driver = spira_config::release_env::tool("round-vm")
            .ok()
            .and_then(|bin| {
                // FORK-EDGE: machine leg round-vm (driver)
                stdout_of(Command::new(bin).arg("driver"))
            })
            .map(|t| t.lines().collect::<Vec<_>>().join(";"))
            .unwrap_or_else(|| "unreadable".into());
        let policy = match spira_config::check_policy::read(repo) {
            Ok(Some(p)) => p.identity(),
            Ok(None) => "none".into(),
            Err(e) => format!("unreadable: {e}"),
        };
        Ok(Some(ExecutorContext {
            driver,
            policy,
            network,
            fixture_security,
            executor,
        }))
    }
    fn end_executor_pass(
        &self,
        repo: &str,
        pass: &str,
        executor: Option<&str>,
        ack: bool,
    ) -> Result<(), String> {
        let bin = spira_config::release_env::tool("round-vm")?;
        // batch-job: the adapter reaches another host; bounded by its own deadline here
        // FORK-EDGE: machine leg round-vm (end-pass)
        let mut cmd = spira_config::bounded::bounded_for(&bin, "120s");
        cmd.args(["end-pass", "--repo", repo, "--pass", pass]);
        if let Some(executor) = executor {
            cmd.args(["--executor", executor]);
        }
        if ack {
            cmd.arg("--ack");
        }
        let out = cmd
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("{bin} end-pass: {e}"))?;
        match out.status.code() {
            Some(0) => Ok(()),
            code => Err(format!(
                "{bin} end-pass exited {}: {}",
                code.unwrap_or(-1),
                String::from_utf8_lossy(&out.stderr).trim()
            )),
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn policy_round_vm(
        &self,
        tree: &Path,
        results: &Path,
        run: &spira_config::check_policy::RoundRun,
        round: (&str, &str),
        wall_secs: u64,
        handle: &Path,
        deny_list: &Path,
        pass: Option<&str>,
    ) -> RunOut {
        let spec = results.with_extension("policy-run.json");
        let written = serde_json::to_string(run)
            .map_err(|e| e.to_string())
            .and_then(|t| fs::write(&spec, t).map_err(|e| e.to_string()));
        if let Err(e) = written {
            return RunOut {
                rc: 127,
                out: String::new(),
                err: format!("cannot write {}: {e}", spec.display()),
            };
        }
        let spec_arg = spec.to_string_lossy();
        run_round_vm(
            tree,
            results,
            &["--policy-run", &spec_arg],
            round,
            wall_secs,
            handle,
            Some(deny_list),
            false,
            None,
            pass,
        )
    }
    fn pass_alive(&self, pid: u32) -> bool {
        // SAFETY: signal 0 only checks existence.
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }
    fn rebase_stale(&self, ids: &[String], repo: &str) -> Vec<(String, RunOut)> {
        let rebase_stale = match spira_config::release_env::tool("rebase-stale") {
            Ok(r) => r,
            Err(e) => {
                return ids
                    .iter()
                    .map(|id| {
                        (
                            id.clone(),
                            RunOut {
                                rc: 127,
                                out: String::new(),
                                err: e.clone(),
                            },
                        )
                    })
                    .collect()
            }
        };
        let width = ids.len().clamp(1, REBASE_WIDTH);
        let next = std::sync::atomic::AtomicUsize::new(0);
        let slots: Vec<std::sync::Mutex<Option<RunOut>>> =
            ids.iter().map(|_| std::sync::Mutex::new(None)).collect();
        let tally = spira_config::bounded::tally();
        std::thread::scope(|sc| {
            for _ in 0..width {
                sc.spawn(|| {
                    spira_config::bounded::in_tally(tally.clone(), || loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let Some(id) = ids.get(i) else { break };
                        // batch-job: rebase-stale bounds itself by its own lock wait and gate
                        // FORK-EDGE: machine leg rebase-stale
                        let out = match Command::new(&rebase_stale)
                            .arg(id)
                            .arg(repo)
                            .stdin(Stdio::null())
                            .counted()
                            .output()
                        {
                            Ok(o) => RunOut {
                                rc: o.status.code().unwrap_or(127),
                                out: String::from_utf8_lossy(&o.stdout).to_string(),
                                err: String::from_utf8_lossy(&o.stderr).to_string(),
                            },
                            Err(e) => RunOut {
                                rc: 127,
                                out: String::new(),
                                err: format!("cannot run rebase-stale: {e}"),
                            },
                        };
                        *slots[i].lock().unwrap_or_else(|p| p.into_inner()) = Some(out);
                    })
                });
            }
        });
        ids.iter()
            .cloned()
            .zip(slots.into_iter().map(|s| {
                s.into_inner()
                    .unwrap_or_else(|p| p.into_inner())
                    .unwrap_or_default()
            }))
            .collect()
    }
    fn has_boundary_script(&self, tree: &Path) -> bool {
        tree.join("spira").join("boundary.sh").is_file()
    }
    fn boundary_sync(&self, tree: &Path) -> RunOut {
        // batch-job: a git commit in the wiki repo, bounded by git itself
        // FORK-EDGE: boundary.sh runs from the round's own tree (that tree's version, not the release's); a port would change which code runs
        match Command::new("bash")
            .arg(tree.join("spira").join("boundary.sh"))
            .arg("sync")
            .stdin(Stdio::null())
            .counted()
            .output()
        {
            Ok(o) => RunOut {
                rc: o.status.code().unwrap_or(127),
                out: String::from_utf8_lossy(&o.stdout).to_string(),
                err: String::from_utf8_lossy(&o.stderr).to_string(),
            },
            Err(e) => RunOut {
                rc: 127,
                out: String::new(),
                err: format!("cannot run boundary.sh: {e}"),
            },
        }
    }
    fn prebuild_start(&self, repo: &str, head: &str, log: &Path) -> Result<(), String> {
        use runtime::units::{UnitProps, Units};
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let units =
            runtime::units::SystemdUnits::connect(std::sync::Arc::new(runtime::ports::WallClock))
                .map_err(|e| e.0)?;
        let spec = prebuild_spec(&exe, repo, head, std::env::vars().collect());
        let props = UnitProps {
            output_append: Some(log.to_path_buf()),
            ..UnitProps::default()
        };
        units.start_with(&spec, &props).map(drop).map_err(|e| e.0)
    }
    fn rebase_waiting_start(&self, repo: &str) -> bool {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        // batch-job: the rebase pass runs as long as its gates take, detached from the landing
        // FORK-EDGE: machine leg self re-exec (rebase-waiting)
        Command::new(exe)
            .args(["rebase-waiting", repo])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .counted()
            .spawn()
            .is_ok()
    }
}

/// The unit that builds `head` of `repo` for the next gates: the `gate` beside `exe`, which is of
/// the same release and so knows the verb.
fn prebuild_spec(
    exe: &Path,
    repo: &str,
    head: &str,
    env: Vec<(String, String)>,
) -> runtime::units::UnitSpec {
    runtime::units::UnitSpec {
        task: "gate-prebuild".into(),
        key: format!("{repo}/{head}"),
        argv: vec![
            exe.with_file_name("gate").display().to_string(),
            "prebuild".into(),
            repo.into(),
        ],
        env,
        cwd: None,
    }
}

/// round-vm's words for what a pass of the harness's own tree is judged against.
fn judged_against<'a>(base: &'a str, lint_batch: Option<&'a str>) -> Vec<&'a str> {
    let mut words = vec!["--base", base];
    words.extend(lint_batch.iter().flat_map(|b| ["--lint-batch", *b]));
    words
}

#[allow(clippy::too_many_arguments)]
fn run_round_vm(
    tree: &Path,
    results: &Path,
    judged_by: &[&str],
    round: (&str, &str),
    wall_secs: u64,
    handle: &Path,
    deny_list: Option<&Path>,
    host_only: bool,
    only: Option<&str>,
    pass: Option<&str>,
) -> RunOut {
    let preflight_limit = match spira_config::process::cfg_parse::<u64>("SPIRA_PREFLIGHT_TIMEOUT") {
        Ok(n) => n,
        Err(e) => {
            return RunOut {
                rc: 127,
                out: String::new(),
                err: format!("cannot run round-vm: {e}"),
            }
        }
    };
    let round_vm = match spira_config::release_env::tool("round-vm") {
        Ok(r) => r,
        Err(e) => {
            return RunOut {
                rc: 127,
                out: String::new(),
                err: format!("cannot run round-vm: {e}"),
            }
        }
    };
    // batch-job: round-vm enforces the cap itself, on the suites alone; `hang_guard` is its hang guard
    // FORK-EDGE: machine leg round-vm (certify)
    let mut cmd = Command::new(round_vm);
    let spawned = cmd
        .arg("run")
        .arg(tree)
        .arg("--results-dir")
        .arg(results)
        .args(judged_by)
        .args(["--round-batch", round.0, "--round-repo", round.1])
        .args(on_red_hook(round.0, round.1))
        .args(
            deny_list
                .iter()
                .flat_map(|d| [OsStr::new("--deny-list"), d.as_os_str()]),
        )
        .args(
            host_only
                .then_some(["--place", "host"])
                .into_iter()
                .flatten(),
        )
        .args(only.iter().flat_map(|o| ["--only", *o]))
        .args(pass.iter().flat_map(|p| ["--pass-id", *p]))
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .counted()
        .spawn();
    let child = match spawned {
        Ok(c) => c,
        Err(e) => {
            return RunOut {
                rc: 127,
                out: String::new(),
                err: format!("cannot run round-vm: {e}"),
            }
        }
    };
    let _ = fs::write(handle, child.id().to_string());
    let done = match new_done() {
        Ok(d) => Arc::new(d),
        Err(e) => {
            return RunOut {
                rc: 127,
                out: String::new(),
                err: format!("cannot run round-vm: {e}"),
            }
        }
    };
    let guard = {
        let (group, done) = (child.id() as i32, done.clone());
        let marker = results.join(round_codes::SLOT_WAIT_FILE);
        let limit = std::time::Duration::from_secs(hang_guard_secs(wall_secs, preflight_limit));
        std::thread::spawn(move || {
            hang_guard(
                group,
                &marker,
                limit,
                std::time::Duration::from_secs(5),
                &done,
            )
        })
    };
    let waited = child.wait_with_output();
    signal_done(&done);
    let cut = guard.join().ok().flatten();
    match waited {
        Ok(o) => RunOut {
            rc: cut.unwrap_or_else(|| guard_rc(o.status)),
            out: String::from_utf8_lossy(&o.stdout).to_string(),
            err: String::from_utf8_lossy(&o.stderr).to_string(),
        },
        Err(e) => RunOut {
            rc: 127,
            out: String::new(),
            err: format!("cannot run round-vm: {e}"),
        },
    }
}

/// Ends the process group `group` once it has run `limit` without waiting for the host round
/// slot: TERM, then KILL after `kill_after`. Time spent waiting for the slot, which `marker`
/// shows, is not counted. Answers 124, or 137 when it had to kill, as `timeout -k` does; `None`
/// when `done` was signalled first. Waits on the events themselves: `done` (an eventfd), the
/// marker's directory (inotify), and one deadline.
fn hang_guard(
    group: i32,
    marker: &Path,
    limit: std::time::Duration,
    kill_after: std::time::Duration,
    done: &OwnedFd,
) -> Option<i32> {
    let dir = marker.parent().unwrap_or(Path::new("."));
    let _ = fs::create_dir_all(dir);
    let watch = watch_dir(dir);
    if watch.is_none() {
        eprintln!("queue: no inotify for the hang guard; the limit counts from the start");
    }
    let mut counted = std::time::Instant::now(); // clock-safe: the guard measures real elapsed time
    let mut held = watch.is_some() && marker.exists();
    loop {
        let wait = (!held).then(|| limit.saturating_sub(counted.elapsed()));
        if wait == Some(std::time::Duration::ZERO) {
            break;
        }
        let mut fds = vec![done.as_raw_fd()];
        fds.extend(watch.iter().map(AsRawFd::as_raw_fd));
        let ready = poll_fds(&fds, wait);
        if ready[0] {
            return None;
        }
        if let (true, Some(watch)) = (ready[1], &watch) {
            drain(watch);
            let now_held = marker.exists();
            if held && !now_held {
                counted = std::time::Instant::now(); // clock-safe: counting restarts when the slot is taken
            }
            held = now_held;
        }
    }
    // SAFETY: signals a process group this function's caller started and still waits for.
    unsafe { libc::kill(-group, libc::SIGTERM) };
    if poll_fds(&[done.as_raw_fd()], Some(kill_after))[0] {
        return Some(124);
    }
    unsafe { libc::kill(-group, libc::SIGKILL) };
    Some(137)
}

fn watch_dir(dir: &Path) -> Option<OwnedFd> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: plain syscalls; the descriptor is owned at once.
    unsafe {
        let fd = libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK);
        if fd < 0 {
            return None;
        }
        let fd = OwnedFd::from_raw_fd(fd);
        let mask = libc::IN_CREATE
            | libc::IN_DELETE
            | libc::IN_MOVED_TO
            | libc::IN_MOVED_FROM
            | libc::IN_CLOSE_WRITE;
        (libc::inotify_add_watch(fd.as_raw_fd(), c.as_ptr(), mask) >= 0).then_some(fd)
    }
}

fn drain(fd: &OwnedFd) {
    let mut buf = [0u8; 4096];
    // SAFETY: reads into a local buffer from a descriptor this function borrows.
    while unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) } > 0 {}
}

/// Blocks until one of `fds` is readable or `timeout` (forever when `None`) passes.
fn poll_fds(fds: &[i32], timeout: Option<std::time::Duration>) -> [bool; 2] {
    let mut p: Vec<libc::pollfd> = fds
        .iter()
        .map(|&fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    let ms = timeout.map_or(-1, |t| {
        t.as_millis().saturating_add(1).min(i32::MAX as u128) as i32
    });
    loop {
        // SAFETY: `p` is a valid array of `p.len()` pollfds.
        let n = unsafe { libc::poll(p.as_mut_ptr(), p.len() as libc::nfds_t, ms) };
        if n >= 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            break;
        }
    }
    let mut out = [false; 2];
    for (o, f) in out.iter_mut().zip(&p) {
        *o = f.revents != 0;
    }
    out
}

fn new_done() -> std::io::Result<OwnedFd> {
    // SAFETY: eventfd returns a fresh descriptor or -1.
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn signal_done(fd: &OwnedFd) {
    let one = 1u64;
    // SAFETY: writes eight bytes from a local to an eventfd.
    unsafe { libc::write(fd.as_raw_fd(), (&one as *const u64).cast(), 8) };
}

/// `timeout -k`'s exit. GNU's dies by SIGKILL when the kill-after fires; others exit 137.
fn guard_rc(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status
        .code()
        .unwrap_or(if status.signal() == Some(libc::SIGKILL) {
            137
        } else {
            127
        })
}

/// round-vm's `--on-red` argument: this binary's `round failed`, the suite name appended by round-vm.
/// round-vm splits it on whitespace, so a path that holds any gets no hook rather than a wrong one.
fn on_red_hook(batch: &str, repo: &str) -> Vec<String> {
    let Ok(exe) = std::env::current_exe() else {
        return vec![];
    };
    match on_red_cmd(&exe.to_string_lossy(), batch, repo) {
        Some(cmd) => vec!["--on-red".into(), cmd],
        None => {
            eprintln!("queue: no --on-red hook for {batch}: {} cannot be split on whitespace; reds are raised when the pass ends", exe.display());
            vec![]
        }
    }
}

/// A binary replaced while this process runs reads back as `<path> (deleted)`; the path is still the new binary.
fn on_red_cmd(exe: &str, batch: &str, repo: &str) -> Option<String> {
    let exe = exe.strip_suffix(" (deleted)").unwrap_or(exe);
    let cmd = format!("{exe} round failed {batch} {repo} --suite");
    (cmd.split_whitespace().count() == 6).then_some(cmd)
}

// ---------------------------------------------------------------------------------- forge

/// How many `rebase-stale` runs go at once; the engine's own per-repo lock serialises the
/// rebase itself, so this bounds only the waiting.
const REBASE_WIDTH: usize = 4;

/// The forge, in this process (`forge::client`): `gh` is its only child. A configured forge
/// that is not the default name is a fixture's stand-in, run as a program.
pub struct RealForge;

/// One forge verb on the configured `forge`.
fn forge_call(
    forge: &Path,
    verb: &str,
    repo: &Path,
    args: &[&str],
    input: Option<&[u8]>,
) -> forge::client::Reply {
    forge::client::run(&forge::client::route_of(forge), verb, repo, args, input)
}

/// What a verb whose stderr went to this process's said there, said here.
fn said(r: &forge::client::Reply) -> &forge::client::Reply {
    eprint!("{}", r.err);
    r
}

/// A verb whose stdout went to this process's: printed here, as the child printed it.
fn shown(r: forge::client::Reply) -> forge::client::Reply {
    print!("{}", r.out);
    r
}

/// `pr-preflight`/`pr-create`'s refusal: the forge's own stderr, or its exit code when it said nothing.
pub(crate) fn forge_refusal(r: &forge::client::Reply, with_rc: bool) -> String {
    let err = r.err.trim();
    match (err.is_empty(), with_rc) {
        (true, _) => format!("rc={}: (no stderr)", r.code),
        (false, true) => format!("rc={}: {err}", r.code),
        (false, false) => err.to_string(),
    }
}

pub(crate) fn arm_of(r: forge::client::Reply) -> Arm {
    if r.code == forge::cmds::PR_AUTOMERGE_UNPROTECTED {
        return Arm::Unprotected(r.out.trim().to_string());
    }
    match shown(r).ok() {
        true => Arm::Armed,
        false => Arm::Failed,
    }
}

/// `workflow-rerun`'s answer: 0 started, 3 the forge decided against it (its reason on stderr).
pub(crate) fn rerun_of(r: &forge::client::Reply) -> Rerun {
    match r.code {
        0 => Rerun::Started,
        3 => Rerun::Decided(
            r.err
                .lines()
                .find_map(|l| l.strip_prefix("forge: workflow-rerun refused: "))
                .unwrap_or("the forge refused the re-run")
                .to_string(),
        ),
        _ => Rerun::Failed,
    }
}

pub(crate) fn prs_on(out: &str, prefix: &str) -> Vec<(String, String)> {
    out.lines()
        .filter_map(|l| l.split_once(' '))
        .filter(|(_, b)| b.starts_with(prefix))
        .map(|(n, b)| (n.to_string(), b.to_string()))
        .collect()
}

impl Forge for RealForge {
    fn pr_preflight(&self, forge: &Path, repo: &Path, head: &str) -> Result<(), String> {
        let r = forge_call(forge, "pr-preflight", repo, &[head], None);
        if r.ok() {
            return Ok(());
        }
        Err(forge_refusal(&r, false))
    }
    fn pr_create(
        &self,
        forge: &Path,
        repo: &Path,
        head: &str,
        base: &str,
        title: &str,
        body: &str,
    ) -> Result<String, String> {
        let r = forge_call(
            forge,
            "pr-create",
            repo,
            &[head, base, title],
            Some(body.as_bytes()),
        );
        if !r.ok() {
            return Err(forge_refusal(&r, true));
        }
        Ok(r.out.trim().to_string())
    }
    fn pr_automerge(&self, forge: &Path, repo: &Path, pr: &str) -> Arm {
        arm_of(forge_call(
            forge,
            "pr-automerge",
            repo,
            &[pr, "merge"],
            None,
        ))
    }
    fn pr_close(&self, forge: &Path, repo: &Path, pr: &str) {
        let _ = shown(forge_call(forge, "pr-close", repo, &[pr], None));
    }
    fn queue_prs(&self, forge: &Path, repo: &Path) -> Option<Vec<(String, String)>> {
        Some(prs_on(
            &forge_call(forge, "pr-list-open", repo, &[], None).stdout()?,
            "spira/queue/",
        ))
    }
    fn publish_prs(&self, forge: &Path, repo: &Path) -> Option<Vec<(String, String)>> {
        Some(prs_on(
            &forge_call(forge, "pr-list-open", repo, &[], None).stdout()?,
            "spira/publish/",
        ))
    }
    fn pr_comment(&self, forge: &Path, repo: &Path, pr: &str, line: &str) {
        let _ = shown(forge_call(forge, "pr-comment", repo, &[pr, line], None));
    }
    fn branch_protect(&self, forge: &Path, repo: &Path, branch: &str, checks: &[&str]) -> bool {
        let args: Vec<&str> = std::iter::once(branch)
            .chain(checks.iter().copied())
            .collect();
        said(&shown(forge_call(
            forge,
            "branch-protect",
            repo,
            &args,
            None,
        )))
        .ok()
    }
    fn variable_set(
        &self,
        forge: &Path,
        repo: &Path,
        name: &str,
        value: &str,
    ) -> Result<(), String> {
        let r = forge_call(forge, "variable-set", repo, &[name], Some(value.as_bytes()));
        if r.ok() {
            return Ok(());
        }
        Err(forge_refusal(&r, true))
    }
    fn pr_state(&self, forge: &Path, repo: &Path, pr: &str) -> Option<String> {
        forge_call(forge, "pr-state", repo, &[pr], None)
            .stdout()
            .map(|s| s.trim().to_string())
    }
    fn pr_merge_commit(&self, forge: &Path, repo: &Path, pr: &str) -> Option<String> {
        forge_call(forge, "pr-merge-commit", repo, &[pr], None)
            .stdout()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
    fn check_status(&self, forge: &Path, repo: &Path, pr: &str, branch: &str) -> Option<String> {
        forge_call(forge, "check-status", repo, &[pr, branch], None).stdout()
    }
    fn pr_checks(&self, forge: &Path, repo: &Path, pr: &str) -> Option<Vec<(String, String)>> {
        let out = forge_call(forge, "pr-checks", repo, &[pr], None);
        let text = out.stdout()?;
        Some(
            text.lines()
                .filter_map(|l| {
                    let mut f = l.split_whitespace();
                    Some((f.next()?.to_string(), f.next().unwrap_or("").to_string()))
                })
                .collect(),
        )
    }
    fn run_id(&self, forge: &Path, repo: &Path, branch: &str) -> Option<String> {
        forge_call(forge, "run-id", repo, &[branch], None)
            .stdout()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
    fn run_metadata(&self, forge: &Path, repo: &Path, run: &str) -> String {
        forge_call(forge, "run-metadata", repo, &[run], None)
            .stdout()
            .unwrap_or_default()
    }
    fn fail_lines(&self, forge: &Path, repo: &Path, run: &str, suites: &str) -> String {
        forge_call(forge, "fail-lines", repo, &[run, suites], None)
            .stdout()
            .unwrap_or_default()
    }
    fn run_cancel(&self, forge: &Path, repo: &Path, run: &str) {
        let _ = shown(forge_call(forge, "run-cancel", repo, &[run], None));
    }
    fn workflow_dispatch(&self, forge: &Path, repo: &Path, ref_: &str, suites: &str) -> bool {
        said(&shown(forge_call(
            forge,
            "dispatch",
            repo,
            &[ref_, suites],
            None,
        )))
        .ok()
    }
    fn workflow_rerun(&self, forge: &Path, repo: &Path, run: &str, flip: bool) -> Rerun {
        let args: &[&str] = if flip { &[run, "--flip"] } else { &[run] };
        rerun_of(said(&forge_call(forge, "workflow-rerun", repo, args, None)))
    }
}

// ------------------------------------------------------------------------------- spira-lc

/// The store, through its one door ([`LcClient`]): the service's socket in-process, or the
/// configured program when the config declares a stand-in or direct mode.
pub struct RealLc {
    pub bin: Option<PathBuf>,
    /// The door itself; `None` takes the route the config declares for `bin`.
    pub client: Option<LcClient>,
}

/// `SPIRA_LC_TIMEOUT`, whole seconds as `timeout` read it.
fn lc_timeout() -> Result<std::time::Duration, String> {
    let t = crate::conf::nonempty("SPIRA_LC_TIMEOUT")?;
    let secs: u64 = t
        .trim()
        .trim_end_matches('s')
        .parse()
        .map_err(|e| format!("SPIRA_LC_TIMEOUT = {t:?} does not parse: {e}"))?;
    Ok(std::time::Duration::from_secs(secs))
}

impl RealLc {
    fn abandon_with(
        &self,
        batch_id: &str,
        state: &str,
        version: &str,
        actor: &str,
        reason: &str,
        uncharged: bool,
    ) -> Result<(), (i32, String)> {
        let mut argv = vec![
            "abandon-batch",
            batch_id,
            "--expect",
            state,
            "--version",
            version,
            "--actor",
            actor,
            "--reason",
            reason,
        ];
        if uncharged {
            argv.push("--uncharged");
        }
        let (rc, out) = self.run(&argv);
        if rc == 0 {
            Ok(())
        } else {
            Err((rc, out.trim().to_string()))
        }
    }
    pub fn configured(bin: Option<PathBuf>) -> Self {
        RealLc { bin, client: None }
    }

    fn client(&self) -> Result<LcClient, String> {
        if let Some(c) = &self.client {
            return Ok(c.clone());
        }
        let bin = self.bin.as_ref().ok_or("no spira-lc program")?;
        Ok(LcClient::for_bin(&bin.to_string_lossy())?.within(lc_timeout()?))
    }

    /// Each member's commits above `base`, read here with git and recorded for the service, which
    /// runs no git: a range it holds is how a cascade finds the members stacked on one another.
    /// A member whose range cannot be read or recorded is simply not recorded.
    fn record_ranges(&self, repo: &str, base: &str, members: &str) {
        let Ok(home) = spira_config::resolve::locate_home_for_process() else {
            return;
        };
        let Some(root) =
            spira_config::repos::Registry::from_env(std::env::vars().collect(), &home).root(repo)
        else {
            return;
        };
        for (_, tip) in members.split(',').filter_map(|m| m.split_once(':')) {
            let Some(out) =
                stdout_of(git(Path::new(&root)).args(["rev-list", tip, &format!("^{base}")]))
            else {
                continue;
            };
            let commits: Vec<&str> = out
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect();
            let body =
                serde_json::json!({ "repo": repo, "base": base, "tip": tip, "commits": commits })
                    .to_string();
            let _ = self.run(&["git-fact", "put", "range", "--json", &body]);
        }
    }

    /// The commit the bead's newest applied `Delivered` recorded, if its history can be read.
    pub fn delivered_sha(&self, bead: &str) -> Option<String> {
        let out = self.stdout(&["history", bead, "--machine", "bead"]).ok()?;
        let rows: Vec<serde_json::Value> = serde_json::from_str(&out).ok()?;
        rows.iter()
            .rev()
            .find(|r| r["applied"].as_bool() == Some(true) && r["event"] == "Delivered")
            .and_then(|r| json_str(&r["evidence"]["Delivered"], "merge_sha"))
    }

    /// Any answer: its code and everything it printed.
    fn run(&self, args: &[&str]) -> (i32, String) {
        let c = match self.client() {
            Ok(c) => c,
            Err(e) => return (2, e),
        };
        match c.call(args) {
            Ok(r) => (r.code, format!("{}{}", r.out, r.err)),
            Err(e) => (2, e.to_string()),
        }
    }

    /// Stdout of an answer that applied; asked twice before giving up.
    fn stdout(&self, args: &[&str]) -> Result<String, String> {
        let c = self.client()?;
        let mut last = String::new();
        for attempt in 0..2 {
            if attempt > 0 {
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            match c.call(args) {
                Ok(r) if r.code == 0 => return Ok(r.out),
                Ok(r) => {
                    let why = if r.err.trim().is_empty() {
                        r.out.trim()
                    } else {
                        r.err.trim()
                    };
                    last = format!(
                        "spira-lc {} exited {:?}: {why}",
                        args.first().unwrap_or(&""),
                        Some(r.code)
                    );
                }
                Err(e) => last = format!("spira-lc {}: {e}", args.first().unwrap_or(&"")),
            }
        }
        Err(last)
    }

    /// `rc <verb> --json <body>`, decoded as the door's wire answers.
    fn rc<T: serde::de::DeserializeOwned>(
        &self,
        verb: state_store::wire::Verb,
        body: &impl serde::Serialize,
    ) -> Result<T, String> {
        let what = format!("spira-lc rc {}", verb.word());
        let c = self.client()?;
        let body = serde_json::to_string(body).map_err(|e| format!("{what}: {e}"))?;
        let r = c
            .call(&["rc", verb.word(), "--json", &body])
            .map_err(|e| format!("{what}: {e}"))?;
        state_store::wire::decode(r.code, &r.out).map_err(|e| format!("{what}: {e}"))
    }
}

/// Whether spira-lc serves the batch machine from the control store: the store is configured and
/// the lifecycle verbs are switched onto it. Read once per process, as spira-lc reads it.
/// Parsed as spira-lc parses it, so the two never disagree on one value. Err: the config does
/// not resolve, which no reader may take for "the files are the record".
fn rounds_on_store() -> &'static Result<bool, String> {
    static ON: std::sync::OnceLock<Result<bool, String>> = std::sync::OnceLock::new();
    ON.get_or_init(|| {
        let path = crate::conf::value("SPIRA_LC_STORE_PATH")?;
        if path.trim().is_empty() {
            return Ok(false);
        }
        let on = crate::conf::value("SPIRA_LC_LIFECYCLE_ON_STORE")?;
        on.trim()
            .parse::<u8>()
            .map(|v| v != 0)
            .map_err(|e| format!("SPIRA_LC_LIFECYCLE_ON_STORE = {on:?} does not parse: {e}"))
    })
}

/// A request id no other call mints, so a retried write is its own request.
fn rc_request_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!(
        "queue/{}/{nanos}/{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}

impl crate::batches::Door for RealLc {
    fn get(&self, key: &str) -> Result<Option<state_store::Item>, String> {
        self.rc(
            state_store::wire::Verb::Get,
            &state_store::wire::Get { key: key.into() },
        )
    }
    fn list(&self, prefix: &str) -> Result<Vec<state_store::Item>, String> {
        let body = state_store::wire::List {
            prefixes: vec![prefix.into()],
            selector: state_store::Selector::Everything,
            states: Vec::new(),
            limit: None,
        };
        self.rc(state_store::wire::Verb::List, &body)
            .map(|l: state_store::wire::Listed| l.items)
    }
    fn list_in_states(
        &self,
        prefix: &str,
        states: &[String],
        limit: usize,
    ) -> Result<Vec<state_store::Item>, String> {
        let body = state_store::wire::List {
            prefixes: vec![prefix.into()],
            selector: state_store::Selector::Everything,
            states: states.to_vec(),
            limit: Some(limit),
        };
        self.rc(state_store::wire::Verb::List, &body)
            .map(|l: state_store::wire::Listed| l.items)
    }
    fn txn(&self, t: &state_store::Txn, kind: &str) -> Result<state_store::TxnResult, String> {
        let body = state_store::wire::TxnCall {
            txn: t.clone(),
            request: state_store::Request::new(&rc_request_id(), crate::ops::round::LC_ACTOR, kind),
        };
        self.rc(state_store::wire::Verb::Txn, &body)
    }
}

/// `--round`'s value: the queue's fields of the round as one JSON object.
fn round_flag(round: Option<&Kv>) -> Option<String> {
    round.map(|kv| serde_json::Value::Object(crate::batches::fields(kv)).to_string())
}

fn json_str(v: &serde_json::Value, k: &str) -> Option<String> {
    match v.get(k)? {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Null => None,
        o => Some(o.to_string()),
    }
}

fn parse_live_mends(json: &str) -> Result<Vec<(u32, String)>, String> {
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(json).map_err(|e| format!("spira-lc mending list: {e}"))?;
    rows.iter()
        .map(|r| {
            let pass = r["pass"].as_u64().and_then(|p| u32::try_from(p).ok());
            pass.zip(r["suite"].as_str())
                .map(|(p, s)| (p, s.to_string()))
                .ok_or_else(|| format!("spira-lc mending list: no pass or suite in {r}"))
        })
        .collect()
}

impl Lc for RealLc {
    fn available(&self) -> bool {
        // A program by name: whether it answers is the probe's question, not a file test.
        self.bin.is_some()
    }
    fn rounds_door(&self) -> Option<&dyn crate::batches::Door> {
        static UNRESOLVED: std::sync::OnceLock<crate::batches::Unresolved> =
            std::sync::OnceLock::new();
        match rounds_on_store() {
            Ok(true) => Some(self),
            Ok(false) => None,
            Err(e) => Some(UNRESOLVED.get_or_init(|| {
                crate::batches::Unresolved(format!("cannot tell where the rounds are: {e}"))
            })),
        }
    }
    fn batch_state(&self, batch_id: &str) -> Option<(String, String)> {
        let out = self.stdout(&["show-batch", batch_id]).ok()?;
        let v: serde_json::Value = serde_json::from_str(&out).ok()?;
        Some((json_str(&v, "state")?, json_str(&v, "version")?))
    }
    fn batch_state_checked(&self, batch_id: &str) -> Result<Option<String>, String> {
        let (rc, out) = self.run(&["show-batch", batch_id]);
        let out = out.trim();
        if rc == 1 && out == "{}" {
            return Ok(None);
        }
        serde_json::from_str::<serde_json::Value>(out)
            .ok()
            .filter(|_| rc == 0)
            .and_then(|v| json_str(&v, "state"))
            .map(Some)
            .ok_or_else(|| format!("spira-lc show-batch {batch_id} exited {rc}: {out}"))
    }
    fn batch_pass(&self, batch_id: &str) -> Option<(u32, String)> {
        let out = self.stdout(&["show-batch", batch_id]).ok()?;
        let v: serde_json::Value = serde_json::from_str(&out).ok()?;
        Some((
            v.get("pass")?.as_u64()? as u32,
            json_str(&v, "phase").unwrap_or_default(),
        ))
    }
    fn batch_passes(&self, batch_id: &str) -> Vec<serde_json::Value> {
        let Ok(out) = self.stdout(&["list", "--batches", "--batch", batch_id]) else {
            return Vec::new();
        };
        let rows: serde_json::Value = serde_json::from_str(&out).unwrap_or_default();
        rows.as_array()
            .and_then(|r| r.first())
            .and_then(|r| r["passes"].as_array().cloned())
            .unwrap_or_default()
    }
    fn batch_progress(&self, batch_id: &str) -> Option<serde_json::Value> {
        let out = self.stdout(&["show-batch", batch_id]).ok()?;
        let v: serde_json::Value = serde_json::from_str(&out).ok()?;
        v.get("progress").filter(|p| !p.is_null()).cloned()
    }
    fn create_bead(&self, id: &str) {
        let _ = self.run(&["create-bead", id, "--ready"]);
    }
    fn create_bead_in(&self, id: &str, repo: &str) {
        let _ = self.run(&["create-bead", id, "--repo", repo, "--ready"]);
    }
    fn fact(
        &self,
        bead: &str,
        kind: FactKind,
        actor: &str,
        cause: &str,
    ) -> Result<(), (i32, String)> {
        let (rc, out) = self.run(&[
            "fact",
            "add",
            bead,
            "--kind",
            kind.as_str(),
            "--actor",
            actor,
            "--cause",
            cause,
        ]);
        if rc == 0 {
            Ok(())
        } else {
            Err((rc, out.trim().to_string()))
        }
    }
    fn set_carrier(
        &self,
        members: &[&str],
        by: Option<&str>,
        only_if_unset: bool,
    ) -> Result<String, (i32, String)> {
        let mut argv = vec!["set-carrier"];
        argv.extend(members);
        match by {
            Some(id) => argv.extend(["--by", id]),
            None => argv.push("--clear"),
        }
        if only_if_unset {
            argv.push("--only-if-unset");
        }
        match self.run(&argv) {
            (0, out) => Ok(out),
            (rc, out) => Err((rc, out)),
        }
    }
    fn cut(
        &self,
        batch_id: &str,
        repo: &str,
        head: &str,
        base: &str,
        members: &str,
        actor: &str,
        round: Option<&Kv>,
    ) -> Result<String, (i32, String)> {
        self.record_ranges(repo, base, members);
        let fields = round_flag(round);
        let mut argv = vec![
            "cut",
            batch_id,
            "--repo",
            repo,
            "--head",
            head,
            "--base",
            base,
            "--members",
            members,
            "--actor",
            actor,
        ];
        argv.extend(fields.iter().flat_map(|f| ["--round", f.as_str()]));
        let (rc, out) = self.run(&argv);
        if rc != 0 {
            return Err((rc, out.trim().to_string()));
        }
        Ok(self
            .batch_state(batch_id)
            .map(|(_, version)| version)
            .unwrap_or_default())
    }
    fn stage(
        &self,
        batch_id: &str,
        repo: &str,
        head: &str,
        base: &str,
        members: &str,
        parent: &str,
        actor: &str,
    ) -> Result<String, (i32, String)> {
        self.record_ranges(repo, base, members);
        let (rc, out) = self.run(&[
            "stage",
            batch_id,
            "--repo",
            repo,
            "--head",
            head,
            "--base",
            base,
            "--members",
            members,
            "--parent",
            parent,
            "--actor",
            actor,
        ]);
        if rc != 0 {
            return Err((rc, out.trim().to_string()));
        }
        Ok(self
            .batch_state(batch_id)
            .map(|(_, version)| version)
            .unwrap_or_default())
    }
    fn promote(
        &self,
        batch_id: &str,
        head: &str,
        base: &str,
        actor: &str,
        round: Option<&Kv>,
    ) -> Result<(), (i32, String)> {
        let fields = round_flag(round);
        let mut argv = vec![
            "promote", batch_id, "--head", head, "--base", base, "--actor", actor,
        ];
        argv.extend(fields.iter().flat_map(|f| ["--round", f.as_str()]));
        let (rc, out) = self.run(&argv);
        if rc == 0 {
            Ok(())
        } else {
            Err((rc, out.trim().to_string()))
        }
    }
    fn abandon_batch(
        &self,
        batch_id: &str,
        state: &str,
        version: &str,
        actor: &str,
        reason: &str,
    ) -> Result<(), (i32, String)> {
        self.abandon_with(batch_id, state, version, actor, reason, false)
    }
    fn abandon_batch_uncharged(
        &self,
        batch_id: &str,
        state: &str,
        version: &str,
        actor: &str,
        reason: &str,
    ) -> Result<(), (i32, String)> {
        self.abandon_with(batch_id, state, version, actor, reason, true)
    }
    fn eject_member(
        &self,
        batch_id: &str,
        bead: &str,
        state: &str,
        version: &str,
        actor: &str,
        reason: &str,
        known_red: bool,
    ) -> Result<(), (i32, String)> {
        let mut args = vec![
            "eject-member",
            batch_id,
            "--bead-id",
            bead,
            "--expect",
            state,
            "--version",
            version,
            "--actor",
            actor,
            "--reason",
            reason,
        ];
        if known_red {
            args.push("--known-red");
        }
        let (rc, out) = self.run(&args);
        if rc == 0 {
            Ok(())
        } else {
            Err((rc, out.trim().to_string()))
        }
    }
    fn batch_event(
        &self,
        batch_id: &str,
        state: &str,
        version: &str,
        actor: &str,
        kind: &str,
        round: Option<&Kv>,
    ) -> Result<(), (i32, String)> {
        let fields = round_flag(round);
        let mut argv = vec![
            "event",
            "batch",
            batch_id,
            "--expect",
            state,
            "--version",
            version,
            "--actor",
            actor,
            "--kind",
            kind,
        ];
        argv.extend(fields.iter().flat_map(|f| ["--round", f.as_str()]));
        let (rc, out) = self.run(&argv);
        if rc == 0 {
            Ok(())
        } else {
            Err((rc, out.trim().to_string()))
        }
    }
    fn requeue_orphans(
        &self,
        actor: &str,
        running: &dyn Fn(&str, &str) -> bool,
    ) -> Result<String, (i32, String)> {
        let (rc, out) = self.run(&["requeue-orphans", "--actor", actor]);
        if rc != 0 {
            return Err((rc, out.trim().to_string()));
        }
        let Ok(seen) = serde_json::from_str::<serde_json::Value>(&out) else {
            return Err((
                rc,
                format!("requeue-orphans dry run unreadable: {}", out.trim()),
            ));
        };
        let live: Vec<String> = seen
            .get("repos")
            .and_then(|r| r.as_object())
            .into_iter()
            .flatten()
            .filter(|(batch, repo)| repo.as_str().is_some_and(|repo| running(repo, batch)))
            .map(|(batch, _)| batch.clone())
            .collect();
        let mut argv = vec!["requeue-orphans", "--actor", actor, "--apply"];
        argv.extend(live.iter().flat_map(|b| ["--live-round", b.as_str()]));
        let (rc, out) = self.run(&argv);
        if rc == 0 {
            Ok(out)
        } else {
            Err((rc, out.trim().to_string()))
        }
    }
    fn bead_state(&self, bead: &str) -> Option<(String, String)> {
        let out = self.stdout(&["show", bead]).ok()?;
        let v: serde_json::Value = serde_json::from_str(&out).ok()?;
        let row = v.get("bead")?;
        Some((json_str(row, "state")?, json_str(row, "version")?))
    }
    fn bead_event(
        &self,
        bead: &str,
        state: &str,
        version: &str,
        actor: &str,
        kind: &str,
    ) -> Result<(), (i32, String)> {
        let (rc, out) = self.run(&[
            "event",
            "bead",
            bead,
            "--expect",
            state,
            "--version",
            version,
            "--actor",
            actor,
            "--kind",
            kind,
        ]);
        if rc == 0 {
            Ok(())
        } else {
            Err((rc, out.trim().to_string()))
        }
    }
    fn land_batch(
        &self,
        batch_id: &str,
        version: &str,
        actor: &str,
        sha: &str,
    ) -> Result<(), (i32, String)> {
        let (rc, out) = self.run(&[
            "land",
            batch_id,
            "--expect",
            "GREEN",
            "--version",
            version,
            "--actor",
            actor,
            "--sha",
            sha,
        ]);
        if rc == 0 {
            Ok(())
        } else {
            Err((rc, out.trim().to_string()))
        }
    }
    fn probe(&self) -> Result<(), String> {
        let out = self.stdout(&["event-seq", "--head"])?;
        let head: serde_json::Value =
            serde_json::from_str(&out).map_err(|e| format!("spira-lc event-seq: {e}"))?;
        match head.get("seq") {
            Some(seq) if seq.is_u64() || seq.is_i64() => Ok(()),
            _ => Err(format!("spira-lc event-seq: no integer seq in {out:?}")),
        }
    }
    fn bead_rows(&self, state: Option<&str>) -> Result<Vec<LcBeadRow>, String> {
        let out = match state {
            Some(s) => self.stdout(&["list", "--state", s])?,
            None => self.stdout(&["list", "--live"])?,
        };
        serde_json::from_str(&out).map_err(|e| format!("spira-lc list: {e}"))
    }
    fn bead_rows_of(&self, ids: &[String]) -> Result<Vec<LcBeadRow>, String> {
        let mut rows = Vec::new();
        for chunk in ids.chunks(100) {
            let out = self.stdout(&["list", "--ids", &chunk.join(",")])?;
            rows.extend(
                serde_json::from_str::<Vec<LcBeadRow>>(&out)
                    .map_err(|e| format!("spira-lc list: {e}"))?,
            );
        }
        Ok(rows)
    }
    fn polled_rows(&self, state: &str) -> Result<Vec<LcBeadRow>, String> {
        let out = self.stdout(&["list", "--state", state])?;
        serde_json::from_str(&out).map_err(|e| format!("spira-lc list: {e}"))
    }
    fn express_ids(&self) -> Result<Vec<String>, String> {
        let out = self.stdout(&["list", "--express", "--live"])?;
        let rows: Vec<LcBeadRow> =
            serde_json::from_str(&out).map_err(|e| format!("spira-lc list: {e}"))?;
        Ok(rows.into_iter().map(|r| r.bead_id).collect())
    }
    fn fresh_read(&self, args: &[&str]) -> Result<String, String> {
        let reply = LcClient::configured()?
            .call(args)
            .map_err(|e| e.to_string())?;
        if reply.code == 0 {
            return Ok(reply.out);
        }
        Err(format!(
            "`spira-lc {}` exited {}: {}",
            args.join(" "),
            reply.code,
            reply.text()
        ))
    }
    fn bead_row(&self, bead: &str) -> Option<LcBeadRow> {
        let out = self.stdout(&["show", bead]).ok()?;
        let v: serde_json::Value = serde_json::from_str(&out).ok()?;
        serde_json::from_value(v.get("bead")?.clone()).ok()
    }
    fn mending_event(
        &self,
        batch_id: &str,
        pass: u32,
        suite: &str,
        kind: &str,
        actor: &str,
    ) -> Result<(), (i32, String)> {
        let (rc, out) = self.run(&[
            "mending",
            "event",
            batch_id,
            "--pass",
            &pass.to_string(),
            "--suite",
            suite,
            "--kind",
            kind,
            "--actor",
            actor,
        ]);
        if rc == 0 {
            Ok(())
        } else {
            Err((rc, out.trim().to_string()))
        }
    }
    fn mending_close_ended(&self, actor: &str) -> Result<(), (i32, String)> {
        let (rc, out) = self.run(&["mending", "close-ended", "--actor", actor]);
        if rc == 0 {
            Ok(())
        } else {
            Err((rc, out.trim().to_string()))
        }
    }
    fn mending_bind(
        &self,
        batch: &str,
        pass: u32,
        suite: &str,
        bead: &str,
    ) -> Result<(), (i32, String)> {
        let (rc, out) = self.run(&[
            "mending",
            "bind",
            batch,
            "--pass",
            &pass.to_string(),
            "--suite",
            suite,
            "--bead",
            bead,
            "--actor",
            "queue",
        ]);
        if rc == 0 {
            Ok(())
        } else {
            Err((rc, out.trim().to_string()))
        }
    }
    fn mend(
        &self,
        batch_id: &str,
        pass: u32,
        suite: &str,
        members: &str,
        facts: &str,
        fences: &str,
        actor: &str,
    ) -> Result<(), (i32, String)> {
        let (rc, out) = self.run(&[
            "mending",
            "mend",
            batch_id,
            "--pass",
            &pass.to_string(),
            "--suite",
            suite,
            "--members",
            members,
            "--facts",
            facts,
            "--fences",
            fences,
            "--actor",
            actor,
        ]);
        if rc == 0 {
            Ok(())
        } else {
            Err((rc, out.trim().to_string()))
        }
    }
    fn record_resolution(
        &self,
        batch: &str,
        bead: &str,
        from: &str,
        to: &str,
        actor: &str,
    ) -> Result<(), (i32, String)> {
        let (rc, out) = self.run(&[
            "mending", "resolved", batch, "--bead", bead, "--from", from, "--to", to, "--actor",
            actor,
        ]);
        if rc == 0 {
            Ok(())
        } else {
            Err((rc, out.trim().to_string()))
        }
    }
    fn hold_merge(&self, batch: &str, bead: &str, actor: &str) -> Result<(), (i32, String)> {
        let (rc, out) = self.run(&["mending", "hold", batch, "--bead", bead, "--actor", actor]);
        if rc == 0 {
            Ok(())
        } else {
            Err((rc, out.trim().to_string()))
        }
    }
    fn live_mends(&self, batch: &str) -> Result<Vec<(u32, String)>, String> {
        let out = self.stdout(&["mending", "list", "--batch", batch, "--live"])?;
        parse_live_mends(&out)
    }
    fn mend_tips(&self, batch: &str, beads: &[String]) -> Result<BTreeMap<String, String>, String> {
        let out = self.stdout(&[
            "mending",
            "tips",
            "--batch",
            batch,
            "--beads",
            &beads.join(","),
        ])?;
        let v: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&out).map_err(|e| format!("spira-lc mending tips: {e}"))?;
        Ok(v.into_iter()
            .filter_map(|(k, t)| t.as_str().map(|t| (k, t.to_string())))
            .collect())
    }
    fn mend_moves(
        &self,
        batch: &str,
        beads: &[String],
    ) -> Result<BTreeMap<String, MendMove>, String> {
        let out = self.stdout(&[
            "mending",
            "moves",
            "--batch",
            batch,
            "--beads",
            &beads.join(","),
        ])?;
        let v: BTreeMap<String, Option<MendMove>> =
            serde_json::from_str(&out).map_err(|e| format!("spira-lc mending moves: {e}"))?;
        Ok(v.into_iter().filter_map(|(k, m)| Some((k, m?))).collect())
    }
    fn certify(
        &self,
        bead: &str,
        tip: &str,
        detail: &str,
        actor: &str,
    ) -> Result<(), (i32, String)> {
        let (rc, out) = self.run(&["certify", bead, tip, "pass", detail, actor]);
        if rc == 0 {
            Ok(())
        } else {
            Err((rc, out.trim().to_string()))
        }
    }
    fn submit_only(&self, bead: &str, tip: &str, actor: &str) -> Result<(), (i32, String)> {
        let (rc, out) = self.run(&["certify", bead, tip, "submit", "queue-submit", actor]);
        if rc == 0 {
            Ok(())
        } else {
            Err((rc, out.trim().to_string()))
        }
    }
    fn retip(
        &self,
        bead: &str,
        tip: &str,
        actor: &str,
        reason: &str,
        evidence: &str,
        evidence_tip: &str,
    ) -> Result<(), (i32, String)> {
        let (rc, out) = self.run(&["retip", bead, tip, actor, reason, evidence, evidence_tip]);
        if rc == 0 {
            Ok(())
        } else {
            Err((rc, out.trim().to_string()))
        }
    }
    fn absolve(
        &self,
        bead: &str,
        tip: &str,
        actor: &str,
        reason: &str,
        evidence: &str,
        evidence_tip: &str,
    ) -> Result<(), (i32, String)> {
        let (rc, out) = self.run(&["absolve", bead, tip, actor, reason, evidence, evidence_tip]);
        if rc == 0 {
            Ok(())
        } else {
            Err((rc, out.trim().to_string()))
        }
    }
    fn round_lease(&self, repo: &str, batch: &str) -> Result<Option<RoundLease>, String> {
        let resource = format!("round/{repo}/{batch}");
        let r = self
            .client()?
            .call(&["lock", "show", &resource])
            .map_err(|e| format!("spira-lc lock show {resource}: {e}"))?;
        let said = || {
            format!(
                "spira-lc lock show {resource} exited {:?}: {} {}",
                Some(r.code),
                r.out.trim(),
                r.err.trim()
            )
        };
        match r.code {
            0 => serde_json::from_str(r.out.trim())
                .ok()
                .and_then(|v| round_lease_of(&v))
                .map(Some)
                .ok_or_else(said),
            1 => Ok(None),
            _ => Err(said()),
        }
    }
}

/// `lock show`'s answer: its token is `<main>.<sub>`, a holder's `--lease-token` is `<main>-<sub>`.
pub fn round_lease_of(v: &serde_json::Value) -> Option<RoundLease> {
    let (main, sub) = v.get("token")?.as_str()?.split_once('.')?;
    Some(RoundLease {
        holder: v.get("holder").and_then(|h| h.as_str()).map(str::to_string),
        token: format!("{main}-{sub}"),
        ttl_left_secs: v.get("ttl_left_secs")?.as_u64()?,
    })
}

// ------------------------------------------------------------ config (spira-config library)

pub struct RealConfig;

impl ConfigStore for RealConfig {
    fn repo_row(&self, toml: &Path, name: &str) -> Result<(String, String), String> {
        let doc = spira_config::load(toml)?;
        Ok((
            spira_config::get_path(&doc, &format!("repo.{name}.mode")).unwrap_or_default(),
            spira_config::get_path(&doc, &format!("repo.{name}.base")).unwrap_or_default(),
        ))
    }
    fn set_repo_row(&self, toml: &Path, name: &str, mode: &str, base: &str) -> Result<(), String> {
        let (mk, bk) = (format!("repo.{name}.mode"), format!("repo.{name}.base"));
        spira_config::set_paths_in_file(
            toml,
            &[(&mk, mode), (&bk, base)],
            spira_config::writers::Writer::Operator,
        )
    }
    fn check_policy(
        &self,
        toml: &Path,
        name: &str,
    ) -> Result<Option<spira_config::check_policy::CheckPolicy>, String> {
        spira_config::check_policy::read_in(toml, name)
    }
    fn set_legacy_map_row(
        &self,
        map: &Path,
        name: &str,
        land: &str,
        base: &str,
    ) -> Result<(), String> {
        spira_config::legacy_map::set_row_in_file(map, name, land, base)
    }
    fn gate_owned(&self, name: &str) -> Result<Vec<String>, String> {
        spira_config::gate_owned::read(name)
    }
}

// ------------------------------------------------------------------ clock, env and stdio

pub struct SysClock;

impl Clock for SysClock {
    fn now(&self) -> u64 {
        spira_config::vtime::now_epoch()
    }
    fn now_ms(&self) -> u64 {
        match spira_config::vtime::override_epoch() {
            Some(t) => t * 1000,
            None => std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64),
        }
    }
    fn stamp(&self) -> String {
        utc_stamp(self.now())
    }
    fn sleep(&self, secs: u64) {
        std::thread::sleep(std::time::Duration::from_secs(secs));
    }
}

/// `%Y%m%dT%H%M%SZ` for an epoch, without a date crate (civil-from-days).
pub fn utc_stamp(t: u64) -> String {
    let days = (t / 86_400) as i64;
    let secs = t % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

pub struct SysEnv;

/// What a unit's manager sets for its own bookkeeping; not part of the environment its program was given.
const MANAGER_KEYS: &[&str] = &[
    "NOTIFY_SOCKET",
    "INVOCATION_ID",
    "JOURNAL_STREAM",
    "MANAGERPID",
    "MAINPID",
    "FDSTORE",
];
const MANAGER_PREFIXES: &[&str] = &["SYSTEMD_", "LISTEN_", "WATCHDOG_", "MEMORY_PRESSURE_"];

/// The NUL-separated `environ` of a unit's process, less the manager's own bookkeeping variables.
pub fn unit_environment(environ: &[u8]) -> Vec<(String, String)> {
    environ
        .split(|b| *b == 0)
        .filter_map(|kv| std::str::from_utf8(kv).ok()?.split_once('='))
        .filter(|(k, _)| {
            !MANAGER_KEYS.contains(k) && !MANAGER_PREFIXES.iter().any(|p| k.starts_with(p))
        })
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

impl Env for SysEnv {
    fn release_manifest(&self) -> Result<ReleaseManifest, String> {
        let root = spira_config::release_env::release_root_for_process()?;
        let field = |f: &str| {
            spira_config::resolve::read_manifest_field(&root, f)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| format!("{}/MANIFEST has no `{f}`", root.display()))
        };
        Ok(ReleaseManifest {
            commit: field("commit")?,
            repo: field("repo")?,
        })
    }
    fn var(&self, k: &str) -> Option<String> {
        std::env::var(k).ok()
    }
    fn scheduler_env(&self) -> Result<Vec<(String, String)>, String> {
        let home = spira_config::resolve::locate_home_for_process()?;
        let ambient: std::collections::BTreeMap<String, String> = std::env::vars().collect();
        let instance = spira_config::resolve::resolve_instance(&ambient, &home)?;
        let unit = format!("spira-runtime-{instance}.service");
        let units =
            runtime::units::SystemdUnits::connect(std::sync::Arc::new(runtime::ports::WallClock))
                .map_err(|e| format!("cannot reach systemd to read {unit}: {}", e.0))?;
        let facts = runtime::units::Units::facts(&units, &runtime::units::UnitHandle::named(&unit))
            .map_err(|e| format!("cannot read {unit}: {}", e.0))?;
        let pid = facts
            .main_pid
            .ok_or_else(|| format!("{unit} has no running process"))?;
        let environ = fs::read(format!("{}/{pid}/environ", system_paths::PROC))
            .map_err(|e| format!("cannot read the environment of {unit} (pid {pid}): {e}"))?;
        Ok(unit_environment(&environ))
    }
    fn adopt_env(&self, env: &[(String, String)]) {
        for (k, _) in std::env::vars_os().filter_map(|(k, v)| k.into_string().ok().map(|k| (k, v)))
        {
            std::env::remove_var(k);
        }
        for (k, v) in env {
            std::env::set_var(k, v);
        }
    }
    fn pid(&self) -> u32 {
        std::process::id()
    }
    fn read_stdin(&self) -> Result<String, String> {
        let mut s = String::new();
        std::io::stdin()
            .read_to_string(&mut s)
            .map_err(|e| e.to_string())?;
        Ok(s)
    }
    fn read_file(&self, p: &Path) -> Result<String, String> {
        fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))
    }
    fn config(&self, k: &str) -> Result<String, String> {
        crate::conf::value(k)
    }
}

/// stdout/stderr, flushed per write so interleaving with child processes stays in order.
pub struct StdEmit {
    _lock: RefCell<()>,
}

impl StdEmit {
    pub fn new() -> StdEmit {
        StdEmit {
            _lock: RefCell::new(()),
        }
    }
}

impl Default for StdEmit {
    fn default() -> Self {
        Self::new()
    }
}

impl Emit for StdEmit {
    fn out(&self, s: &str) {
        let mut o = std::io::stdout();
        let _ = o.write_all(s.as_bytes());
        let _ = o.flush();
    }
    fn err(&self, s: &str) {
        let mut e = std::io::stderr();
        let _ = e.write_all(s.as_bytes());
        let _ = e.flush();
    }
}

#[cfg(test)]
mod tests {
    #[test_id(tv7idjr)]
    #[test]
    fn the_image_check_answer_is_present_absent_with_a_tag_or_unreadable() {
        assert_eq!(parse_image_check("present\n"), ImageCheck::Present);
        assert_eq!(
            parse_image_check("absent f2656\n"),
            ImageCheck::Absent("f2656".into())
        );
        assert!(matches!(
            parse_image_check("absent \n"),
            ImageCheck::Unreadable(_)
        ));
        assert!(matches!(parse_image_check(""), ImageCheck::Unreadable(_)));
        assert_eq!(
            parse_image_check("absent f2656 executor=adapter-x\n"),
            ImageCheck::ExecutorAbsent {
                tag: "f2656".into(),
                executor: "adapter-x".into()
            }
        );
    }

    fn crate_tree(root: &Path, a_bytes: &str) {
        for c in ["a", "b"] {
            fs::create_dir_all(root.join(c).join("src")).unwrap();
            fs::write(
                root.join(c).join("Cargo.toml"),
                format!("[package]\nname = \"crate-{c}\"\n"),
            )
            .unwrap();
            fs::write(
                root.join(c).join("src/lib.rs"),
                if c == "a" { a_bytes } else { "pub fn f() {}\n" },
            )
            .unwrap();
        }
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"a\", \"b\"]\n",
        )
        .unwrap();
        fs::write(root.join("Cargo.lock"), "# lock\n").unwrap();
    }

    type World = (
        testkit::TempDir,
        Vec<(&'static str, Option<String>)>,
        PathBuf,
        PathBuf,
        PathBuf,
    );

    fn release_world(name: &str, cargo_body: &str) -> World {
        let d = testkit::TempDir::new(name);
        let base = d.path().join("pool");
        let toml = spira_config::process::fixture_toml(
            d.path(),
            &[("SPIRA_DWARF_BUILD_BASE", base.to_str().unwrap())],
        );
        let bindir = d.path().join("bin");
        let log = d.path().join("cargo.log");
        fs::create_dir_all(&bindir).unwrap();
        testkit::write_exe(
            bindir.join("cargo"),
            &format!("#!/bin/sh\necho \"$*\" >> {}\n{cargo_body}", log.display()),
        );
        let home = spira_config::resolve::locate_home_for_process().unwrap();
        let path = format!(
            "{}:{}",
            bindir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let env = vec![
            ("SPIRA_TOML", Some(toml.display().to_string())),
            ("SPIRA_HOME", Some(home.display().to_string())),
            ("PATH", Some(path)),
        ];
        (d, env, base, log, home)
    }

    fn with_env(env: &[(&'static str, Option<String>)]) -> testkit::EnvGuard {
        let edits: Vec<(&str, Option<&str>)> =
            env.iter().map(|(k, v)| (*k, v.as_deref())).collect();
        testkit::env(&edits)
    }

    #[test_id(tre1mgi)]
    #[test]
    fn a_pass_is_identified_by_the_site_fixture_security_list_the_config_declares() {
        let d = testkit::TempDir::new("queue-exec-security");
        let bindir = d.path().join("bin");
        fs::create_dir_all(&bindir).unwrap();
        testkit::write_exe(bindir.join("round-vm"), "#!/bin/sh\necho driver\n");
        testkit::write_exe(bindir.join("adapter"), "#!/bin/sh\n");
        let toml = spira_config::process::fixture_toml(d.path(), &[]);
        let text = fs::read_to_string(&toml).unwrap();
        let builtin = "testenv_fixture_security = [\"builtin\"]";
        assert!(text.contains(builtin), "{text}");
        let text = text.replace(
            builtin,
            "testenv_fixture_security = [\"--security-opt\", \"seccomp=/etc/a b.json\"]",
        );
        fs::write(
            &toml,
            format!(
                "{text}\n[repo.sec]\npath = {:?}\nmode = \"push\"\nround_executor = {:?}\n",
                d.path(),
                bindir.join("adapter")
            ),
        )
        .unwrap();
        let home = spira_config::resolve::locate_home_for_process().unwrap();
        let path = format!(
            "{}:{}",
            bindir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let _env = with_env(&[
            ("SPIRA_TOML", Some(toml.display().to_string())),
            ("SPIRA_HOME", Some(home.display().to_string())),
            ("SPIRA_RELEASE", None),
            ("PATH", Some(path)),
        ]);
        let context = RealScripts { home }
            .executor_context("sec")
            .unwrap()
            .expect("the repository names an executor");
        assert_eq!(
            context.fixture_security,
            "[\"--security-opt\",\"seccomp=/etc/a b.json\"]"
        );
    }

    #[test_id(taqhppd)]
    #[test]
    fn a_units_environment_keeps_what_its_program_was_given_and_drops_the_managers_own_variables() {
        let environ = b"AWS_ACCESS_KEY_ID=k\0NOTIFY_SOCKET=/run/n\0SPIRA_RUN=r\0INVOCATION_ID=i\0WATCHDOG_USEC=30\0LISTEN_FDS=0\0PATH=a=b\0";
        let got = super::unit_environment(environ);
        let pairs: Vec<(&str, &str)> = got.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(
            pairs,
            [
                ("AWS_ACCESS_KEY_ID", "k"),
                ("SPIRA_RUN", "r"),
                ("PATH", "a=b")
            ]
        );
    }

    #[test_id(tn1zgyy)]
    #[test]
    fn adopting_an_environment_leaves_exactly_that_environment() {
        let _guard = testkit::env(&[("SPIRA_ADOPT_CALLER_ONLY", Some("caller"))]);
        SysEnv.adopt_env(&[("SPIRA_ADOPT_GIVEN".to_string(), "given".to_string())]);
        let now: Vec<(String, String)> = std::env::vars().collect();
        assert_eq!(
            now,
            [("SPIRA_ADOPT_GIVEN".to_string(), "given".to_string())]
        );
    }

    // Exception to law-a-unit-test-calls-no-binary: the real spawn path is what it measures.
    #[test_id(t8iwb8z)]
    #[test]
    fn each_rebase_stale_run_on_the_parallel_workers_is_charged_to_the_caller() {
        let d = testkit::TempDir::new("rebase-tally");
        fs::create_dir_all(d.path().join("bin")).unwrap();
        testkit::write_exe(d.path().join("bin/rebase-stale"), "#!/bin/sh\n");
        let root = d.path().display().to_string();
        let _env = testkit::env(&[(spira_config::RELEASE_ENV, Some(root.as_str()))]);
        let ids = ["sp-a".to_string(), "sp-b".to_string()];
        let (ran, got) = spira_config::bounded::counting(|| {
            RealScripts {
                home: d.path().to_path_buf(),
            }
            .rebase_stale(&ids, "spira")
        });
        assert!(
            ran.iter().all(|(_, o)| o.rc == 0),
            "positive control: the stand-in ran"
        );
        assert_eq!(got.get("rebase-stale"), Some(&2), "{got:?}");
    }

    #[test_id(t03vgla)]
    #[test]
    fn the_release_build_cleans_what_differs_from_the_directorys_record_before_building_and_still_reports_a_failed_build(
    ) {
        let (d, env, base, log, home) = release_world("kcuvbg-clean", "d=\"$(dirname \"$0\")\"; [ ! -e \"$d/fail\" ] || case \"$1\" in build) echo boom; exit 3;; esac; [ ! -e \"$d/failclean\" ] || case \"$1\" in clean) echo no; exit 4;; esac\n");
        let _env = with_env(&env);
        let (old, tip) = (d.path().join("old"), d.path().join("tip"));
        crate_tree(&old, "pub fn f() {}\n");
        crate_tree(&tip, "pub fn f() { let _ = 1; }\n");
        let first = spira_config::build_dir::lease_for(
            std::slice::from_ref(&base),
            "hand-0",
            "spira",
            1,
            spira_config::build_dir::HolderKind::Hand,
        )
        .unwrap();
        let slot = first.dir().to_path_buf();
        first.release();
        let path = std::env::var("PATH").unwrap();
        spira_config::build_dir::clean(
            &home.join("target-clean.sh"),
            &old,
            &slot,
            &path,
            true,
            "hand-0",
            None,
        )
        .unwrap();
        let wt = d.path().join("wt");
        fs::create_dir_all(&wt).unwrap();
        crate_tree(&wt, "pub fn f() { let _ = 1; }\n");
        let held = RealScripts { home: home.clone() }
            .build_release(&wt, "hand-1", "spira")
            .expect("builds");
        let lines: Vec<String> = fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(String::from)
            .collect();
        assert!(
            !lines.iter().any(|l| l.starts_with("clean -p")),
            "a changed crate loses its fingerprints, not its outputs: no cargo clean: {lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("build -q --profile release")),
            "built: {lines:?}"
        );
        assert!(
            wt.join("target/release").is_symlink(),
            "the release symlink is made"
        );
        drop(held);
        fs::write(d.path().join("bin/fail"), "").unwrap();
        let err = RealScripts { home: home.clone() }
            .build_release(&wt, "hand-2", "spira")
            .expect_err("a failing build fails");
        assert!(
            err.contains("cargo build --profile release failed (rc=3)"),
            "{err}"
        );
        fs::remove_file(d.path().join("bin/fail")).unwrap();
        fs::write(d.path().join("bin/failclean"), "").unwrap();
        fs::write(wt.join("a/src/lib.rs"), "pub fn f() { let _ = 2; }\n").unwrap();
        // A cargo config change is what still runs cargo clean, so it is what can fail.
        fs::create_dir_all(wt.join(".cargo")).unwrap();
        fs::write(wt.join(".cargo/config.toml"), "# changed\n").unwrap();
        let builds = fs::read_to_string(&log)
            .unwrap()
            .matches("build -q")
            .count();
        let err = RealScripts { home }
            .build_release(&wt, "hand-3", "spira")
            .expect_err("a failing clean fails");
        assert!(
            err.contains("selective clean")
                && err.contains("state:clean-failed cause:workspace-clean error:no"),
            "{err}"
        );
        assert!(
            !slot.join(".unit-tests-built-manifest").exists(),
            "the workspace units are dropped"
        );
        assert_eq!(
            fs::read_to_string(&log)
                .unwrap()
                .matches("build -q")
                .count(),
            builds,
            "nothing is built after a failed clean"
        );
    }

    // Exception to law-a-unit-test-calls-no-binary: git's checkout and tree ids are the subject.
    fn git_in(dir: &Path, args: &[&str]) {
        let o = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
    }

    #[test_id(tjvpdf8)]
    #[test]
    fn a_release_build_ages_every_file_the_tip_leaves_unchanged_from_the_tree_the_folder_last_built(
    ) {
        use spira_config::build_dir as bd;
        let (d, env, base, _log, home) = release_world("qv415b-aged", "exit 0\n");
        let _env = with_env(&env);
        let repo = d.path().join("repo");
        fs::create_dir(&repo).unwrap();
        git_in(&repo, &["init", "-q", "-b", "main"]);
        crate_tree(&repo, "pub fn f() {}\n");
        git_in(&repo, &["add", "."]);
        git_in(&repo, &["commit", "-q", "-m", "a"]);
        let mut first = bd::lease_for(
            std::slice::from_ref(&base),
            "hand-0",
            "spira",
            1,
            bd::HolderKind::Hand,
        )
        .unwrap();
        first.note_root(&repo);
        first.release();
        fs::write(repo.join("a/src/lib.rs"), "pub fn f() { let _ = 1; }\n").unwrap();
        git_in(&repo, &["commit", "-q", "-am", "b"]);
        let wt = d.path().join("wt");
        git_in(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                wt.to_str().unwrap(),
                "HEAD",
            ],
        );
        let built_at = bd::read_record(&base.join("spira/1")).unwrap().last_used;
        let _held = RealScripts { home }
            .build_release(&wt, "hand-1", "spira")
            .expect("builds");
        let mtime = |rel: &str| fs::metadata(wt.join(rel)).unwrap().modified().unwrap();
        for rel in [
            "a/Cargo.toml",
            "b/Cargo.toml",
            "b/src/lib.rs",
            "Cargo.toml",
            "Cargo.lock",
        ] {
            assert!(
                mtime(rel) <= built_at,
                "{rel} is unchanged from the built tree, so no newer than its build"
            );
        }
        assert!(
            mtime("a/src/lib.rs") > built_at,
            "the changed file is newer than the build"
        );
    }

    #[test_id(t2j4eid)]
    #[test]
    fn a_release_build_leases_the_idle_folder_holding_a_release_before_a_more_recent_one_without() {
        use spira_config::build_dir as bd;
        let (d, env, base, _log, home) = release_world("qv415b-profile", "exit 0\n");
        let _env = with_env(&env);
        let bases = std::slice::from_ref(&base);
        let [one, two] =
            ["a", "b"].map(|w| bd::lease_for(bases, w, "spira", 2, bd::HolderKind::Hand).unwrap());
        let (one_dir, two_dir) = (one.dir().to_path_buf(), two.dir().to_path_buf());
        one.release();
        fs::create_dir_all(one_dir.join("release")).unwrap();
        fs::write(one_dir.join("release/artifact"), "x").unwrap();
        two.release();
        let wt = d.path().join("wt");
        fs::create_dir_all(&wt).unwrap();
        crate_tree(&wt, "pub fn f() {}\n");
        let _held = RealScripts { home }
            .build_release(&wt, "hand-1", "spira")
            .expect("builds");
        let linked = fs::read_link(wt.join("target/release")).unwrap();
        assert_eq!(linked, one_dir.join("release"), "not {}", two_dir.display());
    }

    #[test_id(txojjt7)]
    #[test]
    fn dropping_a_held_release_build_deletes_the_repositorys_surplus_folder_and_reaps_it() {
        let d = testkit::TempDir::new("queue-held-surplus");
        let bases = vec![d.path().join("base")];
        let [held, other] = ["a", "b"].map(|w| {
            spira_config::build_dir::lease_for(
                &bases,
                w,
                "spira",
                2,
                spira_config::build_dir::HolderKind::Hand,
            )
            .unwrap()
        });
        other.release();
        // A day whose newest lease is in the far future and held one folder.
        fs::write(
            bases[0].join("spira/peaks.json"),
            r#"{"version":1,"peaks":[{"at":"2999-01-01T00:00:00.000000000Z","live":1}]}"#,
        )
        .unwrap();
        drop(super::HeldBuild(
            Some((held, "a".to_string())),
            bases.clone(),
        ));
        assert_eq!(
            ["spira/1", "spira/2"]
                .iter()
                .filter(|n| bases[0].join(n).exists())
                .count(),
            1
        );
        let waiting = || fs::read_dir(bases[0].join(".reap")).map_or(0, Iterator::count);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20); // clock-safe: a cap on waiting for the reaper
        while waiting() > 0 && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(waiting(), 0);
    }

    #[test_id(t7r78p6)]
    // Spawns the real clean script and a stub cargo: build_release is their order, and has no seam.
    #[test]
    fn a_successful_release_build_records_its_seconds_and_a_failed_one_records_none() {
        let (d, env, base, _log, home) = release_world(
            "rbuild-timed",
            "d=\"$(dirname \"$0\")\"; [ ! -e \"$d/fail\" ] || [ \"$1\" != build ] || exit 3\n",
        );
        let _env = with_env(&env);
        let wt = d.path().join("wt");
        fs::create_dir_all(&wt).unwrap();
        crate_tree(&wt, "pub fn f() {}\n");
        // All read fresh, the lease's release included, so this test pins no config for the others.
        spira_config::process::with_fresh(|| {
            let held = RealScripts { home: home.clone() }
                .build_release(&wt, "hand-1", "spira")
                .expect("builds");
            let slot = base.join("spira/1");
            assert!(
                slot.join("release/.lease-first-build-secs").is_file(),
                "the build's seconds are recorded"
            );
            let of_held = held
                .downcast_ref::<HeldBuild>()
                .and_then(|h| h.0.as_ref())
                .map(|(l, _)| l.report("hand-1").first_build_secs);
            assert!(matches!(of_held, Some(Some(_))), "{of_held:?}");
            drop(held);
            fs::write(d.path().join("bin/fail"), "").unwrap();
            fs::remove_file(wt.join("target/release")).unwrap();
            RealScripts { home: home.clone() }
                .build_release(&wt, "hand-2", "spira")
                .expect_err("a failing build fails");
            // The failed lease is gone; these two files are all its report could have read.
            for profile in ["debug", "release"] {
                assert!(
                    !slot.join(profile).join(".lease-first-build-secs").exists(),
                    "a failed build records nothing in {profile}/"
                );
            }
        })
        .unwrap();
    }

    #[test_id(ten83xd)]
    #[test]
    fn the_release_build_is_refused_at_the_configured_ceiling_before_anything_is_built() {
        let (d, mut env, base, log, home) = release_world("kcuvbg-ceiling", "exit 0\n");
        let own = d.path().join("ceiling");
        fs::create_dir_all(&own).unwrap();
        let toml = spira_config::process::fixture_toml(
            &own,
            &[
                ("SPIRA_DWARF_BUILD_BASE", base.to_str().unwrap()),
                ("SPIRA_DWARF_BUILD_FOLDERS_PER_REPO", "1"),
            ],
        );
        env[0] = ("SPIRA_TOML", Some(toml.display().to_string()));
        let _env = with_env(&env);
        let _held = spira_config::build_dir::lease_for(
            std::slice::from_ref(&base),
            "hand-0",
            "spira",
            1,
            spira_config::build_dir::HolderKind::Hand,
        )
        .unwrap();
        // Read fresh: the process pins its first config, which is another test's.
        let err = spira_config::process::with_fresh(|| {
            RealScripts { home }
                .build_release(d.path(), "hand-1", "spira")
                .map(drop)
        })
        .unwrap()
        .expect_err("at the ceiling");
        assert!(
            err.contains("repo:spira already has 1 build folders leased")
                && err.contains("SPIRA_DWARF_BUILD_FOLDERS_PER_REPO"),
            "{err}"
        );
        assert!(!log.exists(), "cargo never ran");
    }

    // Exception to law-a-unit-test-calls-no-binary: git's own lock behaviour is the subject.
    fn lock_world(
        name: &str,
        age: std::time::Duration,
        lock_rel: &str,
    ) -> (
        testkit::TempDir,
        PathBuf,
        PathBuf,
        PathBuf,
        testkit::EnvGuard,
    ) {
        let d = testkit::TempDir::new(name);
        let run = d.path().join("run");
        fs::create_dir_all(&run).unwrap();
        let (repo, forge) = (d.path().join("repo"), d.path().join("forge.git"));
        fs::create_dir(&repo).unwrap();
        let sh = |dir: &Path, args: &[&str]| {
            let o = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .output()
                .unwrap();
            assert!(
                o.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&o.stderr)
            );
        };
        sh(&repo, &["init", "-q", "-b", "main"]);
        sh(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
        sh(&repo, &["init", "-q", "--bare", forge.to_str().unwrap()]);
        sh(&repo, &["remote", "add", "origin", forge.to_str().unwrap()]);
        sh(&repo, &["push", "-q", "origin", "main"]);
        sh(&repo, &["update-ref", "-d", "refs/remotes/origin/main"]);
        let lock = repo.join(".git").join(lock_rel);
        fs::create_dir_all(lock.parent().unwrap()).unwrap();
        File::create(&lock)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - age)
            .unwrap();
        let toml = spira_config::process::fixture_toml(
            d.path(),
            &[
                ("SPIRA_RUN", run.to_str().unwrap()),
                ("SPIRA_GIT_LOCK_STALE_SECS", "300"),
            ],
        );
        let home = spira_config::resolve::locate_home_for_process().unwrap();
        let env = testkit::env(&[
            ("SPIRA_TOML", Some(toml.to_str().unwrap())),
            ("SPIRA_HOME", Some(home.to_str().unwrap())),
        ]);
        (d, repo, run, lock, env)
    }

    fn cleared_lines(run: &Path) -> usize {
        fs::read_to_string(run.join("landing.log"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with("GIT_LOCK_CLEARED "))
            .count()
    }

    #[test_id(tim67no)]
    #[test]
    fn a_dead_writers_ref_lock_is_cleared_logged_and_the_fetch_retried() {
        let (_d, repo, run, lock, _env) = lock_world(
            "fetch-dead-lock",
            std::time::Duration::from_secs(900),
            "refs/remotes/origin/main.lock",
        );
        assert!(
            spira_config::process::with_fresh(|| RealGit.fetch(&repo, "origin", "main"))
                .unwrap()
                .is_ok()
        );
        assert!(!lock.exists());
        assert_eq!(cleared_lines(&run), 1);
    }

    #[test_id(tduekeq)]
    #[test]
    fn a_young_ref_lock_fails_the_fetch_and_stays() {
        let (_d, repo, run, lock, _env) = lock_world(
            "fetch-young-lock",
            std::time::Duration::ZERO,
            "refs/remotes/origin/main.lock",
        );
        assert!(
            spira_config::process::with_fresh(|| RealGit.fetch(&repo, "origin", "main"))
                .unwrap()
                .is_err()
        );
        assert!(lock.exists());
        assert_eq!(cleared_lines(&run), 0);
    }

    #[test_id(t24gudk)]
    #[test]
    fn a_dead_writers_lock_on_the_updated_ref_is_cleared_and_update_ref_retried() {
        let (_d, repo, run, lock, _env) = lock_world(
            "update-ref-dead-lock",
            std::time::Duration::from_secs(900),
            "refs/heads/x.lock",
        );
        assert!(spira_config::process::with_fresh(|| RealGit.update_ref(
            &repo,
            "refs/heads/x",
            "main",
            None
        ))
        .unwrap());
        assert!(!lock.exists());
        assert!(RealGit.ref_exists(&repo, "refs/heads/x"));
        assert_eq!(cleared_lines(&run), 1);
    }

    #[test_id(tgmbfsh)]
    #[test]
    fn a_young_lock_on_the_updated_ref_fails_update_ref_and_stays() {
        let (_d, repo, run, lock, _env) = lock_world(
            "update-ref-young-lock",
            std::time::Duration::ZERO,
            "refs/heads/x.lock",
        );
        assert!(!spira_config::process::with_fresh(|| RealGit.update_ref(
            &repo,
            "refs/heads/x",
            "main",
            None
        ))
        .unwrap());
        assert!(lock.exists());
        assert_eq!(cleared_lines(&run), 0);
    }

    #[test_id(tq0vdkg)]
    #[test]
    fn gate_command_hands_gate_sh_the_lock_wait() {
        let c = super::gate_command("spira/sp-a", "r", "sp-a", "5400");
        let env = |k: &str| {
            c.get_envs()
                .find(|(n, _)| *n == k)
                .and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
        };
        assert_eq!(env("SPIRA_GATE_LOCK_WAIT").as_deref(), Some("5400"));
        assert_eq!(env("SPIRA_GATE_BEAD").as_deref(), Some("sp-a"));
    }

    #[test_id(tmdbq51)]
    #[test]
    fn update_ref_is_the_sanctioned_writer() {
        let c = super::update_ref_cmd(
            std::path::Path::new("r"),
            "refs/heads/x",
            "new",
            Some("old"),
        );
        let env = c.get_envs().find(|(k, _)| *k == "SPIRA_REF_SANCTIONED");
        assert_eq!(env.and_then(|(_, v)| v), Some(std::ffi::OsStr::new("1")));
    }

    use spira_store::lc_call::{Reply, Transport};

    struct Seen(std::sync::Mutex<Vec<Vec<String>>>);

    impl Transport for Seen {
        fn exchange(
            &self,
            argv: &[String],
            _: Option<&str>,
            _: std::time::Duration,
        ) -> Result<Reply, String> {
            self.0.lock().unwrap().push(argv.to_vec());
            let out = if argv.first().is_some_and(|a| a == "event-seq") {
                r#"{"seq":7,"keys":[]}"#
            } else {
                "[]"
            };
            Ok(Reply {
                code: 0,
                out: out.into(),
                err: String::new(),
                read_ended: false,
            })
        }
    }

    fn sent_by(read: impl FnOnce(&RealLc)) -> Vec<Vec<String>> {
        let seen = std::sync::Arc::new(Seen(Default::default()));
        let lc = RealLc {
            bin: None,
            client: Some(LcClient::over(seen.clone(), true)),
        };
        read(&lc);
        let sent = seen.0.lock().unwrap().clone();
        sent
    }

    struct Says(i32, &'static str);

    impl Transport for Says {
        fn exchange(
            &self,
            _: &[String],
            _: Option<&str>,
            _: std::time::Duration,
        ) -> Result<Reply, String> {
            Ok(Reply {
                code: self.0,
                out: self.1.into(),
                err: String::new(),
                read_ended: false,
            })
        }
    }

    #[test_id(ta9bell)]
    #[test]
    fn only_spira_lcs_own_no_such_batch_answer_reads_as_no_record() {
        let read = |code, out| {
            let lc = RealLc {
                bin: None,
                client: Some(LcClient::over(std::sync::Arc::new(Says(code, out)), true)),
            };
            lc.batch_state_checked("r-1")
        };
        assert_eq!(read(1, "{}"), Ok(None));
        assert_eq!(
            read(0, r#"{"state":"LANDED"}"#),
            Ok(Some("LANDED".to_string()))
        );
        for (code, out) in [(1, "refused"), (2, "{}"), (0, "{}"), (0, "")] {
            assert!(read(code, out).is_err(), "exit {code} {out:?}");
        }
    }

    #[test_id(t0zrdje)]
    #[test]
    fn the_queue_reads_the_live_set_or_named_ids_never_every_row() {
        let sent = sent_by(|lc| {
            lc.bead_rows(None).unwrap();
            lc.bead_rows_of(&["sp-a".to_string(), "sp-b".to_string()])
                .unwrap();
        });
        assert_eq!(
            sent,
            [vec!["list", "--live"], vec!["list", "--ids", "sp-a,sp-b"]]
        );
    }

    #[test_id(ttvn2i1)]
    #[test]
    fn a_cut_and_a_stage_record_each_members_range_with_git_before_they_send() {
        let git = |dir: &std::path::Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let dir = testkit::TempDir::new("queue-record-ranges");
        let repo = dir.path().join("alpha");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "prereq"]);
        let prereq = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "dependent"]);
        let dependent = git(&repo, &["rev-parse", "HEAD"]);
        let env = spira_config::process::fixture_world_env(
            dir.path(),
            &dir.path().join("run"),
            &["spira", "alpha"],
        );
        let edits: Vec<(&str, Option<&str>)> =
            env.iter().map(|(k, v)| (*k, v.as_deref())).collect();
        let _env = testkit::env(&edits);
        let members = format!("sp-pre:{prereq},sp-dep:{dependent}");
        let sent = sent_by(|lc| {
            let _ = lc.cut("b-1", "alpha", "H", &base, &members, "queue", None);
            let _ = lc.stage("b-2", "alpha", "H", &base, &members, "b-1", "queue");
        });
        let verb_at = |verb: &str| sent.iter().position(|a| a[0] == verb).unwrap();
        let recorded: Vec<serde_json::Value> = sent
            .iter()
            .filter(|a| {
                a.starts_with(&[
                    "git-fact".to_string(),
                    "put".to_string(),
                    "range".to_string(),
                ])
            })
            .map(|a| serde_json::from_str(&a[4]).unwrap())
            .collect();
        assert_eq!(
            recorded.len(),
            4,
            "two members, for each of the cut and the stage: {sent:?}"
        );
        let of_dep = recorded
            .iter()
            .find(|r| r["tip"] == dependent.as_str())
            .unwrap();
        assert_eq!(
            (of_dep["repo"].as_str(), of_dep["base"].as_str()),
            (Some("alpha"), Some(base.as_str()))
        );
        assert_eq!(of_dep["commits"], serde_json::json!([dependent, prereq]));
        let of_pre = recorded
            .iter()
            .find(|r| r["tip"] == prereq.as_str())
            .unwrap();
        assert_eq!(of_pre["commits"], serde_json::json!([prereq]));
        assert!(
            sent[..verb_at("cut")]
                .iter()
                .filter(|a| a[0] == "git-fact")
                .count()
                == 2,
            "the ranges go before the cut: {sent:?}"
        );
        assert!(
            sent[..verb_at("stage")]
                .iter()
                .filter(|a| a[0] == "git-fact")
                .count()
                == 4,
            "and before the stage: {sent:?}"
        );
    }

    #[test_id(tpygliw)]
    #[test]
    fn the_checked_reads_tell_a_git_that_cannot_say_from_a_no() {
        let dir = testkit::TempDir::new("queue-checked-reads");
        let repo = dir.path();
        testkit::git(repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("held"), "x\n").unwrap();
        testkit::git(repo, &["add", "held"]);
        testkit::git(repo, &["commit", "-q", "-m", "base"]);
        let base = testkit::git(repo, &["rev-parse", "HEAD"]);
        testkit::git(repo, &["commit", "-q", "--allow-empty", "-m", "next"]);
        let next = testkit::git(repo, &["rev-parse", "HEAD"]);
        let git = RealGit;
        let missing = "0".repeat(40);
        assert_eq!(git.read_at(repo, &base, "absent"), Ok(None));
        assert_eq!(git.read_at(repo, &base, "held"), Ok(Some("x\n".into())));
        assert!(git.read_at(repo, &missing, "held").is_err());
        assert_eq!(git.ancestry(repo, &base, &next), Ok(true));
        assert_eq!(git.ancestry(repo, &next, &base), Ok(false));
        assert!(git.ancestry(repo, &missing, &base).is_err());
        assert_eq!(git.fork_point(repo, &base, &next), Ok(base.clone()));
        assert!(git.fork_point(repo, &missing, &base).is_err());
    }

    #[test_id(thmcx0z)]
    #[test]
    fn a_grep_under_github_tells_a_match_from_no_match_from_a_git_that_cannot_say() {
        let dir = testkit::TempDir::new("queue-grep-files");
        let repo = dir.path();
        testkit::git(repo, &["init", "-q", "-b", "main"]);
        std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
        std::fs::write(
            repo.join(".github/workflows/ci.yml"),
            "v: ${{ vars.WANTED }}\n",
        )
        .unwrap();
        std::fs::write(repo.join("README"), "vars.ELSEWHERE\n").unwrap();
        testkit::git(repo, &["add", "."]);
        testkit::git(repo, &["commit", "-q", "-m", "base"]);
        let base = testkit::git(repo, &["rev-parse", "HEAD"]);
        let git = RealGit;
        assert_eq!(
            git.grep_files(repo, &base, "vars.WANTED", ".github/**"),
            Ok(vec![".github/workflows/ci.yml".to_string()])
        );
        assert_eq!(
            git.grep_files(repo, &base, "vars.ELSEWHERE", ".github/**"),
            Ok(vec![])
        );
        assert!(git
            .grep_files(repo, &"0".repeat(40), "vars.WANTED", ".github/**")
            .is_err());
    }

    #[test_id(tu0q60g)]
    #[test]
    fn probe_asks_for_the_head_revision_not_a_listing() {
        let mut result = Ok(());
        let sent = sent_by(|lc| result = lc.probe());
        assert_eq!(sent, [vec!["event-seq", "--head"]]);
        assert_eq!(result, Ok(()));
    }

    #[test_id(tkevcvp)]
    #[test]
    fn an_unregistered_key_reads_as_none_and_any_other_refusal_propagates() {
        let unregistered = "K is not a registered config key (spira/conf.d) — refusing".to_string();
        assert_eq!(unregistered_is_none::<u64>(Err(unregistered)), Ok(None));
        assert_eq!(unregistered_is_none::<u64>(Ok(7)), Ok(Some(7)));
        assert!(
            unregistered_is_none::<u64>(Err("K = \"x\" does not parse as a u64".into())).is_err()
        );
    }

    #[test_id(thvqyx9)]
    #[test]
    fn every_config_key_is_registered_in_conf_d() {
        let conf_d = spira_config::resolve::locate_home_for_process()
            .unwrap()
            .join("conf.d");
        let missing = |keys: &[&str]| {
            keys.iter()
                .filter(|k| !conf_d.join(k).is_file())
                .map(|k| k.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            missing(&["SPIRA_PLANTED_UNREGISTERED"]).len(),
            1,
            "positive control: an unregistered key is reported"
        );
        assert!(
            missing(super::CONFIG_KEYS).is_empty(),
            "CONFIG_KEYS names keys spira/conf.d does not register: {:?}",
            missing(super::CONFIG_KEYS)
        );
    }

    #[test_id(tno1423)]
    #[test]
    fn check_config_names_every_key_context_reads() {
        let src = include_str!("real.rs");
        let body = &src[src.find("fn context(").unwrap()..src.find("let s = Settings {").unwrap()];
        let mut read = Vec::new();
        for part in body.split("process::cfg").skip(1) {
            let after = &part[part.find("(\"").unwrap() + 2..];
            read.push(&after[..after.find('"').unwrap()]);
        }
        assert!(
            read.len() >= 8,
            "the scan must find the reads it is checking: {read:?}"
        );
        for k in &read {
            assert!(
                CONFIG_KEYS.contains(k),
                "{k} is read by context but not checked by check-config"
            );
        }
    }

    #[test_id(t1wn3w3)]
    #[test]
    fn a_resubmit_suite_check_passes_testenv_a_repeat_reason_flag() {
        let args = |first| -> Vec<String> {
            suite_run_command("testenv", "test-x.sh", "t", "r", first, &[], Path::new("d"))
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        };
        let first = args(true);
        let at = first.iter().position(|a| a == "--repeat-reason").unwrap();
        assert!(first[at + 1].chars().count() >= 10);
        assert!(!args(false).iter().any(|a| a == "--repeat-reason"));
    }

    #[test_id(tw18zn1)]
    #[test]
    fn a_stacked_pass_names_the_batch_under_it_to_round_vm() {
        assert_eq!(
            super::judged_against("main", Some("r-0")),
            ["--base", "main", "--lint-batch", "r-0"]
        );
        assert_eq!(super::judged_against("main", None), ["--base", "main"]);
    }

    #[test_id(tng8wsc)]
    #[test]
    fn a_resubmit_suite_check_hands_testenv_the_deny_list_snapshot() {
        let c = suite_run_command(
            "testenv",
            "unit-tests",
            "t",
            "r",
            true,
            &[],
            Path::new("snap/deny"),
        );
        let env = c
            .get_envs()
            .find(|(k, _)| *k == "SPIRA_TEST_DENY_LIST")
            .and_then(|(_, v)| v);
        assert_eq!(env, Some(std::ffi::OsStr::new("snap/deny")));
    }

    #[test_id(tvzrqr4)]
    #[test]
    fn the_on_red_hook_survives_a_replaced_binary_and_refuses_a_spaced_path() {
        assert_eq!(
            on_red_cmd("r/queue (deleted)", "b1", "repo").as_deref(),
            Some("r/queue round failed b1 repo --suite")
        );
        assert_eq!(
            on_red_cmd("r/queue", "b1", "repo").as_deref(),
            Some("r/queue round failed b1 repo --suite")
        );
        assert_eq!(on_red_cmd("my dir/queue", "b1", "repo"), None);
    }
    use super::*;

    #[test_id(tj82vcm)]
    #[test]
    fn utc_stamp_matches_date() {
        assert_eq!(utc_stamp(0), "19700101T000000Z");
        assert_eq!(utc_stamp(1_790_000_000), "20260921T141320Z");
        assert_eq!(utc_stamp(951_782_400), "20000229T000000Z");
    }

    #[test_id(tfierok)]
    #[test]
    fn bd_json_skips_a_preamble_and_accepts_one_object() {
        let rows = parse_bd_json(
            "warning: x\n[{\"id\":\"sp-a\",\"status\":\"closed\",\"labels\":[\"l\"]}]",
        )
        .unwrap();
        assert_eq!(rows[0].id, "sp-a");
        let one = parse_bd_json("{\"id\":\"sp-b\"}").unwrap();
        assert_eq!(one[0].id, "sp-b");
        assert!(parse_bd_json("nothing").is_err());
    }

    // -------------------------------------------------------------------------- sp-hwjsq
    // notify/divergence/push/sort_rows/cancel_runs run in process now ("wave 4.32"); these
    // prove RealLib's own implementation against real git, a fake `mail` and a fake forge
    // binary — not the TestLib fakes ops.rs tests use elsewhere.

    #[test_id(tm10b3t)]
    #[test]
    fn push_adds_app_credentials_only_when_configured() {
        let args = ["-q".to_string(), "origin".to_string(), "main".to_string()];
        let argv = |app| {
            crate::ops::helpers::push_command(Path::new("repo"), &args, app)
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(" ")
        };
        let plain = argv(false);
        assert!(!plain.contains("credential.helper"), "{plain}");
        assert!(plain.contains("push"), "{plain}");
        let with_creds = argv(true);
        assert!(with_creds.contains("credential.helper"), "{with_creds}");
        assert!(
            with_creds.contains("insteadOf=git@github.com:"),
            "{with_creds}"
        );
        assert!(with_creds.contains("push"), "{with_creds}");
    }

    // ---------------------------------------------------------------------------- sp-uwhx0
    // format_batch/base_conflict/pf_gate used to source batch.sh (deleted); these run the
    // inlined bodies against a real git repo and real bash, not the FLib fakes ops.rs tests
    // use elsewhere — parity proof that the inlining kept batch.sh's own behaviour.

    fn unit_facts(
        state: runtime::units::UnitState,
        exit: Option<runtime::units::Exit>,
    ) -> runtime::units::UnitFacts {
        runtime::units::UnitFacts {
            state,
            exit,
            ..runtime::units::UnitFacts::absent()
        }
    }

    /// A [`ScriptedUnits`] whose reads fail where `fails` says so, by read number. Each other
    /// read answers the next of `polls` (the last repeats), writing the log when a poll says
    /// it has text, or with no polls what the scripted manager itself says.
    struct FlakyUnits {
        scripted: runtime::units::ScriptedUnits,
        fails: fn(u32) -> bool,
        answered: std::sync::atomic::AtomicUsize,
        polls: Vec<(runtime::units::UnitFacts, bool)>,
        log: PathBuf,
        reads: std::sync::atomic::AtomicU32,
        collected: std::sync::atomic::AtomicBool,
        /// What the wrapper leaves when the unit is collected: its exit and the log's last
        /// lines; `None` records nothing.
        on_gone: Option<(i32, String)>,
    }

    impl FlakyUnits {
        fn new(
            log: &Path,
            fails: fn(u32) -> bool,
            polls: &[(runtime::units::UnitFacts, bool)],
        ) -> FlakyUnits {
            FlakyUnits {
                scripted: runtime::units::ScriptedUnits::new(Arc::new(
                    runtime::ports::VirtualClock::new(0),
                )),
                fails,
                answered: Default::default(),
                polls: polls.to_vec(),
                log: log.to_path_buf(),
                reads: Default::default(),
                collected: Default::default(),
                on_gone: Some((0, String::new())),
            }
        }
        fn reads(&self) -> u32 {
            self.reads.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl runtime::units::Units for FlakyUnits {
        fn start(
            &self,
            spec: &runtime::units::UnitSpec,
        ) -> runtime::Result<runtime::units::UnitHandle> {
            self.scripted.start(spec)
        }
        fn stop(&self, h: &runtime::units::UnitHandle) -> runtime::Result<()> {
            self.scripted.stop(h)
        }
        fn restart(&self, h: &runtime::units::UnitHandle) -> runtime::Result<()> {
            self.scripted.restart(h)
        }
        fn facts(
            &self,
            h: &runtime::units::UnitHandle,
        ) -> runtime::Result<runtime::units::UnitFacts> {
            let read = self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            assert!(read < 1000, "the waiter never ended");
            if (self.fails)(read) {
                return Err(runtime::RuntimeError::refused(
                    "systemd: LoadUnit: no reply within 5s",
                ));
            }
            let Some(last) = self.polls.len().checked_sub(1) else {
                return self.scripted.facts(h);
            };
            let answered = self
                .answered
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let (facts, has_text) = &self.polls[answered.min(last)];
            if *has_text {
                fs::write(&self.log, "release: said\n").unwrap();
            }
            if *has_text && facts.state == runtime::units::UnitState::Absent {
                if let Some((rc, rest)) = &self.on_gone {
                    let mut log = fs::read_to_string(&self.log).unwrap_or_default();
                    log.push_str(rest);
                    fs::write(&self.log, log).unwrap();
                    fs::write(exit_record_path(&self.log), format!("{rc}\n")).unwrap();
                }
            }
            Ok(facts.clone())
        }
        fn reset_failed(&self, _h: &runtime::units::UnitHandle) -> runtime::Result<()> {
            self.collected
                .store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
    }

    /// Drive the waiter over `units`, one second per pause.
    fn await_on(units: &FlakyUnits, handle: &runtime::units::UnitHandle) -> (Detached, u64) {
        let secs = std::cell::Cell::new(0);
        let end = await_detached(units, handle, &units.log, &|| secs.get(), &|_| {
            secs.set(secs.get() + 1)
        });
        (end, secs.get())
    }

    /// The waiter over `polls`: its end, the seconds it paused, and whether it collected the unit.
    fn waited_on(polls: &[(runtime::units::UnitFacts, bool)]) -> (Detached, u64, bool) {
        let d = testkit::TempDir::new("real-await-detached");
        let units = FlakyUnits::new(&d.join("act.log"), |_| false, polls);
        let (end, secs) = await_on(&units, &runtime::units::UnitHandle::named("u.service"));
        let end = match end {
            Detached::Ended(mut r) => {
                r.err = r.err.replace(&d.path().display().to_string(), "<dir>");
                Detached::Ended(r)
            }
            unread => unread,
        };
        (
            end,
            secs,
            units.collected.load(std::sync::atomic::Ordering::SeqCst),
        )
    }

    fn ended(rc: i32, err: &str) -> Detached {
        Detached::Ended(RunOut {
            rc,
            out: String::new(),
            err: err.into(),
        })
    }

    #[test_id(tawx6tg)]
    #[test]
    fn a_unit_whose_start_job_has_not_run_is_waited_on_until_it_runs_and_is_collected() {
        use runtime::units::UnitState::*;
        let queued = unit_facts(Inactive, None);
        assert_eq!(
            detached_poll(&queued, false, None, false),
            DetachedPoll::Wait
        );
        let (end, _, collected) = waited_on(&[
            (queued, false),
            (unit_facts(Active, None), false),
            (unit_facts(Absent, None), true),
        ]);
        assert_eq!((end, collected), (ended(0, "release: said\n"), false));
    }

    #[test_id(tai9czx)]
    #[test]
    fn the_prebuild_unit_runs_the_gate_beside_the_queue_with_the_repository_and_the_callers_environment(
    ) {
        let spec = prebuild_spec(
            Path::new("rel/bin/queue"),
            "spira",
            "abc123",
            vec![("SPIRA_TOML".into(), "t".into())],
        );
        assert_eq!(spec.argv, ["rel/bin/gate", "prebuild", "spira"]);
        assert_eq!(spec.key, "spira/abc123");
        assert_eq!(spec.env, [("SPIRA_TOML".to_string(), "t".to_string())]);
    }

    #[test_id(tcphvkn)]
    #[test]
    fn a_units_own_exit_ends_the_wait_and_a_failed_ones_log_reaches_the_fault_reason() {
        use runtime::units::{Exit, UnitState::*};
        let failed = unit_facts(Failed, Some(Exit::Code(1)));
        assert_eq!(
            detached_poll(&failed, false, None, true),
            DetachedPoll::Ended(1)
        );
        assert_eq!(
            detached_poll(
                &unit_facts(Inactive, Some(Exit::Code(0))),
                false,
                None,
                true
            ),
            DetachedPoll::Ended(0)
        );
        assert_eq!(
            detached_poll(&unit_facts(Failed, Some(Exit::Signal(9))), true, None, true),
            DetachedPoll::Ended(1)
        );
        assert_eq!(
            detached_poll(&unit_facts(Inactive, None), true, None, true),
            DetachedPoll::Ended(1)
        );
        let (end, _, collected) = waited_on(&[(failed, true)]);
        assert_eq!((end, collected), (ended(1, "release: said\n"), true));
        let reason = crate::ops::deploy::step_failure(
            "activate",
            1,
            "release: restarting x.service\nx.service: restart failed: boom\n",
        );
        assert!(
            reason.contains("x.service: restart failed: boom"),
            "{reason}"
        );
    }

    #[test_id(ter0ip1)]
    #[test]
    fn a_unit_that_leaves_no_trace_or_never_starts_is_refused_by_name() {
        use runtime::units::UnitState::*;
        let gone = unit_facts(Absent, None);
        assert!(matches!(
            detached_poll(&gone, true, None, false),
            DetachedPoll::Lost(_)
        ));
        assert_eq!(
            waited_on(&[(gone, false)]).0,
            ended(127, "u.service ended without a trace in <dir>/act.log")
        );
        let (end, secs, _) = waited_on(&[(unit_facts(Inactive, None), false)]);
        assert_eq!(
            end,
            ended(
                127,
                &format!("u.service never started within {DETACHED_START_WAIT_SECS}s")
            )
        );
        assert_eq!(secs, DETACHED_START_WAIT_SECS);
    }

    #[test_id(tw8svz1)]
    #[test]
    fn a_collected_unit_is_reported_by_the_exit_and_the_last_line_it_recorded() {
        let last =
            r#"release: activating x failed: "Error: network name spira-metrics already used""#;
        let d = testkit::TempDir::new("real-await-gone");
        let mut units = FlakyUnits::new(
            &d.join("act.log"),
            |_| false,
            &[(unit_facts(runtime::units::UnitState::Absent, None), true)],
        );
        units.on_gone = Some((1, format!("{last}\n")));
        let (end, _) = await_on(&units, &runtime::units::UnitHandle::named("u.service"));
        assert_eq!(
            end,
            ended(1, &format!("release: said\n{last}\n")),
            "the exit the wrapper recorded, and the log through its last line"
        );
    }

    #[test_id(tgo9z2u)]
    #[test]
    fn a_collected_unit_that_recorded_no_exit_is_unread_and_names_no_status() {
        let d = testkit::TempDir::new("real-await-gone-unknown");
        let mut units = FlakyUnits::new(
            &d.join("act.log"),
            |_| false,
            &[(unit_facts(runtime::units::UnitState::Absent, None), true)],
        );
        units.on_gone = None;
        let (end, _) = await_on(&units, &runtime::units::UnitHandle::named("u.service"));
        let Detached::Unread(why) = end else {
            panic!("{end:?}")
        };
        assert!(why.contains("exit status is unknown"), "{why}");
        assert!(why.contains("release: said"), "{why}");
        assert!(!why.contains("exited"), "{why}");
    }

    #[test_id(tjubcg1)]
    #[test]
    fn the_start_bound_does_not_cut_off_a_unit_that_has_been_seen_to_run() {
        use runtime::units::UnitState::*;
        let mut polls =
            vec![(unit_facts(Active, None), true); 2 * DETACHED_START_WAIT_SECS as usize];
        polls.push((unit_facts(Absent, None), true));
        assert_eq!(waited_on(&polls).0, ended(0, "release: said\n"));
    }

    #[test_id(tgg1vm2)]
    #[test]
    fn a_few_failed_reads_of_a_unit_are_retried_until_its_own_end_is_read() {
        let d = testkit::TempDir::new("real-await-flaky");
        let log = d.join("act.log");
        let units = FlakyUnits::new(&log, |read| read < 3, &[]);
        units
            .scripted
            .script("release-activate", 0, runtime::units::Exit::Code(0));
        let spec = runtime::units::UnitSpec {
            task: "release-activate".into(),
            key: "abc".into(),
            argv: vec!["release".into()],
            env: Vec::new(),
            cwd: None,
        };
        let handle = runtime::units::Units::start(&units, &spec).unwrap();
        fs::write(&log, "release: abc active\n").unwrap();
        assert_eq!(
            await_on(&units, &handle).0,
            ended(0, "release: abc active\n")
        );
    }

    #[test_id(tl1cpf9)]
    #[test]
    fn a_unit_whose_state_never_reads_is_given_up_as_unread_after_the_bounded_retries() {
        let d = testkit::TempDir::new("real-await-unread");
        let units = FlakyUnits::new(&d.join("act.log"), |_| true, &[]);
        let (end, _) = await_on(&units, &runtime::units::UnitHandle::named("u.service"));
        let Detached::Unread(why) = end else {
            panic!("{end:?}")
        };
        assert_eq!(units.reads(), DETACHED_READ_RETRIES);
        assert_eq!(why, format!("cannot read the state of u.service: systemd: LoadUnit: no reply within 5s, {DETACHED_READ_RETRIES} reads in a row"));
    }

    #[test_id(ta9m43w)]
    #[test]
    fn a_read_that_succeeds_starts_the_count_of_failed_reads_again() {
        use runtime::units::UnitState::*;
        let d = testkit::TempDir::new("real-await-reset");
        // Three runs of one fewer than the bound, a good read after each.
        let alive = (unit_facts(Active, None), false);
        let polls = [
            alive.clone(),
            alive.clone(),
            alive,
            (unit_facts(Absent, None), true),
        ];
        let fails =
            |read| read < 3 * DETACHED_READ_RETRIES && (read + 1) % DETACHED_READ_RETRIES != 0;
        let units = FlakyUnits::new(&d.join("act.log"), fails, &polls);
        assert_eq!(
            await_on(&units, &runtime::units::UnitHandle::named("u.service")).0,
            ended(0, "release: said\n")
        );
    }
}

#[cfg(test)]
mod unit_of_cgroup_tests {
    use super::unit_of_cgroup;

    #[test_id(tqnwuxd)]
    #[test]
    fn the_unit_is_the_last_component_of_the_unified_line() {
        let text = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/spira-runtime-prod.service\n";
        assert_eq!(
            unit_of_cgroup(text).as_deref(),
            Some("spira-runtime-prod.service")
        );
        assert_eq!(
            unit_of_cgroup("0::/user.slice/session-3.scope\n").as_deref(),
            Some("session-3.scope")
        );
        assert_eq!(unit_of_cgroup("0::/\n"), None);
    }
}

#[cfg(test)]
mod vtime_tests {
    use super::*;
    use crate::ports::Clock;

    #[test_id(t6gsm24)]
    #[test]
    fn a_hang_guard_that_died_by_its_own_kill_after_reads_as_a_cut_not_as_a_missing_program() {
        use std::os::unix::process::ExitStatusExt;
        let status = std::process::ExitStatus::from_raw;
        assert_eq!(guard_rc(status(libc::SIGKILL)), 137);
        assert_eq!(guard_rc(status(124 << 8)), 124);
        assert_eq!(guard_rc(status(libc::SIGSEGV)), 127);
    }

    #[test_id(t58v9fb)]
    #[test]
    fn sys_clock_honours_spira_now() {
        let got = spira_config::vtime::with_now_for_test(1_900_000_000, || SysClock.now());
        assert_eq!(got, 1_900_000_000);
    }

    #[test_id(t8dnjp6)]
    #[test]
    fn branches_under_a_refs_heads_prefix_are_read_from_loose_and_packed_ref_files() {
        let d = testkit::TempDir::new("real-branches-files");
        let sha = |c: char| c.to_string().repeat(40);
        let g = d.join(".git");
        fs::create_dir_all(g.join("refs/heads/spira")).unwrap();
        fs::write(
            g.join("refs/heads/spira/sp-loose"),
            format!("{}\n", sha('1')),
        )
        .unwrap();
        fs::write(
            g.join("refs/heads/spira/sp-both"),
            format!("{}\n", sha('2')),
        )
        .unwrap();
        fs::write(g.join("packed-refs"), format!("# pack-refs\n{} refs/heads/spira/sp-packed\n{} refs/heads/spira/sp-both\n{} refs/heads/main\n", sha('3'), sha('4'), sha('5'))).unwrap();
        let want = vec![
            ("spira/sp-both".to_string(), sha('2')),
            ("spira/sp-loose".to_string(), sha('1')),
            ("spira/sp-packed".to_string(), sha('3')),
        ];
        assert_eq!(RealGit.branches(d.path(), "refs/heads/spira/"), want);
        fs::write(
            g.join("refs/heads/spira/sp-loose"),
            format!("{}\n", sha('6')),
        )
        .unwrap();
        assert_eq!(
            RealGit.branches(d.path(), "refs/heads/spira/")[1].1,
            sha('6'),
            "nothing is cached between reads"
        );
    }

    fn git_in(dir: &Path, args: &[&str]) -> String {
        let o = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    #[test_id(t1t5jwu)]
    #[test]
    fn revert_onto_undoes_a_merge_keeps_later_work_and_reports_conflicts() {
        let d = testkit::TempDir::new("real-revert-onto");
        let r = d.path();
        git_in(r, &["init", "-q", "-b", "main"]);
        fs::write(r.join("a"), "one\n").unwrap();
        fs::write(r.join("c"), "c0\n").unwrap();
        git_in(r, &["add", "."]);
        git_in(r, &["commit", "-q", "-m", "base"]);
        let base = git_in(r, &["rev-parse", "HEAD"]);
        git_in(r, &["checkout", "-q", "-b", "feat"]);
        fs::write(r.join("b"), "feature\n").unwrap();
        fs::write(r.join("c"), "c-feature\n").unwrap();
        git_in(r, &["add", "."]);
        git_in(r, &["commit", "-q", "-m", "feature"]);
        git_in(r, &["checkout", "-q", "main"]);
        git_in(r, &["merge", "-q", "--no-ff", "-m", "land", "feat"]);
        let land = git_in(r, &["rev-parse", "HEAD"]);
        fs::write(r.join("a"), "one\ntwo\n").unwrap();
        git_in(r, &["commit", "-q", "-am", "later"]);
        let head = git_in(r, &["rev-parse", "HEAD"]);
        let rev = RealGit
            .revert_onto(
                r,
                &head,
                &land,
                &base,
                "Revert \"land\"\n\nbody\n",
                "queue",
                "q@q",
            )
            .unwrap();
        assert_eq!(git_in(r, &["rev-parse", &format!("{rev}^")]), head);
        assert_eq!(
            git_in(r, &["log", "-1", "--format=%B", &rev]),
            "Revert \"land\"\n\nbody"
        );
        assert!(
            !git_in(r, &["ls-tree", "--name-only", &rev])
                .lines()
                .any(|l| l == "b"),
            "the feature file is gone"
        );
        assert_eq!(
            git_in(r, &["show", &format!("{rev}:a")]),
            "one\ntwo",
            "later work survives"
        );
        assert_eq!(git_in(r, &["show", &format!("{rev}:c")]), "c0");
        let again = RealGit
            .revert_onto(r, &rev, &rev, &head, "Reapply\n", "queue", "q@q")
            .unwrap();
        assert_eq!(
            git_in(r, &["rev-parse", &format!("{again}^{{tree}}")]),
            git_in(r, &["rev-parse", &format!("{head}^{{tree}}")])
        );
        assert_ne!(
            again, head,
            "the re-application is a commit that is not on the base"
        );
        fs::write(r.join("c"), "c-later\n").unwrap();
        git_in(r, &["commit", "-q", "-am", "touch c"]);
        let clash = git_in(r, &["rev-parse", "HEAD"]);
        let paths = RealGit
            .revert_onto(r, &clash, &land, &base, "x\n", "queue", "q@q")
            .unwrap_err();
        assert_eq!(paths, vec!["c".to_string()]);
    }
}

/// How long a started unit may go without being seen to run.
const DETACHED_START_WAIT_SECS: u64 = 60;

#[derive(Debug, PartialEq, Eq)]
enum DetachedPoll {
    Wait,
    Ended(i32),
    /// The unit was collected before its exit was seen, and it recorded none.
    ExitUnknown,
    Lost(String),
}

/// Where a detached activation's wrapper records its exit status, beside its log.
pub(crate) fn exit_record_path(log: &Path) -> PathBuf {
    log.with_extension("exit")
}

pub(crate) fn exit_unknown_text(unit: &str, log_text: &str) -> String {
    format!(
        "{unit} was collected before its exit status was seen and recorded none, so the exit status is unknown: {}",
        crate::ops::deploy::failure_lines(log_text)
    )
}

fn recorded_exit(log: &Path) -> Option<i32> {
    fs::read_to_string(exit_record_path(log))
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// `ran` is whether an earlier poll saw the unit live or exited. Until then, `inactive` with no
/// exit is a start job that has not been dispatched, not an end.
fn detached_poll(
    f: &runtime::units::UnitFacts,
    ran: bool,
    recorded: Option<i32>,
    log_has_text: bool,
) -> DetachedPoll {
    use runtime::units::{Exit, UnitState};
    match f.state {
        UnitState::Absent => match recorded {
            Some(rc) => DetachedPoll::Ended(rc),
            None if log_has_text => DetachedPoll::ExitUnknown,
            None => DetachedPoll::Lost("ended without a trace".into()),
        },
        UnitState::Failed | UnitState::Inactive => match f.exit {
            Some(Exit::Code(c)) => DetachedPoll::Ended(c),
            Some(_) => DetachedPoll::Ended(1),
            None if ran => DetachedPoll::Ended(1),
            None => DetachedPoll::Wait,
        },
        UnitState::Activating | UnitState::Active | UnitState::Deactivating => DetachedPoll::Wait,
    }
}

/// What a detached `release activate` runs, so its failure is recorded by the unit itself: the
/// caller that waits on it may be the very unit the activation restarts.
const RECORD_FAULT: &str = r#"bin=$1; sha=$2; log=$3; marker=$4; exitfile=$5; queue=$6; repo=$7; busy=$8; shift 8
"$bin" "$@"; rc=$?
printf '%s\n' "$rc" > "$exitfile.new" && mv "$exitfile.new" "$exitfile"
if [ "$rc" -eq 0 ]; then
  rm -f "$marker"
elif [ "$rc" -ne "$busy" ]; then
  { printf '%s release activate exited %s: ' "$sha" "$rc"
    awk 'NF { gsub(/^[ \t]+|[ \t]+$/, ""); printf "%s%s", sep, $0; sep = " | "; n++ } END { if (!n) printf "no output" }' "$log"
    printf '\n'; } > "$marker.new" && mv "$marker.new" "$marker"
fi
# An exit 0 that left `current` elsewhere rolled back; following up would activate it again.
if [ "$rc" -eq 0 ] && [ "$(basename "$(readlink "${queue%/bin/queue}")")" != "$sha" ]; then exit 0; fi
if [ "$rc" -ne "$busy" ] && [ -x "$queue" ]; then
  "$queue" activate-landed "$repo" >> "$log" 2>&1
fi
exit "$rc"
"#;

pub(crate) fn detached_argv(
    bin: &Path,
    args: &[String],
    log: &Path,
    fault_marker: Option<&Path>,
) -> Vec<String> {
    let bin = bin.display().to_string();
    match (fault_marker, args.get(1)) {
        (Some(marker), Some(sha)) => {
            let mut argv: Vec<String> = ["sh", "-c", RECORD_FAULT, "record-fault"]
                .map(String::from)
                .to_vec();
            let releases = args
                .iter()
                .position(|a| a == "--releases")
                .and_then(|i| args.get(i + 1));
            let queue = releases.map_or_else(String::new, |r| format!("{r}/current/bin/queue"));
            // The marker is `<queue dir>/<repo>/deploy-fault`.
            let repo = marker
                .parent()
                .and_then(Path::file_name)
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            argv.extend([
                bin,
                sha.clone(),
                log.display().to_string(),
                marker.display().to_string(),
                exit_record_path(log).display().to_string(),
                queue,
                repo,
                release::activate::BUSY_STATUS.to_string(),
            ]);
            argv.extend(args.iter().cloned());
            argv
        }
        _ => std::iter::once(bin).chain(args.iter().cloned()).collect(),
    }
}

/// Consecutive failed reads of a detached unit's state before it is given up as unread.
const DETACHED_READ_RETRIES: u32 = 24;

/// Between two reads of a detached unit's state.
const DETACHED_POLL: std::time::Duration = std::time::Duration::from_millis(500);

fn cannot_run(why: String) -> RunOut {
    RunOut {
        rc: 127,
        out: String::new(),
        err: why,
    }
}

/// Poll the unit until its own end, collecting it if the manager still holds it. A failed read
/// says nothing about the unit, which may still be switching, so it is read again.
fn await_detached(
    units: &dyn runtime::units::Units,
    handle: &runtime::units::UnitHandle,
    log: &Path,
    waited_secs: &dyn Fn() -> u64,
    sleep: &dyn Fn(std::time::Duration),
) -> Detached {
    use runtime::units::UnitState;
    let unit = &handle.name;
    let mut ran = false;
    let mut unread = 0;
    loop {
        let f = match units.facts(handle) {
            Ok(f) => f,
            Err(e) => {
                unread += 1;
                if unread >= DETACHED_READ_RETRIES {
                    return Detached::Unread(format!(
                        "cannot read the state of {unit}: {}, {unread} reads in a row",
                        e.0
                    ));
                }
                sleep(DETACHED_POLL);
                continue;
            }
        };
        unread = 0;
        ran |= f.exit.is_some()
            || matches!(
                f.state,
                UnitState::Activating | UnitState::Active | UnitState::Deactivating
            );
        let log_has_text = fs::metadata(log).is_ok_and(|m| m.len() > 0);
        match detached_poll(&f, ran, recorded_exit(log), log_has_text) {
            DetachedPoll::Wait if !ran && waited_secs() >= DETACHED_START_WAIT_SECS => {
                return Detached::Ended(cannot_run(format!(
                    "{unit} never started within {DETACHED_START_WAIT_SECS}s"
                )));
            }
            DetachedPoll::Wait => sleep(DETACHED_POLL),
            DetachedPoll::Ended(rc) => {
                if f.state != UnitState::Absent {
                    let _ = units.reset_failed(handle);
                }
                let err = fs::read_to_string(log).unwrap_or_default();
                return Detached::Ended(RunOut {
                    rc,
                    out: String::new(),
                    err,
                });
            }
            DetachedPoll::ExitUnknown => {
                let err = fs::read_to_string(log).unwrap_or_default();
                return Detached::Unread(exit_unknown_text(unit, &err));
            }
            DetachedPoll::Lost(why) => {
                return Detached::Ended(cannot_run(format!("{unit} {why} in {}", log.display())))
            }
        }
    }
}

/// `unit` when activating the release at `rel` restarts it. A host that names a deployment
/// adapter restarts the units its recorded plan placed; when that plan cannot be read the unit is
/// assumed restarted, which runs the activation apart from it, never answered from the built-in
/// manifest.
fn restarted_unit(
    expected: Result<release::deploy::Expected, String>,
    rel: &Path,
    instance: Option<&str>,
    unit: String,
) -> Option<String> {
    match (expected, instance) {
        (Err(_), _) | (Ok(release::deploy::Expected::Builtin), None) => Some(unit),
        (Ok(release::deploy::Expected::Planned(record)), _) => {
            record.has_unit(&unit).then_some(unit)
        }
        (Ok(release::deploy::Expected::Builtin), Some(instance)) => {
            release::units::is_shipped_by(rel, instance, &unit).then_some(unit)
        }
    }
}

/// The service or scope a `/proc/<pid>/cgroup` text places its process in: the last path
/// component of the unified-hierarchy line that names one.
fn unit_of_cgroup(cgroup: &str) -> Option<String> {
    cgroup
        .lines()
        .filter_map(|l| l.strip_prefix("0::"))
        .flat_map(|p| p.rsplit('/').next())
        .find(|n| n.ends_with(".service") || n.ends_with(".scope"))
        .map(str::to_string)
}

#[cfg(test)]
mod live_mends_tests {
    use super::parse_live_mends;

    #[test_id(t9maypp)]
    #[test]
    fn a_mending_listing_reads_as_each_rows_pass_and_suite_and_refuses_a_row_without_them() {
        let json = r#"[{"batch":"b","pass":2,"suite":"unit-tests","state":"MENDING"}]"#;
        assert_eq!(
            parse_live_mends(json),
            Ok(vec![(2, "unit-tests".to_string())])
        );
        assert!(parse_live_mends(r#"[{"pass":2}]"#).is_err());
        assert!(parse_live_mends("not json").is_err());
    }
}

#[cfg(test)]
mod restarted_unit_tests {
    use super::restarted_unit;
    use release::deploy::{self, Entry, Expected, Kind, Plan, Record};

    #[test_id(tgmidmy)]
    #[test]
    fn a_plan_only_service_is_restarted_by_an_activation_and_a_built_in_one_is_not_on_such_a_host()
    {
        let dir = testkit::TempDir::new("restarted-unit");
        let rel = dir.join("rel");
        std::fs::create_dir_all(rel.join("systemd")).unwrap();
        std::fs::write(rel.join("systemd/spira-extra.service"), "[Service]\n").unwrap();
        let (state, adapter) = (dir.join("run/release"), dir.join("adapter"));
        std::fs::create_dir_all(&state).unwrap();
        testkit::write_exe(&adapter, "#!/bin/sh\nexit 1\n");
        let plan = Plan {
            entries: vec![Entry {
                path: dir.join("u/shop-web.service"),
                kind: Kind::Unit,
                content: String::new(),
                mode: 0o644,
                enabled: true,
            }],
        };
        Record::of_plan(&plan).save(&state).unwrap();
        let named = adapter.display().to_string();
        let ask = |expected: Result<Expected, String>, unit: &str| {
            restarted_unit(expected, &rel, Some("prod"), unit.to_string())
        };

        assert_eq!(
            ask(Ok(Expected::Builtin), "shop-web.service"),
            None,
            "positive control: the built-in manifest does not know the unit"
        );
        assert_eq!(
            ask(Ok(Expected::Builtin), "spira-extra-prod.service").as_deref(),
            Some("spira-extra-prod.service")
        );
        let planned = || deploy::expected(&named, &state);
        assert_eq!(
            ask(planned(), "shop-web.service").as_deref(),
            Some("shop-web.service")
        );
        assert_eq!(ask(planned(), "spira-extra-prod.service"), None);
        std::fs::remove_file(state.join("deployed")).unwrap();
        assert_eq!(
            ask(planned(), "spira-extra-prod.service").as_deref(),
            Some("spira-extra-prod.service"),
            "a plan that cannot be read is not answered from the built-in manifest"
        );
    }
}

#[cfg(test)]
mod hang_guard_tests {
    use super::*;
    use std::time::Duration;

    const LIMIT: Duration = Duration::from_millis(50);

    /// Runs a guard over a `sleep`; `release` runs once the guard is going. Answers the verdict
    /// and how long the run lived after `release`.
    fn run(marker: &Path, release: impl FnOnce()) -> (Option<i32>, Duration) {
        let mut child = Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .expect("sleep starts");
        let done = new_done().unwrap();
        let group = child.id() as i32;
        std::thread::scope(|sc| {
            let guard =
                sc.spawn(|| hang_guard(group, marker, LIMIT, Duration::from_secs(5), &done));
            let released = std::time::Instant::now(); // clock-safe: a lower bound on the guard's count
            release();
            child.wait().unwrap();
            let lived = released.elapsed();
            signal_done(&done);
            (guard.join().unwrap(), lived)
        })
    }

    #[test_id(thg7q2k)]
    #[test]
    fn the_hang_guard_ends_a_run_past_its_limit_and_counts_only_from_when_the_slot_is_taken() {
        let dir = testkit::TempDir::new("hang-guard");
        let marker = dir.join(round_codes::SLOT_WAIT_FILE);
        let (cut, _) = run(&marker, || {});
        assert_eq!(cut, Some(124));

        fs::write(&marker, "1").unwrap();
        let (cut, lived) = run(&marker, || fs::remove_file(&marker).unwrap());
        assert_eq!(cut, Some(124));
        assert!(
            lived >= LIMIT,
            "counting restarts when the marker goes: {lived:?}"
        );
    }
}
