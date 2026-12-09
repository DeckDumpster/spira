//! Family Y (wave 4.21, sp-07jcz): `format_rebased`, `rebase_branch`, `recut_onto` —
//! lib.sh's generic "move a submitted branch forward" helpers, called on every landing
//! pass by dwarf, landing-pass and queue. Ported byte-for-byte from lib.sh (`spira/lib.sh`
//! around line 5617-5880); the three `REBASE_*`/two `RECUT_*` bash globals become the typed
//! [`RebaseResult`] / [`RecutResult`] returned here. lib.sh's own copies become one-line
//! shims to this crate's `rebase-stale` binary (`rebase-branch`, `recut-onto` subcommands),
//! so the bash-seam callers (dwarf, landing-pass, queue) do not change at all.
//!
//! Distinct from this crate's own `engine`/`holder`/`resolve` (the sp-x1c6k mechanical
//! "stale branch" tool, a different program with its own scratch tree
//! `.rebase-stale.<repo>`). This family's scratch tree keeps lib.sh's own name,
//! `.rebase.<repo-basename>`, because a leftover tree from before this port must still be
//! found at the same path.
//!
//! Pre-destruction salvage in this path goes through `hel`'s destruction chokepoint in-process.
//! Only the private scratch tree is ever removed; a leftover worktree on the branch is
//! `reset --hard`, never removed.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::engine::{lock, Lock};
use crate::git::{fresh_scratch, Git};

#[derive(Clone, Debug)]
pub struct BranchConfig {
    /// `$SPIRA_RUN` — the scratch tree lives at `<run>/worktree/.rebase.<repo-basename>`.
    pub run: PathBuf,
    /// `$SPIRA_REAPLOG` (or `<run>/reap.log`) — the chokepoint's own log, named here because
    /// `hel::reap::{prune_worktrees,salvage}` take it as an explicit argument.
    pub reaplog: PathBuf,
    pub git_name: String,
    pub git_email: String,
    /// `${SPIRA_FORMAT_TIMEOUT:-300}`.
    pub format_timeout: Duration,
    pub lock_wait: Duration,
}

/// `$REBASE_FAILURE`. `Display`/`as_str` render lib.sh's own words byte for byte — callers
/// (landing-pass's `model::Rebase.failure`, queue's `Err(String)`) still compare against
/// these exact strings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RebaseFailure {
    Conflict,
    RebaseRefused,
    NoBase,
    NoBranch,
    NoWorktree,
}

impl RebaseFailure {
    pub fn as_str(self) -> &'static str {
        match self {
            RebaseFailure::Conflict => "conflict",
            RebaseFailure::RebaseRefused => "rebase-refused",
            RebaseFailure::NoBase => "no-base",
            RebaseFailure::NoBranch => "no-branch",
            RebaseFailure::NoWorktree => "no-worktree",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RebaseResult {
    pub ok: bool,
    pub failure: Option<RebaseFailure>,
    pub conflicts: String,
    pub refused_reason: String,
}

impl RebaseResult {
    /// 1 is a verdict on the branch, which a caller may send back to rework; 3 says no scratch
    /// tree could be taken, so nothing was judged.
    pub fn exit_code(&self) -> u8 {
        match self.failure {
            _ if self.ok => 0,
            Some(RebaseFailure::NoWorktree) => 3,
            _ => 1,
        }
    }

    fn ok() -> RebaseResult {
        RebaseResult {
            ok: true,
            ..Default::default()
        }
    }
    fn fail(failure: RebaseFailure) -> RebaseResult {
        RebaseResult {
            ok: false,
            failure: Some(failure),
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecutResult {
    pub ok: bool,
    pub applied: u32,
    pub conflicts: String,
}

fn basename(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn scratch_path(run: &Path, repo: &Path) -> PathBuf {
    run.join("worktree")
        .join(format!(".rebase.{}", basename(repo)))
}

/// This family's scratch tree, rebuilt at `onto`, and the lock that makes it this run's alone.
fn take_scratch(cfg: &BranchConfig, repo: &Git, onto: &str) -> Option<(Lock, Git)> {
    let held = cfg.run.join(format!("rebase.{}.lock", basename(&repo.dir)));
    let scratch = scratch_path(&cfg.run, &repo.dir);
    lock(&held, cfg.lock_wait)
        .and_then(|l| Ok((l, fresh_scratch(repo, &scratch, onto)?)))
        .map_err(|e| eprintln!("rebase-stale: {e}"))
        .ok()
}

/// lib.sh `rebase_branch <branch> <onto> <repo> <name>`. The caller must already have
/// established that no live dwarf holds `br` (lib.sh's own precondition; unchanged — this
/// port adds no liveness check of its own, exactly as the bash did not).
pub fn rebase_branch(
    cfg: &BranchConfig,
    repo: &Path,
    br: &str,
    onto: &str,
    name: &str,
    format_cmd: &str,
) -> RebaseResult {
    let repo_git = Git::new(repo, &cfg.git_name, &cfg.git_email);

    if repo_git.rev(onto).is_none() {
        return RebaseResult::fail(RebaseFailure::NoBase);
    }
    if !repo_git.ok(["show-ref", "--verify", "-q", &format!("refs/heads/{br}")]) {
        return RebaseResult::fail(RebaseFailure::NoBranch);
    }
    if repo_git.is_ancestor(onto, &format!("refs/heads/{br}")) {
        return RebaseResult::ok();
    }

    // A dead run can leave the branch checked out in the scratch tree itself.
    let scratch = scratch_path(&cfg.run, repo);
    let holder =
        crate::git::worktree_of(&repo_git, br).filter(|wt| wt.file_name() != scratch.file_name());
    let mut _lock = None;
    let (wt, is_scratch) = match holder {
        Some(wt) => (wt, false),
        None => {
            let Some((held, scratch_git)) = take_scratch(cfg, &repo_git, onto) else {
                return RebaseResult::fail(RebaseFailure::NoWorktree);
            };
            _lock = Some(held);
            if !scratch_git.ok(["checkout", "-q", "-B", br, &format!("refs/heads/{br}")]) {
                return RebaseResult::fail(
                    if repo_git.ok(["show-ref", "--verify", "-q", &format!("refs/heads/{br}")]) {
                        RebaseFailure::NoWorktree
                    } else {
                        RebaseFailure::NoBranch
                    },
                );
            }
            (scratch, true)
        }
    };

    let wt_git = Git::new(&wt, &cfg.git_name, &cfg.git_email);

    // `git diff --quiet HEAD` — dirty tracked state is routine (wiki/tasks.md, a generated
    // file, is rewritten by a timer) and is salvaged then hard-reset, never left in place.
    if !wt_git.ok(["diff", "--quiet", "HEAD"]) {
        let id = br.rsplit('/').next().unwrap_or(br);
        // Salvage's own result is not checked — matches the bash, which piped it to
        // `/dev/null` with no `||` chain and proceeded to the hard reset regardless.
        let _ = hel::reap::salvage(&cfg.run, &cfg.reaplog, &format!("{id}-prerebase"), &wt);
        let _ = wt_git.ok(["reset", "-q", "--hard", "HEAD"]);
    }

    let rebase_run = wt_git.run(["rebase", "-q", onto]);
    let result = if !rebase_run.ok {
        let conflicts = wt_git.unmerged_paths().join(" ");
        let _ = wt_git.ok(["rebase", "--abort"]);
        if !conflicts.is_empty() {
            RebaseResult {
                ok: false,
                failure: Some(RebaseFailure::Conflict),
                conflicts,
                refused_reason: String::new(),
            }
        } else {
            let reason = rebase_run.stderr.lines().next().unwrap_or("").to_string();
            RebaseResult {
                ok: false,
                failure: Some(RebaseFailure::RebaseRefused),
                conflicts: String::new(),
                refused_reason: reason,
            }
        }
    } else {
        // THE REBASE ACTUALLY REPLAYED COMMITS — format_rebased only runs on this path,
        // never on the already-an-ancestor no-op (which returned above) or on a failure.
        format_rebased(cfg, br, onto, &wt_git, name, format_cmd);
        RebaseResult::ok()
    };

    // Let go of the branch: a scratch tree still holding it would refuse a later
    // `git branch -D` the way holding it in any worktree does.
    if is_scratch {
        let _ = wt_git.ok(["checkout", "-q", "--detach"]);
    }
    result
}

/// lib.sh `format_rebased <branch> <onto> <worktree> <name>` — always a no-op on the
/// caller's result; a formatter failure changes nothing (`git checkout -q -- .` discards
/// whatever it touched) and the rebase it ran on top of stands either way.
fn format_rebased(
    cfg: &BranchConfig,
    br: &str,
    onto: &str,
    wt: &Git,
    name: &str,
    format_cmd: &str,
) {
    if format_cmd.is_empty() {
        return;
    }
    let cargo_bin = std::env::var("HOME")
        .map(|h| format!("{h}/.cargo/bin"))
        .unwrap_or_default();
    let path = format!("{cargo_bin}:{}", std::env::var("PATH").unwrap_or_default());
    let ran = spira_config::bounded::bounded("timeout")
        .arg(cfg.format_timeout.as_secs().to_string())
        .arg("bash")
        .arg("-c")
        .arg(format_cmd)
        .current_dir(&wt.dir)
        .env_clear()
        .env("PATH", &path)
        .env("HOME", std::env::var("HOME").unwrap_or_default())
        .env("TERM", "dumb")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ran {
        eprintln!("format: {name}'s formatter failed on {br} — leaving the rebase unformatted");
        let _ = wt.ok(["checkout", "-q", "--", "."]);
        return;
    }

    // The branch's own files, from history (onto..HEAD), filtered to paths that still exist
    // — a path the branch deleted cannot have been reformatted.
    let paths: Vec<String> = wt
        .diff_name_only_z(onto, "HEAD")
        .into_iter()
        .filter(|f| wt.dir.join(f).is_file())
        .collect();
    if !paths.is_empty() {
        let mut args: Vec<String> = vec!["add".into(), "--".into()];
        args.extend(paths);
        let _ = wt.ok(args);
    }

    // Everything the formatter touched outside the branch's own work goes back.
    let _ = wt.ok(["checkout", "-q", "--", "."]);
    if wt.ok(["diff", "--cached", "--quiet"]) {
        return; // nothing staged — no commit.
    }

    let tail = br.rsplit('/').next().unwrap_or(br);
    let msg = format!(
        "spira: re-format {tail} after rebase onto {onto}\n\nThe rebase replayed cleanly and nothing re-ran {name}'s formatter on the result, so\nthe tree its own check tests was machine-produced. Formatted with: {format_cmd}\n"
    );
    let _ = wt.run_stdin(["commit", "-q", "-F", "-"], &msg);
    eprintln!("format: re-formatted {br} after its rebase onto {onto}");
}

/// lib.sh `recut_onto <branch> <onto> <repo> <name>` — cherry-picks the branch's own commits
/// one by one onto `onto` in the shared scratch tree, advancing as far as they allow. The
/// branch ref moves only when at least one commit landed (moving it with zero would strip
/// all work and leave a trivially-clean branch the next pass certifies with no content).
pub fn recut_onto(
    cfg: &BranchConfig,
    repo: &Path,
    br: &str,
    onto: &str,
    _name: &str,
) -> RecutResult {
    let repo_git = Git::new(repo, &cfg.git_name, &cfg.git_email);

    if repo_git.rev(onto).is_none() {
        return RecutResult {
            ok: false,
            applied: 0,
            conflicts: "no-base".into(),
        };
    }
    if !repo_git.ok(["show-ref", "--verify", "-q", &format!("refs/heads/{br}")]) {
        return RecutResult {
            ok: false,
            applied: 0,
            conflicts: "no-branch".into(),
        };
    }
    if repo_git.is_ancestor(onto, &format!("refs/heads/{br}")) {
        return RecutResult {
            ok: true,
            applied: 0,
            conflicts: String::new(),
        };
    }
    let Some(old_base) = repo_git.out(["merge-base", onto, &format!("refs/heads/{br}")]) else {
        return RecutResult {
            ok: false,
            applied: 0,
            conflicts: "no-merge-base".into(),
        };
    };

    let Some((_lock, scratch_git)) = take_scratch(cfg, &repo_git, onto) else {
        return RecutResult {
            ok: false,
            applied: 0,
            conflicts: "no-worktree".into(),
        };
    };

    let commits: Vec<String> = repo_git
        .out(["rev-list", "--reverse", &format!("{old_base}..{br}")])
        .map(|s| s.lines().map(String::from).collect())
        .unwrap_or_default();

    let mut applied: u32 = 0;
    let mut conflicts = String::new();
    let mut ok = true;
    for commit in &commits {
        if commit.is_empty() {
            continue;
        }
        let cp = scratch_git.run(["cherry-pick", commit]);
        if !cp.ok {
            conflicts = scratch_git.unmerged_paths().join(" ");
            if conflicts.is_empty() {
                conflicts = cp.stderr.lines().next().unwrap_or("").to_string();
            }
            let _ = scratch_git.ok(["cherry-pick", "--abort"]);
            ok = false;
            break;
        }
        applied += 1;
    }

    let new_tip = scratch_git.rev("HEAD");
    if applied > 0 {
        if let Some(tip) = &new_tip {
            let _ = repo_git.ok(["update-ref", &format!("refs/heads/{br}"), tip]);
        }
    }
    let _ = scratch_git.ok(["checkout", "-q", "--detach"]);

    RecutResult {
        ok,
        applied,
        conflicts,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `member` behind `main` by one commit, and the scratch tree an earlier run created, with
    /// the `index.lock` it died holding.
    fn behind_with_a_locked_scratch(tmp: &testkit::TempDir) -> (Git, BranchConfig) {
        let dir = tmp.path().join("repo");
        std::fs::create_dir_all(&dir).unwrap();
        let g = Git::new(&dir, "t", "t@example.invalid");
        let commit = |file: &str| {
            std::fs::write(dir.join(file), file).unwrap();
            assert!(g.run(["add", file]).ok);
            assert!(g.run(["commit", "-q", "-m", file]).ok);
        };
        assert!(g.run(["init", "-q", "-b", "main"]).ok);
        commit("base");
        assert!(g.run(["checkout", "-q", "-b", "member"]).ok);
        commit("theirs");
        assert!(g.run(["checkout", "-q", "main"]).ok);
        commit("ours");
        let cfg = BranchConfig {
            run: tmp.path().join("run"),
            reaplog: tmp.path().join("run/reap.log"),
            git_name: "t".into(),
            git_email: "t@example.invalid".into(),
            format_timeout: Duration::from_secs(1),
            lock_wait: Duration::ZERO,
        };
        let scratch = scratch_path(&cfg.run, &dir);
        std::fs::create_dir_all(scratch.parent().unwrap()).unwrap();
        let path = scratch.to_str().unwrap();
        assert!(
            g.run(["worktree", "add", "-q", "--detach", path, "main"])
                .ok
        );
        let index = Git::new(&scratch, "t", "t@example.invalid")
            .git_path("index")
            .unwrap();
        std::fs::write(index.with_extension("lock"), "").unwrap();
        (g, cfg)
    }

    #[test_id(tlmgnk9)]
    #[test]
    fn rebase_branch_is_not_stopped_by_a_lock_a_dead_run_left_in_its_scratch() {
        let tmp = testkit::TempDir::new("rebase-branch-locked");
        let (g, cfg) = behind_with_a_locked_scratch(&tmp);

        let r = rebase_branch(&cfg, &g.dir, "member", "main", "repo", "");

        assert_eq!(r, RebaseResult::ok());
        assert!(g.is_ancestor("main", "member"));
    }

    #[test_id(tsymy40)]
    #[test]
    fn a_branch_a_dead_run_left_checked_out_in_the_scratch_is_still_rebased() {
        let tmp = testkit::TempDir::new("rebase-branch-held");
        let (g, cfg) = behind_with_a_locked_scratch(&tmp);
        let scratch = Git::new(scratch_path(&cfg.run, &g.dir), "t", "t@example.invalid");
        let lock = scratch.git_path("index").unwrap().with_extension("lock");
        std::fs::remove_file(&lock).unwrap();
        assert!(scratch.run(["checkout", "-q", "member"]).ok);
        std::fs::write(&lock, "").unwrap();

        let r = rebase_branch(&cfg, &g.dir, "member", "main", "repo", "");

        assert_eq!(r, RebaseResult::ok());
        assert!(g.is_ancestor("main", "member"));
    }

    #[test_id(ticfpfm)]
    #[test]
    fn a_scratch_another_run_holds_is_no_verdict_on_the_branch() {
        let tmp = testkit::TempDir::new("rebase-branch-busy");
        let (g, cfg) = behind_with_a_locked_scratch(&tmp);
        let _other = lock(&cfg.run.join("rebase.repo.lock"), Duration::ZERO).unwrap();

        let r = rebase_branch(&cfg, &g.dir, "member", "main", "repo", "");

        assert_eq!(r.exit_code(), 3, "{r:?}");
    }

    #[test_id(t8mgiqs)]
    #[test]
    fn recut_onto_is_not_stopped_by_a_lock_a_dead_run_left_in_its_scratch() {
        let tmp = testkit::TempDir::new("recut-locked");
        let (g, cfg) = behind_with_a_locked_scratch(&tmp);

        let r = recut_onto(&cfg, &g.dir, "member", "main", "repo");

        assert_eq!((r.ok, r.applied), (true, 1), "{r:?}");
        assert!(g.is_ancestor("main", "member"));
    }
}
