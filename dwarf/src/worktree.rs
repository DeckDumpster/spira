//! One dwarf, one worktree, under the sanctioned root (law-one-dwarf-one-worktree,
//! law-worktrees-in-the-sanctioned-root). The contract, pinned by the tests below:
//!
//! - a tree at the canonical path that belongs to ANOTHER repository (or resolves to
//!   nothing) is moved aside to `<path>.<its repo dir>`, never deleted;
//! - a branch checked out in ANOTHER BEAD's canonical worktree is never adopted: the bead's
//!   recorded `branch:` is reset to `spira/<bead>` and a fresh branch is cut;
//! - this bead's OWN branch checked out at a non-canonical path is moved aside to
//!   `<path>.prior` (HEAD detached so git frees the branch) and re-attached at the canonical
//!   path;
//! - a tree that cannot be moved is refused, with nothing lost.

use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use spira_config::git_lock::{self, Cleared};

use crate::ports::{s, Exec, Git};

/// Arms `work` with the release's git hooks. A worktree whose install failed has no ref guard
/// and no pre-commit fences, so the failure is passed to `say`, naming the worktree and the reason.
pub fn arm_hooks(exec: &dyn Exec, hooks_home: &Path, work: &Path, say: &dyn Fn(&str)) {
    let o = exec.exec(
        "env",
        &s(&[
            &format!("SPIRA_HOME={}", hooks_home.display()),
            "worktree-hooks.sh",
            "install",
            &work.display().to_string(),
        ]),
        None,
        None,
    );
    if o.success() {
        return;
    }
    let why = [&o.stderr, &o.stdout]
        .into_iter()
        .flat_map(|t| t.lines())
        .find(|l| !l.trim().is_empty())
        .unwrap_or("no output");
    say(&format!("HOOKS NOT ARMED in {} — this session has no ref guard and no pre-commit fences: worktree-hooks.sh install exited {}: {why}", work.display(), o.code));
}

/// `worktree_move_aside <work> <suffix>`: `git worktree move`, else a plain rename plus a
/// best-effort `worktree repair`. Err with both failures when the tree could not be moved at all.
pub fn move_aside(git: &dyn Git, work: &Path, suffix: &str, now: i64) -> Result<PathBuf, String> {
    let suffix = if suffix.is_empty() { "aside" } else { suffix };
    let mut aside = PathBuf::from(format!("{}.{suffix}", work.display()));
    if aside.exists() {
        aside = PathBuf::from(format!("{}.{now}", aside.display()));
    }
    let a = aside.display().to_string();
    let w = work.display().to_string();
    let moved = git.git(work, &["worktree", "move", &w, &a]);
    if !moved.success() {
        if let Err(e) = std::fs::rename(work, &aside) {
            return Err(format!(
                "git worktree move exited {}{}; rename to {a}: {e}",
                moved.code,
                err_suffix(&moved.stderr)
            ));
        }
        let _ = git.git(&aside, &["worktree", "repair", &a]);
    }
    Ok(aside)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Evict {
    /// Nothing at the path, or the tree is this repository's (rc 1).
    Kept,
    /// Moved aside to this path (rc 0).
    Moved(PathBuf),
    /// Belongs elsewhere and could not be moved (rc 2).
    Refused(String),
}

/// `worktree_evict_foreign <work> <repo>`.
pub fn evict_foreign(git: &dyn Git, work: &Path, repo: &Path, now: i64) -> Evict {
    if !work.join(".git").exists() {
        return Evict::Kept;
    }
    let want = git.git(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    );
    let want = if want.success() {
        want.text()
    } else {
        return Evict::Kept;
    };
    if want.is_empty() {
        return Evict::Kept;
    }
    let have = git.git(
        work,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    );
    let have = if have.success() {
        have.text()
    } else {
        String::new()
    };
    if have == want {
        return Evict::Kept;
    }
    // basename "$(dirname "$have")" — for an empty `have` that is ".", as in bash.
    let other = if have.is_empty() {
        ".".to_string()
    } else {
        Path::new(&have)
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| ".".into())
    };
    match move_aside(
        git,
        work,
        if other.is_empty() { "foreign" } else { &other },
        now,
    ) {
        Ok(p) => Evict::Moved(p),
        Err(why) => Evict::Refused(why),
    }
}

/// What setting up the worktree did besides git itself: log lines, bead notes, and a
/// corrected branch to record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    Log(String),
    Note(String),
    SetBranch(String),
}

pub struct Ensure<'a> {
    pub git: &'a dyn Git,
    pub repo: &'a Path,
    pub work: &'a Path,
    pub bead_id: &'a str,
    /// `$SPIRA_RUN/worktree/` — the canonical root, to recognise another bead's tree.
    pub root: &'a Path,
    pub base: &'a str,
    pub base_fq: &'a str,
    pub rune: &'a str,
    pub now: i64,
}

fn err_suffix(e: &str) -> String {
    let e = e.trim_end_matches('\n');
    if e.is_empty() {
        String::new()
    } else {
        format!(": {e}")
    }
}

/// Whether `dir` holds any file or link at any depth. A directory of nothing but directories is
/// what a process that outlived its worktree leaves behind, and `git worktree add` refuses it.
fn holds_a_file(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return dir.symlink_metadata().is_ok();
    };
    rd.flatten().any(|e| match e.file_type() {
        Ok(t) if t.is_dir() => holds_a_file(&e.path()),
        _ => true,
    })
}

/// Removes `lock` if it is at least `SPIRA_GIT_LOCK_STALE_SECS` old. Ok is its age and that
/// bound, in seconds; Err says why the lock is still there.
fn remove_stale(lock: &Path, now: i64) -> Result<(u64, u64), String> {
    let path = lock.display();
    let left = |why: String| format!("lock {path} left in place: {why}");
    let bound =
        spira_config::process::cfg_parse::<u64>("SPIRA_GIT_LOCK_STALE_SECS").map_err(left)?;
    if bound == 0 {
        return Err(left(
            "SPIRA_GIT_LOCK_STALE_SECS is 0, recovery is off".into(),
        ));
    }
    let now = UNIX_EPOCH + Duration::from_secs(now.max(0) as u64);
    match git_lock::clear_if_stale(lock, Duration::from_secs(bound), now) {
        Ok(Cleared::Removed { age }) => Ok((age.as_secs(), bound)),
        Ok(Cleared::Young { age }) => Err(left(format!(
            "it is {}s old, under the {bound}s bound (SPIRA_GIT_LOCK_STALE_SECS)",
            age.as_secs()
        ))),
        Ok(Cleared::Gone) => Err(format!("lock {path} was already gone when looked at")),
        Err(why) => Err(format!("could not remove the stale lock {path}: {why}")),
    }
}

/// What `ensure` has done so far. An Err drops the acts, so it repeats `removed` in its text.
#[derive(Default)]
struct Done {
    acts: Vec<Act>,
    removed: Vec<String>,
}

/// `git worktree add`, run once more only after removing a dead writer's lock that git named.
/// Err is git's stderr as an error suffix, with why the lock is still there.
fn add_worktree(e: &Ensure, args: &[&str], done: &mut Done) -> Result<(), String> {
    let o = e.git.git(e.repo, args);
    if o.success() {
        return Ok(());
    }
    let failed = err_suffix(&o.stderr);
    let Some(lock) = git_lock::lock_in(&o.stderr) else {
        return Err(failed);
    };
    let (age, bound) = remove_stale(&lock, e.now).map_err(|why| format!("{failed}; {why}"))?;
    let removed = format!(
        "removed the stale git lock {}, {age}s old (SPIRA_GIT_LOCK_STALE_SECS is {bound}s)",
        lock.display()
    );
    done.acts.push(Act::Log(format!(
        "{}: {}: {removed} — adding the worktree again",
        e.rune, e.bead_id
    )));
    done.acts.push(Act::Note(format!(
        "Cleared by dwarf: {removed}, so that the worktree could be added."
    )));
    done.removed.push(removed);
    let again = e.git.git(e.repo, args);
    if again.success() {
        return Ok(());
    }
    Err(err_suffix(&again.stderr))
}

/// The worktree for this bead, cut or re-attached. `branch` may be corrected. `prune` is
/// spira_prune_worktrees (lib.sh), run before any `worktree add`. Err is dwarf.sh's `die`.
pub fn ensure(e: &Ensure, branch: &mut String, prune: &dyn Fn()) -> Result<Vec<Act>, String> {
    let mut done = Done::default();
    match attach(e, branch, prune, &mut done) {
        Ok(()) => Ok(done.acts),
        Err(why) => Err(done
            .removed
            .iter()
            .fold(why, |why, removed| format!("{why}; dwarf had {removed}"))),
    }
}

fn attach(
    e: &Ensure,
    branch: &mut String,
    prune: &dyn Fn(),
    done: &mut Done,
) -> Result<(), String> {
    let work = e.work.display().to_string();
    if e.work.join(".git").is_dir() || e.work.join(".git").is_file() {
        return Ok(());
    }
    if let Some(p) = e.work.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    if !holds_a_file(e.work) {
        let _ = std::fs::remove_dir_all(e.work);
    }
    prune();
    let has = |b: &str| {
        e.git
            .git(
                e.repo,
                &["show-ref", "--verify", "-q", &format!("refs/heads/{b}")],
            )
            .success()
    };
    if !has(branch) {
        add_worktree(
            e,
            &["worktree", "add", "-q", "-b", branch, &work, e.base_fq],
            done,
        )
        .map_err(|why| format!("could not create a worktree at {work} from {}{why}", e.base))?;
        return Ok(());
    }
    let Err(wt_err) = add_worktree(e, &["worktree", "add", "-q", &work, branch], done) else {
        return Ok(());
    };
    let held = holder(e.git, e.repo, branch);
    let root = format!("{}/", e.root.display().to_string().trim_end_matches('/'));
    let held_id = held
        .as_deref()
        .and_then(|h| h.strip_prefix(&root))
        .map(|s| s.to_string())
        .unwrap_or_default();
    let Some(held) = held.filter(|h| Path::new(h).is_dir()) else {
        return Err(format!(
            "could not attach a worktree at {work} to existing branch {branch}{wt_err}"
        ));
    };
    if !held_id.is_empty() && held_id != e.bead_id {
        // A mislabeled branch: (bd create --parent copies it to every child), not a resume.
        done.acts.push(Act::Log(format!(
            "{}: {}: recorded branch {branch} is checked out at {held}, which belongs to {held_id}, not {} — a mislabeled branch:, not a resume; taking a fresh branch instead of dying",
            e.rune, e.bead_id, e.bead_id
        )));
        done.acts.push(Act::Note(format!(
            "Corrected by dwarf: this bead's recorded branch: label named {branch}, which belongs to {held_id}, not {}. Reset to spira/{} and started fresh.",
            e.bead_id, e.bead_id
        )));
        *branch = format!("spira/{}", e.bead_id);
        done.acts.push(Act::SetBranch(branch.clone()));
        if has(branch) {
            add_worktree(e, &["worktree", "add", "-q", &work, branch], done).map_err(
                |why| format!("could not attach a worktree at {work} to this bead's own branch {branch} after correcting a mislabeled branch{why}"),
            )?;
        } else {
            add_worktree(
                e,
                &["worktree", "add", "-q", "-b", branch, &work, e.base_fq],
                done,
            )
            .map_err(|why| format!("could not create a worktree at {work} from {} after correcting a mislabeled branch{why}", e.base))?;
        }
        return Ok(());
    }
    // This bead's own branch under a previous path: move it aside, never delete.
    let aside = move_aside(e.git, Path::new(&held), "prior", e.now).map_err(|why| {
        format!("{branch} is checked out at {held} and could not be moved aside: {why}")
    })?;
    // The move relocates the directory, it does not free the branch: detach its HEAD.
    let _ = e.git.git(&aside, &["checkout", "-q", "--detach"]);
    done.acts.push(Act::Log(format!(
        "{}: {} — {branch} was checked out at {held} (a previous path); moved aside to {}, cutting {work} fresh",
        e.rune,
        e.bead_id,
        aside.display()
    )));
    done.acts.push(Act::Note(format!(
        "Moved aside by dwarf: a stale worktree at {held} held this bead's own branch {branch} under a previous path. Preserved at {} — nothing deleted — and a fresh worktree cut at {work}.",
        aside.display()
    )));
    add_worktree(e, &["worktree", "add", "-q", &work, branch], done).map_err(|why| {
        format!("could not attach a worktree at {work} to existing branch {branch} after moving aside {held}{why}")
    })?;
    Ok(())
}

/// The worktree path holding `refs/heads/<branch>`, per `git worktree list --porcelain`.
pub fn holder(git: &dyn Git, repo: &Path, branch: &str) -> Option<String> {
    let o = git.git(repo, &["worktree", "list", "--porcelain"]);
    let want = format!("refs/heads/{branch}");
    let mut cur = String::new();
    for l in o.stdout.lines() {
        if let Some(w) = l.strip_prefix("worktree ") {
            cur = w.to_string();
        } else if let Some(b) = l.strip_prefix("branch ") {
            if b == want {
                return Some(cur);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::util::Out;
    use std::sync::Mutex;

    struct Installer(Out, Mutex<Vec<Vec<String>>>);
    impl Exec for Installer {
        fn exec(&self, prog: &str, args: &[String], _: Option<Vec<u8>>, _: Option<&Path>) -> Out {
            self.1.lock().unwrap().push(
                std::iter::once(prog.to_string())
                    .chain(args.iter().cloned())
                    .collect(),
            );
            Out {
                code: self.0.code,
                stdout: self.0.stdout.clone(),
                stderr: self.0.stderr.clone(),
            }
        }
    }

    fn said(exec: &Installer, home: &str, work: &str) -> Vec<String> {
        let lines = Mutex::new(Vec::new());
        arm_hooks(exec, Path::new(home), Path::new(work), &|m| {
            lines.lock().unwrap().push(m.to_string())
        });
        lines.into_inner().unwrap()
    }

    struct RefusesMove;
    impl Git for RefusesMove {
        fn git(&self, _: &Path, _: &[&str]) -> crate::util::Out {
            crate::util::Out::fail(128, "fatal: move refused\nhint: second line")
        }
    }

    #[test_id(t8in1so)]
    #[test]
    fn a_tree_that_cannot_be_moved_aside_reports_both_failures_whole() {
        let t = testkit::TempDir::new("dwarf-move-refused");
        let why = move_aside(&RefusesMove, &t.path().join("absent"), "prior", 0).unwrap_err();
        assert!(
            why.contains("fatal: move refused\nhint: second line"),
            "{why}"
        );
        assert!(why.contains("rename to"), "{why}");
    }

    // covers: UC-safety-fences-21
    #[test_id(td0nalm)]
    #[test]
    fn a_failed_hook_install_is_said_aloud_with_the_worktree_and_the_reason_and_a_good_one_is_silent(
    ) {
        let ok = Installer(Out::ok("worktree-hooks: armed"), Mutex::default());
        assert!(said(&ok, "rel/spira", "run/worktree/sp-a").is_empty());
        assert_eq!(
            ok.1.lock().unwrap()[0],
            [
                "env",
                "SPIRA_HOME=rel/spira",
                "worktree-hooks.sh",
                "install",
                "run/worktree/sp-a"
            ]
        );
        let bad = Installer(
            Out::fail(1, "worktree-hooks: no hooks directory at rel/spira/hooks\n"),
            Mutex::default(),
        );
        let said_bad = said(&bad, "rel/spira", "run/worktree/sp-a");
        assert_eq!(said_bad.len(), 1);
        for want in [
            "HOOKS NOT ARMED in run/worktree/sp-a",
            "exited 1",
            "no hooks directory at rel/spira/hooks",
        ] {
            assert!(said_bad[0].contains(want), "{want}: {said_bad:?}");
        }
        assert!(
            said(&Installer(Out::fail(127, ""), Mutex::default()), "r", "w")[0]
                .contains("exited 127")
        );
    }

    type Answer = Box<dyn Fn(&Path, &[&str], usize) -> Out + Send + Sync>;

    /// Answers each git call from a script and records every call, in order. The script is
    /// told how many calls of the same verb came before.
    struct Scripted {
        calls: Mutex<Vec<Vec<String>>>,
        answer: Answer,
    }
    impl Scripted {
        fn new(answer: impl Fn(&Path, &[&str], usize) -> Out + Send + Sync + 'static) -> Self {
            Scripted {
                calls: Mutex::default(),
                answer: Box::new(answer),
            }
        }
        fn called(&self, verb: &[&str]) -> Vec<Vec<String>> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|c| {
                    c.iter()
                        .map(String::as_str)
                        .take(verb.len())
                        .eq(verb.iter().copied())
                })
                .cloned()
                .collect()
        }
    }
    impl Git for Scripted {
        fn git(&self, dir: &Path, args: &[&str]) -> Out {
            let n = self.called(args.get(..2).unwrap_or(args)).len();
            self.calls
                .lock()
                .unwrap()
                .push(args.iter().map(|a| a.to_string()).collect());
            (self.answer)(dir, args, n)
        }
    }

    fn ensure_args<'a>(
        git: &'a dyn Git,
        repo: &'a Path,
        work: &'a Path,
        root: &'a Path,
        bead: &'a str,
    ) -> Ensure<'a> {
        Ensure {
            git,
            repo,
            work,
            bead_id: bead,
            root,
            base: "main",
            base_fq: "origin/main",
            rune: "builder",
            now: 1000,
        }
    }

    // covers: UC-dwarf-execution-01
    #[test_id(tlw6ljb)]
    #[test]
    fn a_new_bead_gets_a_worktree_cut_from_the_fetched_remote_base_not_the_local_branch() {
        let t = testkit::TempDir::new("dwarf-wt-fresh");
        let git = Scripted::new(|_, a, _| {
            if a[0] == "show-ref" {
                Out::fail(1, "")
            } else {
                Out::ok("")
            }
        });
        let (repo, work, root) = (
            t.join("repo"),
            t.join("run/worktree/sp-a"),
            t.join("run/worktree"),
        );
        let mut branch = "spira/sp-a".to_string();
        ensure(
            &ensure_args(&git, &repo, &work, &root, "sp-a"),
            &mut branch,
            &|| {},
        )
        .unwrap();
        let add = git.called(&["worktree", "add"]);
        assert_eq!(add.len(), 1);
        assert_eq!(
            add[0],
            [
                "worktree",
                "add",
                "-q",
                "-b",
                "spira/sp-a",
                &work.display().to_string(),
                "origin/main"
            ]
        );
    }

    /// git's refusal to add a worktree where the path already exists and is not empty.
    fn refusing_an_occupied_path() -> Scripted {
        Scripted::new(|_, a, _| match a {
            ["show-ref", ..] => Out::ok(""),
            ["worktree", "add", "-q", path, _]
                if std::fs::read_dir(path).is_ok_and(|mut d| d.next().is_some()) =>
            {
                Out::fail(128, format!("fatal: '{path}' already exists"))
            }
            ["worktree", "list", ..] => Out::ok(""),
            _ => Out::ok(""),
        })
    }

    #[test_id(tf43tqu)]
    #[test]
    fn a_worktree_path_holding_only_empty_directories_is_cut_afresh() {
        let t = testkit::TempDir::new("dwarf-wt-hollow");
        let (repo, work, root) = (
            t.join("repo"),
            t.join("run/worktree/sp-a"),
            t.join("run/worktree"),
        );
        std::fs::create_dir_all(work.join(".runtime/session-tmp-1/tenv")).unwrap();
        let git = refusing_an_occupied_path();
        let mut branch = "spira/sp-a".to_string();
        ensure(
            &ensure_args(&git, &repo, &work, &root, "sp-a"),
            &mut branch,
            &|| {},
        )
        .unwrap();
        assert_eq!(git.called(&["worktree", "add"]).len(), 1);
        assert!(
            !work.exists(),
            "the hollow directory was cleared before git cut the worktree"
        );
    }

    #[test_id(t2vwv9b)]
    #[test]
    fn a_worktree_path_holding_a_file_is_never_cleared() {
        let t = testkit::TempDir::new("dwarf-wt-held");
        let (repo, work, root) = (
            t.join("repo"),
            t.join("run/worktree/sp-a"),
            t.join("run/worktree"),
        );
        std::fs::create_dir_all(work.join(".runtime/session-tmp-1")).unwrap();
        std::fs::write(work.join(".runtime/session-tmp-1/scratch"), "x").unwrap();
        let git = refusing_an_occupied_path();
        let mut branch = "spira/sp-a".to_string();
        assert!(ensure(
            &ensure_args(&git, &repo, &work, &root, "sp-a"),
            &mut branch,
            &|| {}
        )
        .is_err());
        assert!(work.join(".runtime/session-tmp-1/scratch").is_file());
    }

    fn foreign_git(work: &Path) -> Scripted {
        let w = work.to_path_buf();
        Scripted::new(move |dir, a, _| match a {
            ["rev-parse", ..] if dir == w => Out::ok("x/otherrepo/.git\n"),
            ["rev-parse", ..] => Out::ok("x/thisrepo/.git\n"),
            _ => Out::fail(1, "cannot move"),
        })
    }

    // covers: UC-dwarf-execution-01
    #[test_id(tkusswj)]
    #[test]
    fn a_tree_of_another_repository_at_the_worktree_path_is_moved_aside_with_its_contents() {
        let t = testkit::TempDir::new("dwarf-wt-foreign");
        let work = t.join("worktree/sp-a");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join(".git"), "gitdir: elsewhere\n").unwrap();
        std::fs::write(work.join("precious"), "unsaved").unwrap();
        let git = foreign_git(&work);
        let aside = t.join("worktree/sp-a.otherrepo");
        assert_eq!(
            evict_foreign(&git, &work, &t.join("repo"), 7),
            Evict::Moved(aside.clone())
        );
        assert!(
            !work.exists(),
            "the foreign tree no longer occupies the path"
        );
        assert_eq!(
            std::fs::read_to_string(aside.join("precious")).unwrap(),
            "unsaved",
            "moved, never removed"
        );
        assert!(
            git.called(&["worktree", "remove"]).is_empty() && git.called(&["clean"]).is_empty()
        );
    }

    // covers: UC-dwarf-execution-01
    #[test_id(tzn999d)]
    #[test]
    fn this_repositorys_own_tree_at_the_path_is_left_alone() {
        let t = testkit::TempDir::new("dwarf-wt-own");
        let work = t.join("worktree/sp-a");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join(".git"), "gitdir: x\n").unwrap();
        let git = Scripted::new(|_, _, _| Out::ok("x/thisrepo/.git\n"));
        assert_eq!(evict_foreign(&git, &work, &t.join("repo"), 7), Evict::Kept);
        assert!(git.called(&["worktree", "move"]).is_empty());
        assert!(work.join(".git").exists());
    }

    // covers: UC-dwarf-execution-01
    #[test_id(tjxi9k6)]
    #[test]
    fn a_bead_whose_own_branch_sits_at_an_old_path_has_that_tree_moved_aside_and_the_branch_reattached(
    ) {
        let t = testkit::TempDir::new("dwarf-wt-prior");
        let (repo, root) = (t.join("repo"), t.join("run/worktree"));
        let work = root.join("sp-a");
        let old = t.join("elsewhere/sp-a");
        std::fs::create_dir_all(&old).unwrap();
        let porcelain = format!("worktree {}\nbranch refs/heads/spira/sp-a\n", old.display());
        let git = Scripted::new(move |_, a, n| match (a[0], a.get(1).copied()) {
            ("worktree", Some("add")) if n == 0 => Out::fail(128, "already checked out"),
            ("worktree", Some("list")) => Out::ok(porcelain.clone()),
            _ => Out::ok(""),
        });
        let mut branch = "spira/sp-a".to_string();
        let acts = ensure(
            &ensure_args(&git, &repo, &work, &root, "sp-a"),
            &mut branch,
            &|| {},
        )
        .unwrap();
        let aside = format!("{}.prior", old.display());
        assert_eq!(
            git.called(&["worktree", "move"])[0][2..],
            [old.display().to_string(), aside.clone()]
        );
        assert_eq!(
            git.called(&["checkout"]).len(),
            1,
            "the moved tree's HEAD is detached so the branch is free"
        );
        assert_eq!(
            git.called(&["worktree", "add"]).len(),
            2,
            "the branch is attached again at the canonical path"
        );
        assert!(git.called(&["worktree", "remove"]).is_empty());
        assert!(acts.iter().any(
            |a| matches!(a, Act::Note(n) if n.contains("nothing deleted") && n.contains(&aside))
        ));
        assert_eq!(branch, "spira/sp-a");
    }

    // covers: UC-dwarf-execution-01
    #[test_id(thgvy96)]
    #[test]
    fn a_branch_checked_out_in_another_beads_worktree_is_never_adopted() {
        let t = testkit::TempDir::new("dwarf-wt-collision");
        let (repo, root) = (t.join("repo"), t.join("run/worktree"));
        let work = root.join("sp-b");
        let other = root.join("sp-a");
        std::fs::create_dir_all(&other).unwrap();
        let porcelain = format!(
            "worktree {}\nbranch refs/heads/spira/sp-a\n",
            other.display()
        );
        let git = Scripted::new(move |_, a, _| match (a[0], a.get(1).copied()) {
            ("show-ref", _) if a.last() == Some(&"refs/heads/spira/sp-a") => Out::ok(""),
            ("show-ref", _) => Out::fail(1, ""),
            ("worktree", Some("add")) if !a.contains(&"-b") => {
                Out::fail(128, "already checked out")
            }
            ("worktree", Some("list")) => Out::ok(porcelain.clone()),
            _ => Out::ok(""),
        });
        let mut branch = "spira/sp-a".to_string();
        let acts = ensure(
            &ensure_args(&git, &repo, &work, &root, "sp-b"),
            &mut branch,
            &|| {},
        )
        .unwrap();
        assert_eq!(branch, "spira/sp-b");
        assert!(acts.contains(&Act::SetBranch("spira/sp-b".into())));
        assert!(
            git.called(&["worktree", "move"]).is_empty(),
            "the other bead's tree is untouched"
        );
        assert_eq!(
            git.called(&["worktree", "add", "-q", "-b", "spira/sp-b"])
                .len(),
            1,
            "a fresh branch is cut from the base"
        );
    }

    /// A real lock file `age` seconds older than `ensure_args`' clock, and git's own words
    /// for refusing on it.
    fn a_lock(tag: &str, age: u64) -> (testkit::TempDir, PathBuf, String) {
        let t = testkit::TempDir::new(tag);
        let lock = t.join("repo/.git/refs/heads/spira/sp-a.lock");
        std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
        std::fs::File::create(&lock)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000 - age))
            .unwrap();
        let refusal = format!(
            "error: update_ref failed for ref 'HEAD': cannot lock ref 'HEAD': Unable to create '{}': File exists.\n",
            lock.display()
        );
        (t, lock, refusal)
    }

    fn configured_with(t: &testkit::TempDir, bound: &str) -> testkit::EnvGuard {
        let home = spira_config::process::fixture_home();
        let toml =
            spira_config::process::fixture_toml(t.path(), &[("SPIRA_GIT_LOCK_STALE_SECS", bound)]);
        testkit::env(&[
            (spira_config::process::TOML_ENV, toml.to_str()),
            ("SPIRA_HOME", home.to_str()),
        ])
    }

    /// The first `worktree add` is refused on the lock.
    fn locked(
        tag: &str,
        age: u64,
        bound: &str,
        branch_exists: bool,
    ) -> (testkit::TempDir, PathBuf, Scripted, testkit::EnvGuard) {
        let (t, lock, refusal) = a_lock(tag, age);
        let git = Scripted::new(move |_, a, n| match (a[0], a.get(1).copied()) {
            ("show-ref", _) if !branch_exists => Out::fail(1, ""),
            ("worktree", Some("add")) if n == 0 => Out::fail(128, refusal.clone()),
            _ => Out::ok(""),
        });
        let env = configured_with(&t, bound);
        (t, lock, git, env)
    }

    fn ensure_for(t: &testkit::TempDir, git: &Scripted, bead: &str) -> Result<Vec<Act>, String> {
        let (repo, root) = (t.join("repo"), t.join("run/worktree"));
        let work = root.join(bead);
        let mut branch = "spira/sp-a".to_string();
        spira_config::process::with_fresh(|| {
            ensure(
                &ensure_args(git, &repo, &work, &root, bead),
                &mut branch,
                &|| {},
            )
        })
        .unwrap()
    }

    fn ensure_sp_a(t: &testkit::TempDir, git: &Scripted) -> Result<Vec<Act>, String> {
        ensure_for(t, git, "sp-a")
    }

    /// `spira/sp-a` is checked out at `held`, so the first add is refused; the second, on the
    /// path `ensure` takes from there, is refused on the lock. Later adds succeed.
    fn assert_lock_cleared_after_the_holder(
        tag: &str,
        held: &str,
        bead: &str,
        own_branch_exists: bool,
    ) {
        let (t, lock, refusal) = a_lock(tag, 900);
        let held = t.join(held);
        std::fs::create_dir_all(&held).unwrap();
        let porcelain = format!(
            "worktree {}\nbranch refs/heads/spira/sp-a\n",
            held.display()
        );
        let git = Scripted::new(move |_, a, n| match (a[0], a.get(1).copied()) {
            ("show-ref", _) if a.last() != Some(&"refs/heads/spira/sp-a") && !own_branch_exists => {
                Out::fail(1, "")
            }
            ("worktree", Some("add")) if n == 0 => Out::fail(128, "already checked out"),
            ("worktree", Some("add")) if n == 1 => Out::fail(128, refusal.clone()),
            ("worktree", Some("list")) => Out::ok(porcelain.clone()),
            _ => Out::ok(""),
        });
        let _env = configured_with(&t, "300");
        let acts = ensure_for(&t, &git, bead).unwrap();
        assert!(!lock.exists());
        let add = git.called(&["worktree", "add"]);
        assert_eq!(add.len(), 3);
        assert_eq!(add[1], add[2], "the same add runs again");
        let path = lock.display().to_string();
        assert!(acts
            .iter()
            .any(|a| matches!(a, Act::Note(n) if n.contains(&path))));
    }

    fn assert_cleared_and_added_again(acts: Result<Vec<Act>, String>, lock: &Path, git: &Scripted) {
        let acts = acts.unwrap();
        assert!(!lock.exists());
        let add = git.called(&["worktree", "add"]);
        assert_eq!(add.len(), 2);
        assert_eq!(add[0], add[1], "the same add runs again");
        let path = lock.display().to_string();
        for said in [
            acts.iter().find_map(|a| match a {
                Act::Note(n) => Some(n),
                _ => None,
            }),
            acts.iter().find_map(|a| match a {
                Act::Log(l) => Some(l),
                _ => None,
            }),
        ] {
            let said = said.expect("a note and a log line");
            assert!(said.contains(&path) && said.contains("900s"), "{said}");
        }
    }

    #[test_id(tbu0msh)]
    #[test]
    fn a_dead_writers_ref_lock_is_removed_and_the_existing_branch_attached() {
        let (t, lock, git, _env) = locked("dwarf-lock-attach", 900, "300", true);
        assert_cleared_and_added_again(ensure_sp_a(&t, &git), &lock, &git);
    }

    #[test_id(t9zvh43)]
    #[test]
    fn a_dead_writers_ref_lock_is_removed_and_a_fresh_branch_cut() {
        let (t, lock, git, _env) = locked("dwarf-lock-cut", 900, "300", false);
        assert_cleared_and_added_again(ensure_sp_a(&t, &git), &lock, &git);
    }

    #[test_id(t9nmql4)]
    #[test]
    fn a_young_ref_lock_stays_and_the_death_names_it_its_age_and_the_bound() {
        let (t, lock, git, _env) = locked("dwarf-lock-young", 100, "300", true);
        let why = ensure_sp_a(&t, &git).unwrap_err();
        for want in [&lock.display().to_string(), "100s old", "300s bound"] {
            assert!(why.contains(want), "{want}: {why}");
        }
        assert!(lock.exists());
        assert_eq!(git.called(&["worktree", "add"]).len(), 1);
    }

    #[test_id(t4z6w6b)]
    #[test]
    fn a_bound_of_zero_turns_lock_recovery_off() {
        let (t, lock, git, _env) = locked("dwarf-lock-off", 900, "0", true);
        let why = ensure_sp_a(&t, &git).unwrap_err();
        assert!(why.contains("recovery is off"), "{why}");
        assert!(lock.exists());
        assert_eq!(git.called(&["worktree", "add"]).len(), 1);
    }

    #[test_id(thgl2tk)]
    #[test]
    fn a_lock_met_attaching_this_beads_own_branch_after_a_mislabeled_one_is_cleared() {
        assert_lock_cleared_after_the_holder("dwarf-lock-own", "run/worktree/sp-a", "sp-b", true);
    }

    #[test_id(t5x6e4h)]
    #[test]
    fn a_lock_met_cutting_a_fresh_branch_after_a_mislabeled_one_is_cleared() {
        assert_lock_cleared_after_the_holder(
            "dwarf-lock-recut",
            "run/worktree/sp-a",
            "sp-b",
            false,
        );
    }

    #[test_id(tfir1kq)]
    #[test]
    fn a_lock_met_reattaching_after_a_previous_tree_was_moved_aside_is_cleared() {
        assert_lock_cleared_after_the_holder("dwarf-lock-moved", "elsewhere/sp-a", "sp-a", true);
    }

    #[test_id(tl23sge)]
    #[test]
    fn a_retry_that_fails_too_dies_saying_what_was_removed_and_is_not_tried_again() {
        let (t, lock, refusal) = a_lock("dwarf-lock-retry", 900);
        let git = Scripted::new(move |_, a, n| match (a[0], a.get(1).copied()) {
            ("worktree", Some("add")) if n == 0 => Out::fail(128, refusal.clone()),
            ("worktree", Some("add")) => Out::fail(128, "fatal: disk full"),
            _ => Out::ok(""),
        });
        let _env = configured_with(&t, "300");
        let why = ensure_sp_a(&t, &git).unwrap_err();
        let removed = format!("removed the stale git lock {}", lock.display());
        assert!(
            why.contains("fatal: disk full") && why.contains(&removed),
            "{why}"
        );
        assert_eq!(git.called(&["worktree", "add"]).len(), 2);
    }

    #[test_id(tjo50g5)]
    #[test]
    fn a_death_later_on_the_holder_path_still_says_what_was_removed() {
        let (t, lock, refusal) = a_lock("dwarf-lock-later", 900);
        let held = t.join("run/worktree/sp-a");
        std::fs::create_dir_all(&held).unwrap();
        let porcelain = format!(
            "worktree {}\nbranch refs/heads/spira/sp-a\n",
            held.display()
        );
        let git = Scripted::new(move |_, a, n| match (a[0], a.get(1).copied()) {
            ("worktree", Some("add")) if n == 0 => Out::fail(128, refusal.clone()),
            ("worktree", Some("add")) => Out::fail(128, "already checked out"),
            ("worktree", Some("list")) => Out::ok(porcelain.clone()),
            _ => Out::ok(""),
        });
        let _env = configured_with(&t, "300");
        let why = ensure_for(&t, &git, "sp-b").unwrap_err();
        assert!(why.contains(&lock.display().to_string()), "{why}");
    }

    #[test_id(ti9nvsk)]
    #[test]
    fn a_bound_that_cannot_be_read_leaves_the_lock_and_the_death_says_so() {
        let (t, lock, refusal) = a_lock("dwarf-lock-unresolved", 900);
        let git = Scripted::new(move |_, a, _| match (a[0], a.get(1).copied()) {
            ("worktree", Some("add")) => Out::fail(128, refusal.clone()),
            _ => Out::ok(""),
        });
        let home = spira_config::process::fixture_home();
        let _env = testkit::env(&[
            (
                spira_config::process::TOML_ENV,
                t.join("absent.toml").to_str(),
            ),
            ("SPIRA_HOME", home.to_str()),
        ]);
        let (repo, root) = (t.join("repo"), t.join("run/worktree"));
        let work = root.join("sp-a");
        let mut branch = "spira/sp-a".to_string();
        let why = ensure(
            &ensure_args(&git, &repo, &work, &root, "sp-a"),
            &mut branch,
            &|| {},
        )
        .unwrap_err();
        assert!(
            why.contains("left in place") && why.contains("absent.toml"),
            "{why}"
        );
        assert!(lock.exists());
        assert_eq!(git.called(&["worktree", "add"]).len(), 1);
    }
}
