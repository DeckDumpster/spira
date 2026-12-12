//! Every git question the Hel asks. Mostly read-only (`fetch` and `update-ref` of an
//! archive ref being the exceptions noted in the original header) plus, since the
//! destruction chokepoint moved here from lib.sh (sp-9envm), the mutations that chokepoint
//! itself makes: `worktree remove`, `branch -D` under `SPIRA_REF_SANCTIONED`, and the
//! worktree-prune/repair pair. Each answers what the lib.sh function of the same name
//! answered.

use crate::sweep::{is_stack_merge, only_stack_merges};
use spira_config::bounded::{bounded_for, Bounded};
use std::path::{Path, PathBuf};
use std::process::Stdio;

pub struct Git<'a>(pub &'a Path);

pub struct WorktreeEntry {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub locked: bool,
    pub prunable: bool,
}

impl Git<'_> {
    fn cmd(&self, args: &[&str]) -> Bounded {
        let mut c = bounded_for("git", "0");
        c.arg("-C")
            .arg(self.0)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        c
    }
    /// stdout on success.
    pub fn out(&self, args: &[&str]) -> Option<String> {
        let o = self.cmd(args).output().ok()?;
        o.status
            .success()
            .then(|| String::from_utf8_lossy(&o.stdout).into_owned())
    }
    pub fn ok(&self, args: &[&str]) -> bool {
        self.cmd(args)
            .stdout(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    /// `refs/heads/spira/*`, short names, in git's own order.
    pub fn spira_branches(&self) -> Vec<String> {
        self.out(&[
            "for-each-ref",
            "--format=%(refname:short)",
            "refs/heads/spira/*",
        ])
        .map(|s| {
            s.lines()
                .filter(|l| !l.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
    }
    /// `rev-list --count base..br`; None is the shell's `?`.
    pub fn ahead(&self, base: &str, br: &str) -> Option<u64> {
        self.out(&["rev-list", "--count", &format!("{base}..{br}")])
            .and_then(|s| s.trim().parse().ok())
    }
    pub fn is_ancestor(&self, a: &str, b: &str) -> bool {
        self.ok(&["merge-base", "--is-ancestor", a, b])
    }
    pub fn rev_parse(&self, r: &str) -> Option<String> {
        self.out(&["rev-parse", r])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
    pub fn verify(&self, r: &str) -> Option<String> {
        self.out(&["rev-parse", "-q", "--verify", r])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
    pub fn branch_exists(&self, br: &str) -> bool {
        self.ok(&["show-ref", "--verify", "-q", &format!("refs/heads/{br}")])
    }
    /// merge-tree --write-tree exits 0: the merge is clean (no conflict).
    pub fn merges_clean(&self, base: &str, br: &str) -> bool {
        self.ok(&[
            "-c",
            &format!("attr.tree={base}"),
            "merge-tree",
            "--write-tree",
            base,
            br,
        ])
    }

    /// `read`, held under [`spira_config::git_refs::repository_key`] so it starts no git until a
    /// ref or a worktree registration moves. `None` is a read git did not answer, and is not held.
    pub fn held<T: Clone + Send + 'static>(
        &self,
        question: &str,
        read: impl FnOnce() -> Option<T>,
    ) -> Option<T> {
        self.held_under(
            spira_config::git_refs::repository_key(self.0).as_deref(),
            question,
            read,
        )
    }

    /// [`Git::held`] under a repository key the caller read once for all its questions.
    pub fn held_under<T: Clone + Send + 'static>(
        &self,
        key: Option<&str>,
        question: &str,
        read: impl FnOnce() -> Option<T>,
    ) -> Option<T> {
        match key {
            Some(key) => spira_config::git_refs::held(self.0, question, key, || {
                read().ok_or_else(String::new)
            })
            .ok(),
            None => read(),
        }
    }

    /// `(branch, tip)` of every `refs/heads/spira/*`, in git's own order, in one call.
    pub fn spira_branch_tips(&self) -> Vec<(String, String)> {
        self.try_spira_branch_tips().unwrap_or_default()
    }

    pub fn try_spira_branch_tips(&self) -> Option<Vec<(String, String)>> {
        self.out(&[
            "for-each-ref",
            "--format=%(refname:short) %(objectname)",
            "refs/heads/spira/*",
        ])
        .map(|s| {
            s.lines()
                .filter_map(|l| l.split_once(' '))
                .map(|(b, t)| (b.to_string(), t.to_string()))
                .collect()
        })
    }

    /// [`Git::branch_exists`], telling a branch that is absent (show-ref's exit 1) from no answer.
    pub fn try_branch_exists(&self, br: &str) -> Option<bool> {
        let o = self
            .cmd(&["show-ref", "--verify", "-q", &format!("refs/heads/{br}")])
            .output()
            .ok()?;
        match o.status.code()? {
            0 => Some(true),
            1 => Some(false),
            _ => None,
        }
    }

    /// The `spira/*` branches whose tip is an ancestor of <base>, in one call. A failed read is
    /// the empty set, never "all of them": nothing is then judged landed without proof.
    pub fn spira_merged_into(&self, base: &str) -> std::collections::BTreeSet<String> {
        self.try_merged_under(base, "refs/heads/spira/*")
            .unwrap_or_default()
    }

    /// [`Git::spira_merged_into`] over every local branch.
    pub fn branches_merged_into(&self, base: &str) -> std::collections::BTreeSet<String> {
        self.try_merged_under(base, "refs/heads")
            .unwrap_or_default()
    }

    pub fn try_merged_under(
        &self,
        base: &str,
        pattern: &str,
    ) -> Option<std::collections::BTreeSet<String>> {
        let merged = format!("--merged={base}");
        self.out(&[
            "for-each-ref",
            merged.as_str(),
            "--format=%(refname:short)",
            pattern,
        ])
        .map(|s| {
            s.lines()
                .filter(|l| !l.is_empty())
                .map(String::from)
                .collect()
        })
    }

    /// The tree `merge-tree` writes for merging <br> into <base>; None when the merge conflicts or fails.
    pub fn merged_tree(&self, base: &str, br: &str) -> Option<String> {
        self.try_merged_tree(base, br).flatten()
    }

    /// [`Git::merged_tree`] telling a conflict (`Some(None)`, exit 1) from git not answering (`None`).
    pub fn try_merged_tree(&self, base: &str, br: &str) -> Option<Option<String>> {
        let o = self
            .cmd(&[
                "-c",
                &format!("attr.tree={base}"),
                "merge-tree",
                "--write-tree",
                base,
                br,
            ])
            .output()
            .ok()?;
        match o.status.code()? {
            0 => Some(Some(
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_string(),
            )),
            1 => Some(None),
            _ => None,
        }
    }

    /// <base> already holds every change <br> makes: an ancestor, or a merge whose tree is the
    /// base's own (the proof that survives a squash). Same answer as `spira-lc content-landed`.
    pub fn content_on_base(&self, br: &str, base: &str) -> bool {
        let Some(ahead) = self.ahead(base, br) else {
            return false;
        };
        if self.is_ancestor(br, base) {
            return true;
        }
        if ahead == 0 {
            return false;
        }
        let Some(merged) = self.merged_tree(base, br) else {
            return false;
        };
        !merged.is_empty()
            && self
                .rev_parse(&format!("{base}^{{tree}}"))
                .is_some_and(|t| t == merged)
    }

    /// [`Git::content_on_base`] that also asks whether the change is still in `base`'s tree: a
    /// branch that reached `base` and was later reverted is an ancestor, or merges clean, yet its
    /// change is gone, so its own patch must reverse-apply to `base`'s tree.
    pub fn change_in_force(&self, br: &str, base: &str) -> bool {
        if !self.content_on_base(br, base) {
            return false;
        }
        let fork = if self.is_ancestor(br, base) {
            self.fork_of_merged(br, base)
        } else {
            self.out(&["merge-base", br, base])
                .map(|s| s.trim().to_string())
        };
        let Some(fork) = fork.filter(|f| !f.is_empty()) else {
            return false;
        };
        let Some(patch) = self.out(&["diff", "--binary", &fork, br]) else {
            return false;
        };
        if patch.trim().is_empty() {
            return true;
        }
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let index = std::env::temp_dir().join(format!(
            "hel-in-force-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let ok = self
            .cmd(&["read-tree", base])
            .env("GIT_INDEX_FILE", &index)
            .status()
            .is_ok_and(|s| s.success())
            && self
                .cmd(&["apply", "-R", "--check", "--cached"])
                .env("GIT_INDEX_FILE", &index)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .and_then(|mut ch| {
                    use std::io::Write;
                    if let Some(mut si) = ch.stdin.take() {
                        let _ = si.write_all(patch.as_bytes());
                    }
                    ch.wait()
                })
                .is_ok_and(|s| s.success());
        let _ = std::fs::remove_file(&index);
        ok
    }

    /// Where an already-merged `br` forked: the merge-base of the merge commit that took it and
    /// that merge's first parent; a fast-forward or rebase merge has no such commit, so its tip's parent.
    fn fork_of_merged(&self, br: &str, base: &str) -> Option<String> {
        let merges = self.out(&[
            "rev-list",
            "--merges",
            "--reverse",
            "--ancestry-path",
            &format!("{br}..{base}"),
        ])?;
        for m in merges.lines() {
            let parents = self.out(&["rev-list", "--parents", "-n1", m])?;
            let p: Vec<&str> = parents.split_whitespace().collect();
            if p.len() >= 3 && self.is_ancestor(br, p[2]) {
                return self
                    .out(&["merge-base", p[1], br])
                    .map(|s| s.trim().to_string());
            }
        }
        self.out(&["rev-parse", &format!("{br}^")])
            .map(|s| s.trim().to_string())
    }

    /// The proof that a merged pull request's change is on the landing ref, for a row with no
    /// delivery round: `merge-tree:<sha>` while its change is in force on the merge commit, or
    /// `ancestry:<sha>` when its branch is gone and the merge commit is an ancestor of `HEAD`.
    pub fn merged_proof(&self, br: &str, merge_sha: &str) -> Option<String> {
        if self.change_in_force(br, merge_sha) {
            Some(format!("merge-tree:{merge_sha}"))
        } else if self.verify(&format!("{br}^{{commit}}")).is_none()
            && self.is_ancestor(merge_sha, "HEAD")
        {
            Some(format!("ancestry:{merge_sha}"))
        } else {
            None
        }
    }

    /// A commit in `base..br`, other than a stack merge, whose subject names <id>: the branch
    /// did work for the bead.
    /// Without one an empty diff proves nothing — any branch's diff against the base can be
    /// empty.
    pub fn has_own_commit(&self, base: &str, br: &str, id: &str) -> bool {
        self.try_has_own_commit(base, br, id).unwrap_or(false)
    }

    pub fn try_has_own_commit(&self, base: &str, br: &str, id: &str) -> Option<bool> {
        let range = format!("{base}..{br}");
        let grep = format!("--grep={id}");
        self.out(&["log", "--format=%s", "-F", grep.as_str(), range.as_str()])
            .map(|s| {
                s.lines().filter(|l| !is_stack_merge(l, id)).any(|l| {
                    l.match_indices(id).any(|(i, _)| {
                        !l[i + id.len()..]
                            .starts_with(|c: char| c.is_alphanumeric() || c == '.' || c == '-')
                    })
                })
            })
    }

    /// A commit on <base> itself names <id>: a squash merge carries the bead id on the landing
    /// ref, not on the branch's own commits.
    pub fn base_names(&self, base: &str, id: &str, window: u32) -> bool {
        self.try_base_names(base, id, window).unwrap_or(false)
    }

    pub fn try_base_names(&self, base: &str, id: &str, window: u32) -> Option<bool> {
        let n = format!("-n{window}");
        let grep = format!("--grep={id}");
        self.out(&["log", "--format=%s", n.as_str(), "-F", grep.as_str(), base])
            .map(|s| {
                s.lines().any(|l| {
                    l.match_indices(id).any(|(i, _)| {
                        !l[i + id.len()..]
                            .starts_with(|c: char| c.is_alphanumeric() || c == '.' || c == '-')
                    })
                })
            })
    }

    /// Every commit in `base..br` is a stack merge, which carries no work of <id>'s own; false
    /// when there are none.
    pub fn only_stacked_base(&self, base: &str, br: &str, id: &str) -> bool {
        self.try_only_stacked_base(base, br, id).unwrap_or(false)
    }

    pub fn try_only_stacked_base(&self, base: &str, br: &str, id: &str) -> Option<bool> {
        let range = format!("{base}..{br}");
        self.out(&["log", "--format=%s", range.as_str()])
            .map(|s| only_stack_merges(&s, id))
    }

    /// `git cherry base br` has a `+` line: a commit unique to <br> with no patch-equivalent
    /// on <base>.
    pub fn cherry_unapplied(&self, base: &str, br: &str) -> bool {
        self.try_cherry_unapplied(base, br).unwrap_or(false)
    }

    pub fn try_cherry_unapplied(&self, base: &str, br: &str) -> Option<bool> {
        self.out(&["cherry", base, br])
            .map(|s| s.lines().any(|l| l.starts_with('+')))
    }

    /// A queue cut rewrites hashes, so `cherry` cannot see a landed commit. Landed by name:
    /// <base> holds commits naming <id> (within the last `window`) that between them touch
    /// every path <br> changes since the merge base, so no path of the branch's own is unlanded.
    pub fn landed_by_subject(&self, base: &str, br: &str, id: &str, window: u32) -> bool {
        self.try_landed_by_subject(base, br, id, window)
            .unwrap_or(false)
    }

    pub fn try_landed_by_subject(
        &self,
        base: &str,
        br: &str,
        id: &str,
        window: u32,
    ) -> Option<bool> {
        let n = format!("-n{window}");
        let grep = format!("--grep={id}");
        let log = self.out(&[
            "log",
            "--format=%H %s",
            n.as_str(),
            "-F",
            grep.as_str(),
            base,
        ])?;
        let named = |s: &str| {
            s.match_indices(id).any(|(i, _)| {
                !s[i + id.len()..]
                    .starts_with(|c: char| c.is_alphanumeric() || c == '.' || c == '-')
            })
        };
        let shas: Vec<&str> = log
            .lines()
            .filter(|l| named(l.split_once(' ').map_or("", |x| x.1)))
            .filter_map(|l| l.split(' ').next())
            .collect();
        if shas.is_empty() {
            return Some(false);
        }
        let mb = self.out(&["merge-base", base, br])?;
        let mut own: Vec<String> = self
            .out(&["diff", "--name-only", mb.trim(), br])?
            .lines()
            .map(String::from)
            .collect();
        if own.is_empty() {
            return Some(false);
        }
        for sha in shas {
            let files = self.out(&["show", "--name-only", "--format=", sha])?;
            own.retain(|p| !files.lines().any(|f| f == p));
        }
        Some(own.is_empty())
    }

    /// The first five paths `diff --name-only base br` names.
    pub fn diff_names(&self, base: &str, br: &str) -> String {
        self.out(&["diff", "--name-only", base, br])
            .map(|s| s.lines().take(5).collect::<Vec<_>>().join("\n"))
            .unwrap_or_default()
    }

    /// `worktree list --porcelain` as (path, branch-if-any) pairs.
    pub fn worktrees(&self) -> Vec<(PathBuf, Option<String>)> {
        self.try_worktrees().unwrap_or_default()
    }

    pub fn try_worktrees(&self) -> Option<Vec<(PathBuf, Option<String>)>> {
        let out = self.out(&["worktree", "list", "--porcelain"])?;
        let mut v: Vec<(PathBuf, Option<String>)> = Vec::new();
        for line in out.lines() {
            if let Some(p) = line.strip_prefix("worktree ") {
                v.push((PathBuf::from(p), None));
            } else if let Some(b) = line.strip_prefix("branch ") {
                if let Some(last) = v.last_mut() {
                    last.1 = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
                }
            }
        }
        Some(v)
    }
    /// Every registered worktree with its branch and git's own lock record; a prunable
    /// entry (directory gone) is left out, that is `worktree prune`'s.
    pub fn worktree_entries(&self) -> Option<Vec<WorktreeEntry>> {
        let out = self.out(&["worktree", "list", "--porcelain"])?;
        let mut v: Vec<WorktreeEntry> = Vec::new();
        for line in out.lines() {
            if let Some(p) = line.strip_prefix("worktree ") {
                v.push(WorktreeEntry {
                    path: PathBuf::from(p),
                    branch: None,
                    locked: false,
                    prunable: false,
                });
            } else if let Some(last) = v.last_mut() {
                if let Some(b) = line.strip_prefix("branch ") {
                    last.branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
                } else if line == "locked" || line.starts_with("locked ") {
                    last.locked = true;
                } else if line == "prunable" || line.starts_with("prunable ") {
                    last.prunable = true;
                }
            }
        }
        v.retain(|e| !e.prunable);
        Some(v)
    }

    /// Short names of the local branches matching `pattern` (a `for-each-ref` ref pattern).
    pub fn branches_matching(&self, pattern: &str) -> Vec<String> {
        self.out(&["for-each-ref", "--format=%(refname:short)", pattern])
            .map(|s| {
                s.lines()
                    .filter(|l| !l.is_empty())
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The commits of <br> with no patch-equivalent on <base> (`git cherry`'s `+` lines).
    pub fn cherry_unapplied_commits(&self, base: &str, br: &str) -> Option<Vec<String>> {
        self.out(&["cherry", base, br]).map(|s| {
            s.lines()
                .filter_map(|l| l.strip_prefix("+ "))
                .map(|c| c.trim().to_string())
                .collect()
        })
    }

    pub fn subject_of(&self, commit: &str) -> String {
        self.out(&["log", "-1", "--format=%s", commit])
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    }

    /// `worktree remove <path>` without `--force`: git itself refuses a dirty or locked tree.
    pub fn worktree_remove(&self, path: &Path) -> bool {
        self.ok(&["worktree", "remove", &path.to_string_lossy()])
    }

    /// lib.sh worktree_of: the registered worktree holding <br>.
    pub fn worktree_of(&self, br: &str) -> Option<PathBuf> {
        self.worktrees()
            .into_iter()
            .find(|(_, b)| b.as_deref() == Some(br))
            .map(|(p, _)| p)
    }

    pub fn fetch(&self, remote: &str) {
        let _ = self.ok(&["fetch", "-q", remote]);
    }
    pub fn update_ref(&self, r: &str, sha: &str) -> bool {
        self.ok(&["update-ref", r, sha])
    }

    // ---- the destruction chokepoint's own mutations (sp-9envm) -------------------------

    /// `worktree remove --force <path>`. lib.sh's spira_destroy_worktree falls back to
    /// `rm -rf` plus a prune when this fails (a worktree whose registration is already
    /// broken); the caller does that fallback, not this method.
    pub fn worktree_remove_force(&self, path: &Path) -> bool {
        self.cmd(&["worktree", "remove", "--force", &path.to_string_lossy()])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    /// `branch -D <name>` with `SPIRA_REF_SANCTIONED=1` set on this one command — the only
    /// site that may set it (the reference-transaction hook's sanctioned path). Returns the
    /// first line of combined output on failure (empty on success); the caller re-checks
    /// `branch_exists` itself exactly as lib.sh does, because `git branch -D` can exit
    /// non-zero yet still have removed the ref (or vice versa with a racing writer).
    pub fn branch_delete_sanctioned(&self, name: &str) -> String {
        let out = spira_config::bounded::bounded("git")
            .arg("-C")
            .arg(self.0)
            .args(["branch", "-D", name])
            .env("SPIRA_REF_SANCTIONED", "1")
            .stdin(Stdio::null())
            .output();
        match out {
            Ok(o) if o.status.success() => String::new(),
            Ok(o) => {
                let mut s = String::from_utf8_lossy(&o.stderr).into_owned();
                if s.trim().is_empty() {
                    s = String::from_utf8_lossy(&o.stdout).into_owned();
                }
                s.lines().next().unwrap_or("").trim().to_string()
            }
            Err(e) => e.to_string(),
        }
    }

    /// The `.lock` file git's `Unable to create '<path>.lock': File exists` names, when it is
    /// inside this repository's git dir (or common dir). Removed when it is at least
    /// `stale_secs` old and no process has it open; otherwise kept, with the reason. A holder
    /// is found by the lock's own open descriptor, not by "some git runs here": on a busy box
    /// a git always runs somewhere in the repo, and that test never lets a dead lock go.
    /// None for a path outside the git dirs, no lock named, or `stale_secs == 0`.
    pub fn recover_stale_lock(&self, err: &str, stale_secs: u64) -> Option<LockVerdict> {
        if stale_secs == 0 {
            return None;
        }
        let lock = spira_config::git_lock::lock_in(err)?;
        let lock = lock
            .parent()
            .and_then(|d| std::fs::canonicalize(d).ok())
            .map(|d| d.join(lock.file_name().unwrap_or_default()))
            .unwrap_or(lock);
        let inside = [
            self.out(&["rev-parse", "--absolute-git-dir"]),
            self.git_common_dir()
                .map(|p| p.to_string_lossy().into_owned()),
        ]
        .into_iter()
        .flatten()
        .any(|d| lock.starts_with(Path::new(d.trim())));
        if !inside {
            return None;
        }
        let age = std::fs::metadata(&lock)
            .ok()?
            .modified()
            .ok()?
            .elapsed()
            .ok()?
            .as_secs();
        if age < stale_secs {
            return Some(LockVerdict::Kept(format!(
                "lock {} kept (age {age}s, under the {stale_secs}s threshold)",
                lock.display()
            )));
        }
        if let Some(pid) = holder_confirmed(&lock) {
            return Some(LockVerdict::Kept(format!(
                "lock {} kept (age {age}s, held by pid {pid})",
                lock.display()
            )));
        }
        if let Err(e) = std::fs::remove_file(&lock) {
            return Some(LockVerdict::Kept(format!(
                "lock {} kept (age {age}s, no holder, but removal failed: {e})",
                lock.display()
            )));
        }
        Some(LockVerdict::Removed(format!(
            "stale {} ({age}s, no holder) removed",
            lock.display()
        )))
    }

    /// `push -q <remote> --delete <branch>`.
    pub fn push_delete(&self, remote: &str, branch: &str) -> bool {
        self.ok(&["push", "-q", remote, "--delete", branch])
    }

    /// `rev-parse --git-common-dir`, absolute (lib.sh resolves a relative answer against
    /// the repo root itself).
    pub fn git_common_dir(&self) -> Option<PathBuf> {
        let s = self
            .out(&["rev-parse", "--git-common-dir"])?
            .trim()
            .to_string();
        if s.is_empty() {
            return None;
        }
        let p = PathBuf::from(&s);
        Some(if p.is_absolute() { p } else { self.0.join(p) })
    }

    /// `worktree prune -n -v`'s STDERR (that command reports on stderr, not stdout; reading
    /// it any other way yields nothing and a guard fed an empty list approves everything).
    pub fn worktree_prune_dry(&self) -> String {
        bounded_for("git", "0")
            .arg("-C")
            .arg(self.0)
            .args(["worktree", "prune", "-n", "-v"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .output()
            .map(|o| String::from_utf8_lossy(&o.stderr).into_owned())
            .unwrap_or_default()
    }

    pub fn worktree_prune(&self) {
        let _ = self.cmd(&["worktree", "prune"]).status();
    }

    pub fn worktree_repair(&self, path: &Path) {
        let _ = bounded_for("git", "0")
            .arg("-C")
            .arg(self.0)
            .args(["worktree", "repair"])
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    /// `status --porcelain`; None on a tree whose status could not be read at all (a
    /// corrupted `.git` file), distinct from `Some("")` (clean) — salvage must fail closed
    /// on the former and no-op on the latter.
    pub fn status_porcelain(&self) -> Option<String> {
        self.out(&["status", "--porcelain"])
    }

    pub fn diff_head(&self) -> Option<String> {
        self.out(&["diff", "HEAD"])
    }

    /// `ls-files --others --exclude-standard -z`, raw NUL-separated bytes (untracked file
    /// names may themselves contain anything but NUL).
    pub fn ls_files_others_nul(&self) -> Vec<u8> {
        self.cmd(&["ls-files", "--others", "--exclude-standard", "-z"])
            .output()
            .map(|o| o.stdout)
            .unwrap_or_default()
    }
}

/// What `recover_stale_lock` did with the lock a failed command named.
pub enum LockVerdict {
    Removed(String),
    Kept(String),
}

/// A holder still there after a few looks: a process forked from the one that made the lock
/// holds its descriptors until it execs, and is not a holder.
fn holder_confirmed(lock: &Path) -> Option<u32> {
    let mut holder = None;
    for _ in 0..5 {
        holder = holder_of(Path::new(system_paths::PROC), lock);
        holder?;
        std::thread::sleep(std::time::Duration::from_millis(40));
    }
    holder
}

/// A pid with `lock` open. A process whose descriptors cannot be read is a holder only if it
/// is a live git (another uid's `sleep` cannot be holding a git lock; its git could; a zombie
/// holds nothing).
fn holder_of(proc_root: &Path, lock: &Path) -> Option<u32> {
    let me = std::process::id();
    for p in std::fs::read_dir(proc_root).ok()?.flatten() {
        let Ok(pid) = p.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid == me {
            continue;
        }
        match std::fs::read_dir(p.path().join("fd")) {
            Ok(fds) => {
                if fds.flatten().any(|fd| {
                    std::fs::read_link(fd.path())
                        .map(|t| t == lock)
                        .unwrap_or(false)
                }) {
                    return Some(pid);
                }
            }
            Err(_) => {
                let comm = std::fs::read_to_string(p.path().join("comm")).unwrap_or_default();
                let exited = std::fs::read(p.path().join("cmdline"))
                    .map(|c| c.is_empty())
                    .unwrap_or(true);
                if comm.trim().starts_with("git") && !exited {
                    return Some(pid);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tvdc6yw)]
    #[test]
    fn holder_of_names_the_pid_with_the_lock_open_and_judges_unreadable_ones_by_being_a_live_git() {
        let t = testkit::TempDir::new("hel-proc");
        let proc = t.path().join("proc");
        let lock = t.path().join("packed-refs.lock");
        let mk = |pid: &str, comm: &str, cmdline: &str, fd_target: Option<&Path>| {
            let d = proc.join(pid);
            std::fs::create_dir_all(d.join("fd")).unwrap();
            std::fs::write(d.join("comm"), comm).unwrap();
            std::fs::write(d.join("cmdline"), cmdline).unwrap();
            if let Some(t) = fd_target {
                std::os::unix::fs::symlink(t, d.join("fd/3")).unwrap();
            }
        };
        mk("10", "sleep\n", "sleep", Some(Path::new("elsewhere")));
        assert_eq!(holder_of(&proc, &lock), None);
        mk("11", "sleep\n", "sleep", Some(&lock));
        assert_eq!(holder_of(&proc, &lock), Some(11));
        std::fs::remove_dir_all(proc.join("11")).unwrap();
        // fd dir unreadable: a path that is a file, not a directory
        let unreadable = |pid: &str, comm: &str, cmdline: &str| {
            let d = proc.join(pid);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("comm"), comm).unwrap();
            std::fs::write(d.join("cmdline"), cmdline).unwrap();
        };
        unreadable("12", "sleep\n", "sleep");
        unreadable("13", "git\n", "");
        assert_eq!(holder_of(&proc, &lock), None);
        unreadable("14", "git\n", "git");
        assert_eq!(holder_of(&proc, &lock), Some(14));
    }
}
