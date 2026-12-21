//! What the sweep asks of the world (DESIGN.md §3): lib.sh's chokepoints, bd, the forge and
//! the lifecycle machine. git is not here — the sweep reads refs itself (git.rs), because
//! every git question it asks is local and read-only, and a test drives it against a real
//! repository rather than a model of one.

use std::path::{Path, PathBuf};

use serde_json::Value;

/// One repository the harness manages (read once, from the context seam).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    pub name: String,
    /// None: no path is configured for it.
    pub root: Option<PathBuf>,
    /// Land mode queue.forge: the forge retires its branches. queue.local is not.
    pub forge_queued: bool,
}

/// A repository's land ref, its land refs (the base plus any local landing ref), and the
/// base's own remote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Base {
    pub landref: String,
    pub landrefs: Vec<String>,
    pub remote: Option<String>,
}

/// The outcome of `send`: the mid-send recheck, then spira_reap_landed_branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sent {
    /// Somebody may be home (the witness's reason).
    Held(String),
    /// Worktree, branch, remote branch and branch: label are gone.
    Done,
    /// The branch is CERTIFIED/BATCHED — waiting for its verdict.
    Queued,
    /// Refused or failed; SPIRA_REAP_ERR.
    Failed(String),
}

/// A `gh pr view` that did not answer: gh's exit code (none when it never ran) and its stderr.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrFailure {
    pub code: Option<i32>,
    pub stderr: String,
}

impl std::fmt::Display for PrFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.code {
            Some(c) => write!(f, "gh exit {c}: {}", self.stderr),
            None => write!(f, "gh did not run: {}", self.stderr),
        }
    }
}

/// What the forge said of a branch's pull request: the merged head (none for "no PR" and "no
/// merged PR" alike), or that it could not be asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrView {
    Answered(Option<String>),
    Failed(PrFailure),
}

pub trait World {
    /// spira_landref and friends for one checkout; None when the land ref does not resolve.
    fn base(&self, root: &Path) -> Option<Base>;
    /// Read the records of `ids` once, so `bead` and `witness` answer from them for the rest of
    /// the pass. Mutations still recheck live (`send`). `Err` carries the store's own text; on
    /// `Err` nothing is cached.
    fn prefetch(&self, ids: &[String]) -> Result<(), String> {
        let _ = ids;
        Ok(())
    }
    /// spira_holder_witnesses: Some(why) when somebody may be home.
    fn witness(&self, id: &str) -> Option<String>;
    /// The bead's bd record (`bdjson show`'s first row); None when bd has none (or failed).
    fn bead(&self, id: &str) -> Option<Value>;
    /// The mid-send recheck and the verified deletion (spira_reap_landed_branch).
    fn send(&self, id: &str, br: &str, repo: &Path, why: &str, caller: &str) -> Sent;
    /// Record the landing as a `ContentOnBase` bead event, if the row still has one to record.
    fn close_on_land(&self, id: &str, sha: &str);
    /// spira_destroy_worktree; Ok(()) when removed (or nothing to remove), Err(why) when refused or failed.
    fn destroy_worktree(&self, id: &str, w: &Path, repo: &Path, why: &str) -> Result<(), String>;
    /// spira_prune_worktrees.
    fn prune(&self, repo: &Path);
    /// The lifecycle row says the builder has handed the bead on (SUBMITTED or later — what bd
    /// `closed` used to mean). An unreadable record or a missing row is not past the builder.
    fn lc_past_builder(&self, id: &str) -> bool;
    /// `spira-lc state <id>` reads LANDED: the lifecycle record says the bead landed. An
    /// unreadable record or a missing row is not LANDED (cannot prove it landed).
    fn lc_landed(&self, id: &str) -> bool;
    /// The lifecycle row is terminal (LANDED, SUPERSEDED, DROPPED, DONE): it takes no further
    /// event. An unreadable record or a missing row is not terminal.
    fn lc_terminal(&self, id: &str) -> bool;
    /// The lifecycle row's state, for a log line.
    fn lc_state(&self, id: &str) -> Option<String> {
        let _ = id;
        None
    }
    /// The live row holds an ask, so no landing can be recorded on it yet.
    fn lc_asking(&self, id: &str) -> bool;
    /// `spira-lc content-on-base <id> <proof> hel`.
    fn content_on_base(&self, id: &str, proof: &str);
    /// The merged PR's head for `br`, if a PR for it is MERGED (`gh pr view`).
    fn pr_merged_tip(&self, repo: &Path, br: &str) -> Option<String>;
    /// The same read, with a failure to answer kept apart from a "no".
    fn pr_view(&self, repo: &Path, br: &str) -> PrView {
        PrView::Answered(self.pr_merged_tip(repo, br))
    }
    /// One line of our own output, in order.
    fn emit(&self, line: &str);
    /// lib.sh `log`: one timestamped line of our own output.
    fn log(&self, msg: &str);
    /// The reap log, for FAILED lines that name it.
    fn reaplog(&self) -> String;
    /// The last branch of `repo` a budget-cut sweep handled; the next sweep starts after it.
    fn resume_after(&self, repo: &str) -> Option<String> {
        let _ = repo;
        None
    }
    /// Record (or with `None` clear) where a budget-cut sweep of `repo` stopped.
    fn set_resume_after(&self, repo: &str, br: Option<&str>) {
        let _ = (repo, br);
    }
    /// The clock the budget is read against.
    fn now(&self) -> std::time::Instant {
        std::time::Instant::now()
    }
    /// Rest between branches (the pace).
    fn rest(&self, d: std::time::Duration) {
        std::thread::sleep(d);
    }
    /// $SPIRA_RUN/worktree — the only directory whose orphans PASS 2 judges.
    fn worktrees(&self) -> PathBuf;
}
