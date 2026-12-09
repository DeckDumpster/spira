//! The Hel (DESIGN.md §2): every `spira/*` branch gets exactly one disposition, and
//! only a branch whose every change the base already holds is ever deleted.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::git::Git;
use crate::ports::{Base, PrFailure, PrView, Repo, Sent, World};

/// Which repositories one invocation sweeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    All,
    /// The sentinel's per-pass call: queue-mode repos reap at landing (`spira-lc close-on-land`).
    SkipQueue,
    /// The daily straggler sweep: queue-mode repos only.
    QueueOnly,
}

#[derive(Debug, Clone)]
pub struct Opts {
    pub dry: bool,
    pub fetch: bool,
    /// One bead id or branch; None sweeps every branch (and PASS 2).
    pub only: Option<String>,
    pub scope: Scope,
    /// Wall-clock allowance for one invocation; spent, the sweep stops and exits 0 with the
    /// remainder for the next tick (law-calls-have-deadlines).
    pub budget: Option<Duration>,
    /// Rest after each branch that was sent or failed, so a long pass leaves the store's readers room.
    pub pace: Duration,
}

/// One branch's disposition: what may happen to it, and why. Decided by reading only —
/// no ref, worktree or label is touched deciding it (UC-landed-audit-reaping-16).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disp {
    SendContentLanded,
    SendOtherPr,
    ReapSupersededSafe,
    ReapSquashMerged,
    KeepSupersededUnsafe,
    KeepUnlanded,
    OrphanNoBead,
    /// The lifecycle row is terminal and the base lacks the branch's work: nothing will
    /// ever land it, so it is parked under refs/archive, never left to stand or deleted.
    ArchiveTerminal,
}

impl Disp {
    /// The shell's `<VERB> <CODE>` spelling (send_disposition's own output), for the tests.
    #[cfg(test)]
    pub fn code(self) -> &'static str {
        match self {
            Disp::SendContentLanded => "SEND content-landed",
            Disp::SendOtherPr => "SEND other-pr",
            Disp::ReapSupersededSafe => "REAP superseded-safe",
            Disp::ReapSquashMerged => "REAP squash-merged",
            Disp::KeepSupersededUnsafe => "KEEP superseded-unsafe",
            Disp::KeepUnlanded => "KEEP unlanded",
            Disp::OrphanNoBead => "ORPHAN no-bead",
            Disp::ArchiveTerminal => "ARCHIVE terminal",
        }
    }
}

fn labels(b: &Value) -> Vec<String> {
    b.get("labels")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|l| l.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// bd list and bd show spell the dependency type differently; both count
/// (law-absence-needs-a-positive-control).
fn superseded(b: &Value) -> bool {
    b.get("dependencies")
        .and_then(Value::as_array)
        .is_some_and(|deps| {
            deps.iter().any(|d| {
                d.get("dependency_type")
                    .or_else(|| d.get("type"))
                    .and_then(Value::as_str)
                    == Some("supersedes")
            })
        })
}

pub struct Ctx<'a> {
    pub w: &'a dyn World,
    pub repo: &'a Path,
    pub name: &'a str,
    pub base: &'a Base,
    pub submitted_label: &'a str,
}

/// The facts a disposition reads, each asked only when the rules reach it: the forge is asked
/// after every local check has said no. The live sweep answers from git and the world; the
/// scheduler's `hel.sweep` answers from its snapshot.
pub trait Facts {
    fn content_on_base(&self) -> bool;
    fn has_bead(&self) -> bool;
    fn superseded(&self) -> bool;
    fn ahead(&self) -> Option<u64>;
    fn merges_clean(&self) -> bool;
    fn terminal(&self) -> bool;
    /// The bead carries the submitted label, or its lifecycle row is past the builder.
    fn submitted(&self) -> bool;
    fn tip(&self) -> Option<String>;
    /// The merged PR's head for the branch (the network call).
    fn pr_merged_tip(&self) -> Option<String>;
    fn landed(&self) -> bool;
    fn cherry_unapplied(&self) -> bool;
    fn landed_by_subject(&self) -> bool;
}

/// The rules of send_disposition, in order, over [`Facts`].
pub fn judge(f: &dyn Facts) -> Disp {
    if f.content_on_base() {
        return Disp::SendContentLanded;
    }
    let has_bead = f.has_bead();

    // A SUPERSEDED BEAD'S BRANCH: its work landed under the successor's id. The edge is a
    // claim, not a proof — reap only when merging it would conflict (nothing of its own is
    // missing from the base), or when it carries nothing at all.
    if has_bead && f.superseded() {
        let n = f.ahead();
        if n != Some(0) && f.merges_clean() {
            if f.terminal() {
                return Disp::ArchiveTerminal;
            }
            return Disp::KeepSupersededUnsafe;
        }
        return Disp::ReapSupersededSafe;
    }

    // SQUASH-MERGED: a merged PR whose head is still the branch tip captured every commit.
    // The network call, reached only here.
    if has_bead && f.submitted() {
        let tip = f.tip();
        if let Some(pr) = f.pr_merged_tip() {
            if !pr.is_empty() && tip.as_deref() == Some(pr.as_str()) {
                return Disp::ReapSquashMerged;
            }
        }
    }

    // LANDED BY OTHER PR: the lifecycle record says the bead LANDED (`spira-lc state`, the one
    // record — never a commit-subject search) — but that landing may be about a PRIOR push of
    // this branch, so every commit unique to it must already be on the base (git cherry), or
    // this would delete work under a LANDED that is true about the past. A branch whose proof
    // fails is archived, not kept: the commits stay reachable at refs/archive.
    if has_bead && f.landed() {
        if f.cherry_unapplied() && !f.landed_by_subject() {
            return Disp::ArchiveTerminal;
        }
        return Disp::SendOtherPr;
    }

    if has_bead {
        if f.terminal() {
            return Disp::ArchiveTerminal;
        }
        return Disp::KeepUnlanded;
    }
    // No bead, and not an ancestor (that one was sent at the first check): real commits
    // with no owner to land them — archived, never plain-deleted.
    Disp::OrphanNoBead
}

/// A merge that only brings another item's tip in: the claim's stacked base, or `work stack-on`.
pub fn is_stack_merge(subject: &str, id: &str) -> bool {
    subject.starts_with("stacked base: merge ")
        || subject
            .strip_prefix(id)
            .and_then(|rest| rest.strip_prefix(": stack on "))
            .and_then(|rest| rest.split_once(" at "))
            .is_some_and(|(sibling, tip)| {
                !sibling.contains(' ')
                    && !tip.is_empty()
                    && tip.chars().all(|c| c.is_ascii_hexdigit())
            })
}

/// `subjects` is non-empty and every line is a stack merge.
pub fn only_stack_merges(subjects: &str, id: &str) -> bool {
    !subjects.trim().is_empty() && subjects.lines().all(|l| is_stack_merge(l, id))
}

fn no_own_work(w: &dyn World, id: &str, br: &str, ahead: u64, lr: &str) -> String {
    let bead = w.bead(id).unwrap_or_default();
    let title = bead["title"].as_str().unwrap_or("untitled");
    let priority = bead["priority"]
        .as_i64()
        .map_or_else(|| "?".into(), |p| p.to_string());
    let state = w.lc_state(id).unwrap_or_else(|| "no row".into());
    format!("\"{title}\" ({state}, P{priority}): {ahead} commit(s) not in {lr}, every one a stack merge — {br} carries no work of its own")
}

/// A content-landed branch with commits, none of them the bead's own work, is kept: an empty
/// diff is not evidence of landing. A terminal row's branch of only stack merges records no
/// landing, so it needs none.
/// Each fact is asked only when the ones before it have not settled the answer.
pub fn needs_evidence(
    ahead: u64,
    terminal: bool,
    has_own_commit: impl FnOnce() -> bool,
    only_stacked_base: impl FnOnce() -> bool,
    base_names: impl FnOnce() -> bool,
) -> bool {
    ahead > 0 && !has_own_commit() && !(terminal && only_stacked_base()) && !base_names()
}

/// The live facts of one branch: git on the checkout, the bead read once, the world.
struct Live<'a, 'b> {
    c: &'a Ctx<'b>,
    id: &'a str,
    br: &'a str,
    bead: std::cell::OnceCell<Option<Value>>,
}

impl Live<'_, '_> {
    fn g(&self) -> Git<'_> {
        Git(self.c.repo)
    }
    fn bead(&self) -> Option<&Value> {
        self.bead.get_or_init(|| self.c.w.bead(self.id)).as_ref()
    }
}

impl Facts for Live<'_, '_> {
    fn content_on_base(&self) -> bool {
        self.g().content_on_base(self.br, &self.c.base.landref)
    }
    fn has_bead(&self) -> bool {
        self.bead().is_some()
    }
    fn superseded(&self) -> bool {
        self.bead().is_some_and(superseded)
    }
    fn ahead(&self) -> Option<u64> {
        self.g().ahead(&self.c.base.landref, self.br)
    }
    fn merges_clean(&self) -> bool {
        self.g().merges_clean(&self.c.base.landref, self.br)
    }
    fn terminal(&self) -> bool {
        self.c.w.lc_terminal(self.id)
    }
    fn submitted(&self) -> bool {
        self.bead()
            .is_some_and(|b| labels(b).iter().any(|l| l == self.c.submitted_label))
            || self.c.w.lc_past_builder(self.id)
    }
    fn tip(&self) -> Option<String> {
        self.g().rev_parse(self.br)
    }
    fn pr_merged_tip(&self) -> Option<String> {
        self.c.w.pr_merged_tip(self.c.repo, self.br)
    }
    fn landed(&self) -> bool {
        self.c.w.lc_landed(self.id)
    }
    fn cherry_unapplied(&self) -> bool {
        self.g().cherry_unapplied(&self.c.base.landref, self.br)
    }
    fn landed_by_subject(&self) -> bool {
        self.g()
            .landed_by_subject(&self.c.base.landref, self.br, self.id, 2000)
    }
}

/// send_disposition. The bead is read once; the forge is asked only after every local
/// check has said no.
pub fn disposition(c: &Ctx, id: &str, br: &str) -> Disp {
    judge(&Live {
        c,
        id,
        br,
        bead: std::cell::OnceCell::new(),
    })
}

/// One branch's facts as a pass reads them, all of them, in-process: what the scheduler's
/// `hel.sweep` observes so it can judge without the world.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BranchScan {
    pub id: String,
    pub br: String,
    pub tip: String,
    pub ahead: Option<u64>,
    pub content_on_base: bool,
    pub merges_clean: bool,
    pub cherry_unapplied: bool,
    pub landed_by_subject: bool,
    pub has_own_commit: bool,
    pub only_stacked_base: bool,
    pub base_names: bool,
    pub worktree: Option<std::path::PathBuf>,
    pub labels: Vec<String>,
    pub superseded: bool,
    /// Asked only when the rules would reach the forge (a submitted bead not otherwise settled).
    pub pr_merged_tip: Option<String>,
    /// The forge read for the branch did not answer: gh's exit code and stderr.
    pub pr_failure: Option<PrFailure>,
    /// Why somebody may be home, from the holder witnesses.
    pub held: Option<String>,
}

/// One orphaned worktree: registered under the run's worktree directory, its branch gone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OrphanScan {
    pub id: String,
    pub path: std::path::PathBuf,
    pub br: String,
    pub held: Option<String>,
}

/// Why a repository's reads gave nothing: it cannot be read (skipped, as ever), or the store
/// did not answer the branch read (a failure the caller must report).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanError {
    Skip(String),
    Store(String),
}

/// The beads a pass judges: each non-round branch's id and each registered worktree's name.
fn judged_ids(
    w: &dyn World,
    worktrees: &[(std::path::PathBuf, Option<String>)],
    brs: &[String],
) -> Vec<String> {
    let wts = w.worktrees();
    let mut ids: Vec<String> = brs
        .iter()
        .map(|b| b.strip_prefix("spira/").unwrap_or(b))
        .filter(|i| !i.starts_with("round-"))
        .map(String::from)
        .collect();
    for (path, _) in worktrees {
        if !path.starts_with(&wts) || path == &wts {
            continue;
        }
        if let Some(n) = path.file_name().map(|n| n.to_string_lossy().into_owned()) {
            if !n.starts_with('.') {
                ids.push(n);
            }
        }
    }
    ids.sort();
    ids.dedup();
    ids
}

/// What a branch's git facts depend on: the two commits, and every store fact that picks
/// which of them a scan asks for.
#[derive(Clone, PartialEq, Eq)]
struct MemoKey {
    tip: String,
    land: String,
    has_bead: bool,
    superseded: bool,
    submitted: bool,
    lc_landed: bool,
    lc_terminal: bool,
    lc_past_builder: bool,
}

/// A branch's git answers under one [`MemoKey`]. `None` is unasked: a fact never reached, or
/// one git did not answer, so a failed read is never held.
#[derive(Clone, Default)]
struct GitFacts {
    merge: Option<Option<String>>,
    ahead: Option<u64>,
    cherry: Option<bool>,
    by_subject: Option<bool>,
    has_own_commit: Option<bool>,
    only_stacked_base: Option<bool>,
    base_names: Option<bool>,
}

/// By (repository root, branch), for the life of the process; each scan prunes its
/// repository's dead branches.
static MEMO: Mutex<BTreeMap<(PathBuf, String), (MemoKey, GitFacts)>> = Mutex::new(BTreeMap::new());

/// A branch's forge read, kept for the tip it was taken at and until a `pull_request` delivery
/// (a bump of [`forge_epoch`]) arrives after it.
struct H1 {
    tip: String,
    epoch: u64,
    view: PrView,
}

static H1S: Mutex<BTreeMap<(PathBuf, String), H1>> = Mutex::new(BTreeMap::new());

fn h1s() -> MutexGuard<'static, BTreeMap<(PathBuf, String), H1>> {
    H1S.lock().unwrap_or_else(|e| e.into_inner())
}

static FORGE_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Counts the `pull_request` deliveries this process has been told of.
pub fn forge_epoch() -> u64 {
    FORGE_EPOCH.load(std::sync::atomic::Ordering::SeqCst)
}

/// A `pull_request` delivery arrived: every kept forge read is stale. Called before the delivery is journaled, so the run it wakes sees it.
pub fn note_pull_request() {
    FORGE_EPOCH.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

fn memo() -> MutexGuard<'static, BTreeMap<(PathBuf, String), (MemoKey, GitFacts)>> {
    MEMO.lock().unwrap_or_else(|e| e.into_inner())
}

/// A branch's facts, each read on first ask and only for a branch that was not merged: the
/// ancestors come from one batched read, and judge stops at the first fact that settles it.
struct Scanned<'a, 'b> {
    c: &'a Ctx<'b>,
    id: &'a str,
    br: &'a str,
    tip: &'a str,
    merged: bool,
    base_tree: Option<&'a str>,
    bead: Option<Value>,
    held: RefCell<GitFacts>,
    merge: std::cell::OnceCell<Option<String>>,
    ahead: std::cell::OnceCell<Option<u64>>,
    cherry: std::cell::OnceCell<bool>,
    by_subject: std::cell::OnceCell<bool>,
    pr: std::cell::OnceCell<PrView>,
    /// Set when git did not answer a fact.
    unanswered: std::cell::Cell<bool>,
    /// Read once, so the memo key names the same answer `judge` saw.
    landed: std::cell::OnceCell<bool>,
}

impl Scanned<'_, '_> {
    fn g(&self) -> Git<'_> {
        Git(self.c.repo)
    }
    /// The held answer, else git's, which is then held.
    fn recall<T: Clone>(
        &self,
        slot: fn(&mut GitFacts) -> &mut Option<T>,
        read: impl FnOnce(Git) -> Option<T>,
    ) -> Option<T> {
        if let Some(v) = slot(&mut self.held.borrow_mut()).clone() {
            return Some(v);
        }
        let v = read(self.g());
        self.unanswered.set(self.unanswered.get() || v.is_none());
        slot(&mut self.held.borrow_mut()).clone_from(&v);
        v
    }
    fn pr_view(&self) -> &PrView {
        self.pr.get_or_init(|| {
            let slot = (self.c.repo.to_path_buf(), self.br.to_string());
            let epoch = forge_epoch();
            if let Some(kept) = h1s()
                .get(&slot)
                .filter(|k| k.tip == self.tip && k.epoch == epoch)
            {
                return kept.view.clone();
            }
            let view = self.c.w.pr_view(self.c.repo, self.br);
            if let PrView::Failed(why) = &view {
                self.c.w.log(&format!(
                    "hel: gh pr view {} did not answer: {why}",
                    self.br
                ));
            }
            h1s().insert(
                slot,
                H1 {
                    tip: self.tip.to_string(),
                    epoch,
                    view: view.clone(),
                },
            );
            view
        })
    }
    fn pr_merged_tip_read(&self) -> Option<String> {
        match self.pr.get() {
            Some(PrView::Answered(tip)) => tip.clone(),
            _ => None,
        }
    }
    fn merge(&self) -> &Option<String> {
        self.merge.get_or_init(|| {
            self.recall(
                |h| &mut h.merge,
                |g| g.try_merged_tree(&self.c.base.landref, self.br),
            )
            .flatten()
        })
    }
}

impl Facts for Scanned<'_, '_> {
    fn content_on_base(&self) -> bool {
        self.merged
            || self
                .merge()
                .as_deref()
                .is_some_and(|t| !t.is_empty() && Some(t) == self.base_tree)
    }
    fn has_bead(&self) -> bool {
        self.bead.is_some()
    }
    fn superseded(&self) -> bool {
        self.bead.as_ref().is_some_and(superseded)
    }
    fn ahead(&self) -> Option<u64> {
        *self.ahead.get_or_init(|| {
            if self.merged {
                Some(0)
            } else {
                self.recall(|h| &mut h.ahead, |g| g.ahead(&self.c.base.landref, self.br))
            }
        })
    }
    fn merges_clean(&self) -> bool {
        self.merged || self.merge().is_some()
    }
    fn terminal(&self) -> bool {
        self.c.w.lc_terminal(self.id)
    }
    fn submitted(&self) -> bool {
        self.bead
            .as_ref()
            .is_some_and(|b| labels(b).iter().any(|l| l == self.c.submitted_label))
            || self.c.w.lc_past_builder(self.id)
    }
    fn tip(&self) -> Option<String> {
        Some(self.tip.to_string()).filter(|t| !t.is_empty())
    }
    fn pr_merged_tip(&self) -> Option<String> {
        match self.pr_view() {
            PrView::Answered(tip) => tip.clone(),
            PrView::Failed(_) => None,
        }
    }
    fn landed(&self) -> bool {
        *self.landed.get_or_init(|| self.c.w.lc_landed(self.id))
    }
    fn cherry_unapplied(&self) -> bool {
        *self.cherry.get_or_init(|| {
            self.recall(
                |h| &mut h.cherry,
                |g| g.try_cherry_unapplied(&self.c.base.landref, self.br),
            )
            .unwrap_or(false)
        })
    }
    fn landed_by_subject(&self) -> bool {
        *self.by_subject.get_or_init(|| {
            self.recall(
                |h| &mut h.by_subject,
                |g| g.try_landed_by_subject(&self.c.base.landref, self.br, self.id, 2000),
            )
            .unwrap_or(false)
        })
    }
}

/// One repository's reads for a pass.
pub struct Scan {
    pub base: Base,
    pub branches: Vec<BranchScan>,
    pub orphans: Vec<OrphanScan>,
    /// The time slice ran out before every branch past `after` was judged.
    pub cut: bool,
    /// Git answered every question asked of it.
    pub complete: bool,
}

/// One repository's reads for a pass: its base, the facts of each `spira/*` branch after
/// `after` (after the fetch of the base's own remote, only when there is a branch), and its
/// orphaned worktrees. Branches merged into the land ref are judged from batched reads; the
/// rest ask git lazily, reusing what an earlier scan in this process read under the same
/// [`MemoKey`], and none is started once `slice` has passed (`Scan::cut`).
/// `Err` names why the repository is skipped, or that the store did not answer.
pub fn scan_repo(
    w: &dyn World,
    root: &Path,
    submitted_label: &str,
    fetch: bool,
    after: Option<&str>,
    slice: Duration,
) -> Result<Scan, ScanError> {
    scan_with(w, root, submitted_label, fetch, after, slice, false)
}

/// [`scan_repo`] with the repository-wide git reads held ([`Git::held`]): a rescan with no ref,
/// worktree registration or branch fact moved starts no git beyond the fetch.
pub fn scan_repo_held(
    w: &dyn World,
    root: &Path,
    submitted_label: &str,
    fetch: bool,
    after: Option<&str>,
    slice: Duration,
) -> Result<Scan, ScanError> {
    scan_with(w, root, submitted_label, fetch, after, slice, true)
}

/// `read` of `root`, through the hold when `hold`; an unanswered read marks `complete` false.
fn asked<T: Clone + Send + Default + 'static>(
    g: &Git,
    hold: bool,
    complete: &mut bool,
    question: &str,
    read: impl FnOnce() -> Option<T>,
) -> T {
    let got = if hold { g.held(question, read) } else { read() };
    *complete &= got.is_some();
    got.unwrap_or_default()
}

fn scan_with(
    w: &dyn World,
    root: &Path,
    submitted_label: &str,
    fetch: bool,
    after: Option<&str>,
    slice: Duration,
    hold: bool,
) -> Result<Scan, ScanError> {
    let began = w.now();
    if !root.join(".git").exists() {
        return Err(ScanError::Skip(format!(
            "{} is not a git checkout",
            root.display()
        )));
    }
    let g = Git(root);
    let base = w.base(root).ok_or_else(|| {
        ScanError::Skip("cannot resolve the ref it lands on — configure its `base`".into())
    })?;
    let mut complete = true;
    let tips = asked(&g, hold, &mut complete, "spira tips", || {
        g.try_spira_branch_tips()
    });
    memo().retain(|(r, br), _| r != root || tips.iter().any(|(b, _)| b == br));
    h1s().retain(|(r, br), _| r != root || tips.iter().any(|(b, _)| b == br));
    if let Some(rem) = base.remote.as_deref() {
        if fetch && !tips.is_empty() {
            g.fetch(rem);
        }
    }
    let worktrees = asked(&g, hold, &mut complete, "worktree list", || {
        g.try_worktrees()
    });
    let pending: Vec<&(String, String)> = tips
        .iter()
        .filter(|(b, _)| after.is_none_or(|c| b.as_str() > c))
        .collect();
    if !pending.is_empty() {
        let names: Vec<String> = pending.iter().map(|(b, _)| b.clone()).collect();
        w.prefetch(&judged_ids(w, &worktrees, &names))
            .map_err(ScanError::Store)?;
    }
    let lr = base.landref.as_str();
    let land_sha = spira_config::git_refs::sha_of(root, lr).or_else(|| g.rev_parse(lr));
    let merged = asked(
        &g,
        hold,
        &mut complete,
        &format!("spira merged {lr}"),
        || g.try_merged_under(lr, "refs/heads/spira/*"),
    );
    let by_branch: std::collections::BTreeMap<&str, &Path> = worktrees
        .iter()
        .filter_map(|(p, b)| Some((b.as_deref()?, p.as_path())))
        .collect();
    let tree = format!("{lr}^{{tree}}");
    let base_tree = Some(asked(&g, hold, &mut complete, &tree, || g.rev_parse(&tree)))
        .filter(|t| !t.is_empty());
    let ctx = Ctx {
        w,
        repo: root,
        name: "",
        base: &base,
        submitted_label,
    };
    let mut branches = vec![];
    let mut cut = false;
    for (br, tip) in pending {
        if !branches.is_empty() && w.now().saturating_duration_since(began) >= slice {
            cut = true;
            break;
        }
        let id = br.strip_prefix("spira/").unwrap_or(br).to_string();
        let held = if id.starts_with("round-") {
            None
        } else {
            w.witness(&id)
        };
        let bead = w.bead(&id);
        let labels_ = bead.as_ref().map(labels).unwrap_or_default();
        let superseded_ = bead.as_ref().is_some_and(superseded);
        let facts = Scanned {
            c: &ctx,
            id: &id,
            br,
            tip,
            merged: merged.contains(br.as_str()),
            base_tree: base_tree.as_deref(),
            bead,
            held: Default::default(),
            merge: Default::default(),
            ahead: Default::default(),
            cherry: Default::default(),
            by_subject: Default::default(),
            pr: Default::default(),
            unanswered: Default::default(),
            landed: Default::default(),
        };
        // A merged branch asks git nothing, so it needs no key and none of the key's store reads.
        let key = land_sha
            .as_ref()
            .filter(|_| !facts.merged)
            .map(|land| MemoKey {
                tip: tip.clone(),
                land: land.clone(),
                has_bead: facts.has_bead(),
                superseded: superseded_,
                submitted: labels_.iter().any(|l| l == submitted_label),
                lc_landed: facts.landed(),
                lc_terminal: facts.terminal(),
                lc_past_builder: w.lc_past_builder(&id),
            });
        let slot = (root.to_path_buf(), br.clone());
        if let Some((_, held)) = memo().get(&slot).filter(|(k, _)| Some(k) == key.as_ref()) {
            facts.held.replace(held.clone());
        }
        let (mut has_own_commit, mut only_stacked_base, mut base_names) = (false, false, false);
        if held.is_none()
            && !id.starts_with("round-")
            && judge(&facts) == Disp::SendContentLanded
            && !facts.landed()
        {
            let ahead = facts.ahead().unwrap_or(0);
            let terminal = facts.terminal();
            let kept = needs_evidence(
                ahead,
                terminal,
                || {
                    has_own_commit = facts
                        .recall(
                            |h| &mut h.has_own_commit,
                            |g| g.try_has_own_commit(lr, br, &id),
                        )
                        .unwrap_or(false);
                    has_own_commit
                },
                || {
                    only_stacked_base = facts
                        .recall(
                            |h| &mut h.only_stacked_base,
                            |g| g.try_only_stacked_base(lr, br, &id),
                        )
                        .unwrap_or(false);
                    only_stacked_base
                },
                || {
                    base_names = facts
                        .recall(|h| &mut h.base_names, |g| g.try_base_names(lr, &id, 2000))
                        .unwrap_or(false);
                    base_names
                },
            );
            if kept && !terminal {
                let said = facts.held.borrow().only_stacked_base.is_some();
                only_stacked_base = facts
                    .recall(
                        |h| &mut h.only_stacked_base,
                        |g| g.try_only_stacked_base(lr, br, &id),
                    )
                    .unwrap_or(false);
                if only_stacked_base && !said {
                    let why = no_own_work(w, &id, br, ahead, lr);
                    w.log(&format!("hel: KEEP {id}  {why}"));
                }
            }
        }
        let scanned = BranchScan {
            tip: tip.clone(),
            ahead: facts.ahead.get().copied().flatten(),
            content_on_base: facts.content_on_base(),
            merges_clean: facts.merge.get().is_some_and(Option::is_some) || facts.merged,
            cherry_unapplied: facts.cherry.get().copied().unwrap_or(false),
            landed_by_subject: facts.by_subject.get().copied().unwrap_or(false),
            has_own_commit,
            only_stacked_base,
            base_names,
            worktree: by_branch.get(br.as_str()).map(|p| p.to_path_buf()),
            labels: labels_,
            superseded: superseded_,
            pr_merged_tip: facts.pr_merged_tip_read(),
            pr_failure: match facts.pr.get() {
                Some(PrView::Failed(f)) => Some(f.clone()),
                _ => None,
            },
            held,
            br: br.clone(),
            id: id.clone(),
        };
        complete &= !facts.unanswered.get();
        // The answers were read by name: a ref that moved since the key was taken may have answered them.
        let still = |name: &str, sha: &str| {
            spira_config::git_refs::sha_of(root, name).is_none_or(|now| now == sha)
        };
        if let Some(key) = key.filter(|k| still(br, &k.tip) && still(lr, &k.land)) {
            memo().insert(slot, (key, facts.held.into_inner()));
        }
        branches.push(scanned);
    }
    let wts = w.worktrees();
    let mut orphans = vec![];
    for (path, br) in worktrees {
        if !path.starts_with(&wts) || path == wts {
            continue;
        }
        let Some(id) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        if id.starts_with('.') {
            continue;
        }
        let Some(br) = br else { continue };
        if tips.iter().any(|(b, _)| *b == br) {
            continue;
        }
        // No answer keeps the tree: it is no orphan until git says its branch is gone.
        let exists = if hold {
            g.held(&format!("branch {br}"), || g.try_branch_exists(&br))
        } else {
            g.try_branch_exists(&br)
        };
        complete &= exists.is_some();
        if exists != Some(false) {
            continue;
        }
        let held = w.witness(&id);
        orphans.push(OrphanScan { id, path, br, held });
    }
    Ok(Scan {
        base,
        branches,
        orphans,
        cut,
        complete,
    })
}

/// send_orphan's first half: park `br`'s tip at refs/archive/<br> and read it back. `Ok` is
/// the tip parked; the branch may then be reaped with caller `archived`.
pub fn archive_tip(root: &Path, br: &str, expect_tip: &str) -> Result<String, String> {
    let g = Git(root);
    let tip = g
        .rev_parse(br)
        .ok_or_else(|| format!("cannot resolve tip of {br}"))?;
    if !expect_tip.is_empty() && tip != expect_tip {
        return Err(format!(
            "{br} moved from {expect_tip} to {tip} since it was judged — left for the next pass"
        ));
    }
    let archive = format!("refs/archive/{br}");
    if !g.update_ref(&archive, &tip) {
        return Err(format!("update-ref {archive} failed"));
    }
    let back = g.verify(&archive);
    if back.as_deref() != Some(tip.as_str()) {
        return Err(format!(
            "{archive} reads back as {}, expected {tip}",
            back.as_deref().unwrap_or("nothing")
        ));
    }
    Ok(tip)
}

/// One invocation's tally.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub sent: u32,
    pub failed: u32,
    pub said: std::collections::BTreeMap<String, u32>,
}

pub struct Sweep<'a> {
    pub w: &'a dyn World,
    pub opts: Opts,
    pub submitted_label: String,
    pub tally: Tally,
    pub deadline: Option<Instant>,
    pub truncated: bool,
}

fn q(n: Option<u64>) -> String {
    n.map(|n| n.to_string()).unwrap_or_else(|| "?".into())
}

impl<'a> Sweep<'a> {
    /// The whole invocation: every repository in scope, then the tally line. Returns the
    /// exit status (0 when nothing failed).
    pub fn run(&mut self, repos: &[Repo]) -> i32 {
        self.deadline = self.opts.budget.map(|b| self.w.now() + b);
        for r in repos {
            if self.out_of_time() {
                break;
            }
            match self.opts.scope {
                Scope::SkipQueue if r.forge_queued => continue,
                Scope::QueueOnly if !r.forge_queued => continue,
                _ => {}
            }
            self.repo(r);
        }
        if self.opts.dry {
            let n = |k: &str| self.tally.said.get(k).copied().unwrap_or(0);
            let total: u32 = ["WOULD", "KEEP", "HELD", "SKIP", "UNJUDGED"]
                .iter()
                .map(|k| n(k))
                .sum();
            self.w.emit(&format!(
                "hel: {total} branches — {} WOULD, {} KEEP, {} HELD, {} SKIP, {} UNJUDGED",
                n("WOULD"),
                n("KEEP"),
                n("HELD"),
                n("SKIP"),
                n("UNJUDGED")
            ));
        } else {
            self.w.log(&format!(
                "hel: {} sent, {} failed",
                self.tally.sent, self.tally.failed
            ));
        }
        i32::from(self.tally.failed != 0)
    }

    fn out_of_time(&mut self) -> bool {
        if self.deadline.is_some_and(|d| self.w.now() >= d) {
            if !self.truncated {
                self.truncated = true;
                self.w.log("hel: time budget spent — remaining branches and worktrees wait for the next pass");
            }
            return true;
        }
        false
    }

    fn say(&mut self, s: &str) {
        if let Some(k) = s.split_whitespace().next() {
            *self.tally.said.entry(k.to_string()).or_insert(0) += 1;
        }
        self.w.emit(s);
    }

    /// sweep_repo: both passes over one repository.
    pub fn repo(&mut self, r: &Repo) {
        let Some(root) = r.root.as_deref() else {
            self.say(&format!("SKIP   {}  no path is configured for it", r.name));
            return;
        };
        if !root.join(".git").exists() {
            self.say(&format!(
                "SKIP   {}  {} is not a git checkout",
                r.name,
                root.display()
            ));
            return;
        }
        let g = Git(root);
        let brs = g.spira_branches();
        let Some(base) = self.w.base(root) else {
            self.say(&format!(
                "SKIP   {}  cannot resolve the ref it lands on — configure its `base`",
                r.name
            ));
            return;
        };
        // The base's OWN remote, and only when there is a branch to judge: the local
        // question first, the round trip only if it is worth asking.
        if let Some(rem) = base.remote.as_deref() {
            if self.opts.fetch && !brs.is_empty() {
                g.fetch(rem);
            }
        }
        let label = self.submitted_label.clone();
        let c = Ctx {
            w: self.w,
            repo: root,
            name: &r.name,
            base: &base,
            submitted_label: &label,
        };

        if !brs.is_empty() {
            if let Err(e) = self.w.prefetch(&judged_ids(self.w, &g.worktrees(), &brs)) {
                self.say(&format!("SKIP   {}  store unreadable: {e}", r.name));
                return;
            }
        }

        // PASS 1 — every spira/* branch, exactly one disposition, from where a budget-cut
        // sweep stopped. The list is refname-sorted and a sent branch is gone, so the cursor is a position in that order, not a branch that must still exist.
        let resume = if self.opts.only.is_some() {
            None
        } else {
            self.w.resume_after(&r.name)
        };
        let skip = resume
            .as_ref()
            .map_or(0, |c| brs.partition_point(|b| b <= c));
        let mut cut_after: Option<&String> = None;
        let mut cut = false;
        for (i, br) in brs.iter().enumerate().skip(skip) {
            if self.out_of_time() {
                cut = true;
                if self.opts.dry {
                    for rest in &brs[i..] {
                        let rid = rest.strip_prefix("spira/").unwrap_or(rest);
                        if self
                            .opts
                            .only
                            .as_deref()
                            .is_some_and(|o| o != rid && o != rest)
                        {
                            continue;
                        }
                        if rid.starts_with("round-") {
                            continue;
                        }
                        self.say(&format!("UNJUDGED {rid}  budget spent"));
                    }
                }
                break;
            }
            cut_after = Some(br);
            let id = br.strip_prefix("spira/").unwrap_or(br);
            if let Some(only) = self.opts.only.as_deref() {
                if only != id && only != br {
                    continue;
                }
            }
            if id.starts_with("round-") {
                self.say(&format!("SKIP   {id}  round branch, not a bead — swept by the Concierge's own toolchain"));
                continue;
            }
            if let Some(held) = self.w.witness(id) {
                self.say(&format!("HELD   {id}  {held}"));
                continue;
            }
            let d = disposition(&c, id, br);
            let worked = self.tally.sent + self.tally.failed;
            self.act(&c, id, br, d);
            if !self.opts.dry && self.tally.sent + self.tally.failed != worked {
                self.w.rest(self.opts.pace);
            }
        }

        if self.opts.only.is_none() && !self.opts.dry {
            let last_handled = if cut {
                cut_after
                    .map(String::as_str)
                    .or(resume.as_deref().filter(|_| skip > 0))
            } else {
                None
            };
            self.w.set_resume_after(&r.name, last_handled);
        }

        // PASS 2 — orphaned worktrees: registered under $SPIRA_RUN/worktree, branch gone.
        if self.opts.only.is_some() {
            return;
        }
        let wts = self.w.worktrees();
        for (w, br) in g.worktrees() {
            if !w.starts_with(&wts) || w == wts {
                continue;
            }
            if self.out_of_time() {
                break;
            }
            let Some(base_name) = w.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                continue;
            };
            if base_name.starts_with('.') {
                continue;
            }
            let Some(br) = br else { continue };
            if g.branch_exists(&br) {
                continue;
            }
            let id = base_name;
            if let Some(held) = self.w.witness(&id) {
                self.say(&format!("HELD   {id}  orphaned worktree kept — {held}"));
                continue;
            }
            if self.opts.dry {
                self.say(&format!(
                    "WOULD  {id}  remove orphaned worktree {}",
                    w.display()
                ));
                continue;
            }
            if !self
                .w
                .destroy_worktree(&id, &w, root, &format!("orphan: branch {br} is gone"))
            {
                self.say(&format!(
                    "FAILED {id}  orphaned worktree {} was not removed — see {}",
                    w.display(),
                    self.w.reaplog()
                ));
                self.tally.failed += 1;
                continue;
            }
            self.tally.sent += 1;
            self.say(&format!(
                "SENT {id}  {} {br}  orphaned worktree (branch was already gone)",
                r.name
            ));
        }
        if !self.opts.dry {
            self.w.prune(root);
        }
    }

    fn act(&mut self, c: &Ctx, id: &str, br: &str, d: Disp) {
        let g = Git(c.repo);
        let lr = c.base.landref.as_str();
        let dry = self.opts.dry;
        let wt_suffix = || {
            if g.worktree_of(br).is_some() {
                " and its worktree"
            } else {
                ""
            }
        };
        match d {
            Disp::KeepSupersededUnsafe => {
                let files = g.diff_names(lr, br);
                self.say(&format!(
                    "KEEP   {id}  superseded but {} unlanded commit(s) add content absent from {lr}: {}",
                    q(g.ahead(lr, br)),
                    if files.is_empty() { "unknown files" } else { &files }
                ));
                // The branch stays; its worktree does not — the worktree was never what made
                // the branch unsafe, and the witnesses already said nobody is home.
                if let Some(w) = g.worktree_of(br) {
                    if dry {
                        self.say(&format!(
                            "WOULD  {id}  free worktree {} (branch kept)",
                            w.display()
                        ));
                    } else {
                        self.w.destroy_worktree(
                            id,
                            &w,
                            c.repo,
                            &format!("branch {id} kept as superseded; worktree freed"),
                        );
                    }
                }
            }
            Disp::KeepUnlanded => self.say(&format!(
                "KEEP   {id}  unlanded — {} commit(s) not in {lr}",
                q(g.ahead(lr, br))
            )),
            Disp::OrphanNoBead | Disp::ArchiveTerminal => {
                if dry {
                    self.say(&format!("WOULD  {id}  archive orphan branch {br} ({} commit(s) not in {lr}) to refs/archive/{br}", q(g.ahead(lr, br))));
                    return;
                }
                self.orphan(c, id, br);
            }
            Disp::SendContentLanded => {
                // Evidence before deleting, unless the lifecycle row says LANDED: that
                // record is the proof, and a diff that is on the base loses nothing.
                let ahead = g.ahead(lr, br).unwrap_or(0);
                let terminal = self.w.lc_terminal(id);
                if !self.w.lc_landed(id)
                    && needs_evidence(
                        ahead,
                        terminal,
                        || g.has_own_commit(lr, br, id),
                        || g.only_stacked_base(lr, br, id),
                        || g.base_names(lr, id, 2000),
                    )
                {
                    if terminal {
                        if dry {
                            self.say(&format!("WOULD  {id}  archive branch {br} ({ahead} commit(s) naming no bead, content already in {lr}) to refs/archive/{br}"));
                        } else {
                            self.orphan(c, id, br);
                        }
                        return;
                    }
                    if g.only_stacked_base(lr, br, id) {
                        let why = no_own_work(self.w, id, br, ahead, lr);
                        self.say(&format!("KEEP   {id}  {why}"));
                        return;
                    }
                    self.say(&format!("KEEP   {id}  {ahead} commit(s) not in {lr}, none naming the bead — an empty diff is not evidence of landing"));
                    return;
                }
                if dry {
                    self.say(&format!("WOULD  {id}  send branch {br}{}", wt_suffix()));
                    return;
                }
                if ahead > 0 && !terminal {
                    let proof = format!("merge-tree:{}", g.rev_parse(lr).unwrap_or_default());
                    self.w.content_on_base(id, &proof);
                }
                self.send_landed(c, id, br, "SENT");
            }
            Disp::SendOtherPr => {
                if dry {
                    self.say(&format!(
                        "WOULD  {id}  send branch {br} (commit on {lr} names it)"
                    ));
                    return;
                }
                self.send_landed(c, id, br, "SENT");
            }
            Disp::ReapSupersededSafe => {
                if dry {
                    self.say(&format!(
                        "WOULD  {id}  reap superseded branch {br}{}",
                        wt_suffix()
                    ));
                    return;
                }
                let _ = self.branch(c, id, br, "REAPED", "hel");
            }
            Disp::ReapSquashMerged => {
                if dry {
                    self.say(&format!(
                        "WOULD  {id}  reap squash-merged branch {br} (PR merged at this tip)"
                    ));
                    return;
                }
                self.send_landed(c, id, br, "REAPED");
            }
        }
    }

    /// send_branch: the recheck and the verified deletion. Ok(()) unless the deletion
    /// failed (a HELD or queued branch is not a failure, and is not counted sent).
    fn branch(&mut self, c: &Ctx, id: &str, br: &str, verb: &str, caller: &str) -> Result<(), ()> {
        match self.w.send(
            id,
            br,
            c.repo,
            &format!("landed in {}", c.base.landref),
            caller,
        ) {
            Sent::Held(why) => self.say(&format!("HELD   {id}  {why} (mid-send)")),
            Sent::Queued => self.say(&format!(
                "SKIP   {id}  CERTIFIED/BATCHED — waiting for verdict"
            )),
            Sent::Failed(err) => {
                let err = if err.is_empty() {
                    format!("refused, see {}", self.w.reaplog())
                } else {
                    err
                };
                self.say(&format!("FAILED {id}  {err}"));
                self.tally.failed += 1;
                return Err(());
            }
            Sent::Done => {
                // The dwarf's session log is KEPT: CHECK 5 tells a dwarf-worked bead from a
                // hand-closed one by it.
                self.tally.sent += 1;
                self.say(&format!("{verb} {id}  {} {br}", c.name));
            }
        }
        Ok(())
    }

    /// send_landed: send, then close a submitted work bead at the land ref's sha — in pr and
    /// hold mode this sweep is the first place that sees the work land.
    fn send_landed(&mut self, c: &Ctx, id: &str, br: &str, verb: &str) {
        // The branch is what brings the sweep back to record the landing once the ask is lifted.
        if self.w.lc_asking(id) {
            self.say(&format!(
                "KEEP   {id}  holding an ask — its landing cannot be recorded yet"
            ));
            return;
        }
        if self.branch(c, id, br, verb, "hel").is_err() {
            return;
        }
        let sha = Git(c.repo)
            .rev_parse(&c.base.landref)
            .unwrap_or_else(|| c.base.landref.clone());
        self.w.close_on_land(id, &sha);
    }

    /// send_orphan: park the tip at refs/archive/<br>, read it back, only then reap.
    fn orphan(&mut self, c: &Ctx, id: &str, br: &str) {
        let g = Git(c.repo);
        let Some(tip) = g.rev_parse(br) else {
            self.say(&format!("FAILED {id}  cannot resolve tip of {br}"));
            self.tally.failed += 1;
            return;
        };
        let archive = format!("refs/archive/{br}");
        if !g.update_ref(&archive, &tip) {
            self.say(&format!("FAILED {id}  update-ref {archive} failed"));
            self.tally.failed += 1;
            return;
        }
        let back = g.verify(&archive);
        if back.as_deref() != Some(tip.as_str()) {
            self.say(&format!(
                "FAILED {id}  {archive} reads back as {}, expected {tip}",
                back.as_deref().unwrap_or("nothing")
            ));
            self.tally.failed += 1;
            return;
        }
        self.w.log(&format!(
            "hel: archived {} {br} at {tip} -> {archive}",
            c.name
        ));
        let _ = self.branch(c, id, br, "ARCHIVED", "archived");
    }
}
